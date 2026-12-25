//! Apply pipeline for the config GUI.
//!
//! Splits *what changed* from *actually mutate the registry* so the
//! diff logic can be unit-tested without touching real shell state.
//!
//! ## Architecture
//!
//! 1. [`compute_apply_plan`] is a pure function that takes the
//!    previous and desired state and emits a list of [`ApplyAction`]s
//!    to perform.
//! 2. [`apply_plan`] drives those actions through a [`RegistryOps`]
//!    trait. Production uses [`RealRegistryOps`]; tests inject a
//!    recording mock so they can assert on the calls without
//!    touching `HKCU`.
//!
//! ## Why a separate module
//!
//! Before this split, the only way to test "Apply does the right
//! thing when the user toggles `.cbz`" was to drive a real Slint
//! window AND let the test case write to `HKCU\Software\Classes`.
//! Both are too costly to run on every `cargo test` invocation.
//! Now the diff logic is a 30-line pure function, the side-effect
//! layer is a six-method trait, and both have their own test suites.

use arcthumb::registry::{self, Scope};
use arcthumb::settings::Settings;

use crate::dll_path;
use crate::state::{EXT_COUNT, UiModel};

/// One side-effecting registry operation that Apply may need to
/// perform. Order within a `Vec<ApplyAction>` matches the order
/// returned by [`compute_apply_plan`] and is the order in which
/// [`apply_plan`] runs them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ApplyAction {
    /// User changed sort order or cover preference. Always emitted
    /// first when present, so a registry-write failure aborts before
    /// shell registrations are touched.
    SaveSettings(Settings),
    /// Write the thumbnail provider's own registration again. Only the
    /// diagnosis tab asks for this.
    RegisterProvider,
    /// Enable one extension: bind the thumbnail provider, and the
    /// preview handler too while the preview pane is switched on.
    RegisterExtension(&'static str),
    /// Disable one extension: unbind both handlers from it.
    UnregisterExtension(&'static str),
    /// Register the preview-handler CLSID and bind it to every
    /// enabled extension. Emitted after the extension actions, so
    /// "enabled" already reflects this Apply.
    EnablePreview,
    /// Unbind the preview handler everywhere and remove its CLSID.
    DisablePreview,
    /// Register the folder thumbnail provider and bind it to folders.
    EnableFolders,
    /// Undo `EnableFolders`.
    DisableFolders,
}

impl ApplyAction {
    /// `true` for the actions that write the shell registration, which
    /// lives in the install's hive (HKLM for a per-machine install).
    /// `SaveSettings` always goes to HKCU.
    pub fn touches_shell(&self) -> bool {
        !matches!(self, ApplyAction::SaveSettings(_))
    }
}

/// Token for the preview-pane switch in [`shell_actions_to_args`].
const PREVIEW_TOKEN: &str = "preview";

/// Token for [`ApplyAction::RegisterProvider`]. There is no `-` form.
const PROVIDER_TOKEN: &str = "provider";

/// Token for the folder switch in [`shell_actions_to_args`].
const FOLDERS_TOKEN: &str = "folders";

/// Encode shell actions as command-line tokens for the elevated copy
/// of this exe: `+.zip` / `-.zip` to bind or unbind an extension,
/// `+preview` / `-preview` for the preview pane, `+folders` / `-folders`
/// for folder thumbnails, `+provider` to repair the provider's
/// registration. `SaveSettings` has no token and is skipped.
pub fn shell_actions_to_args(plan: &[ApplyAction]) -> Vec<String> {
    plan.iter()
        .filter_map(|action| match action {
            ApplyAction::SaveSettings(_) => None,
            ApplyAction::RegisterProvider => Some(format!("+{PROVIDER_TOKEN}")),
            ApplyAction::RegisterExtension(ext) => Some(format!("+{ext}")),
            ApplyAction::UnregisterExtension(ext) => Some(format!("-{ext}")),
            ApplyAction::EnablePreview => Some(format!("+{PREVIEW_TOKEN}")),
            ApplyAction::DisablePreview => Some(format!("-{PREVIEW_TOKEN}")),
            ApplyAction::EnableFolders => Some(format!("+{FOLDERS_TOKEN}")),
            ApplyAction::DisableFolders => Some(format!("-{FOLDERS_TOKEN}")),
        })
        .collect()
}

/// Inverse of [`shell_actions_to_args`]. `None` if any token is
/// malformed or names an extension ArcThumb does not handle, so the
/// elevated copy never acts on an argument it does not fully
/// understand.
pub fn shell_actions_from_args(args: &[String]) -> Option<Vec<ApplyAction>> {
    args.iter()
        .map(|arg| {
            let enable = match arg.chars().next()? {
                '+' => true,
                '-' => false,
                _ => return None,
            };
            let name = &arg[1..];
            if name == PREVIEW_TOKEN {
                return Some(if enable {
                    ApplyAction::EnablePreview
                } else {
                    ApplyAction::DisablePreview
                });
            }
            if name == PROVIDER_TOKEN {
                return enable.then_some(ApplyAction::RegisterProvider);
            }
            if name == FOLDERS_TOKEN {
                return Some(if enable {
                    ApplyAction::EnableFolders
                } else {
                    ApplyAction::DisableFolders
                });
            }
            let ext = registry::EXTENSIONS.iter().copied().find(|&e| e == name)?;
            Some(if enable {
                ApplyAction::RegisterExtension(ext)
            } else {
                ApplyAction::UnregisterExtension(ext)
            })
        })
        .collect()
}

/// Compute the registry mutations needed to move from `old` to the
/// desired UI state. Pure function — no I/O, no logging, safe to
/// call from tests.
pub fn compute_apply_plan(
    old: &UiModel,
    new_settings: Settings,
    new_ext_enabled: [bool; EXT_COUNT],
    new_preview_enabled: bool,
    new_folders_enabled: bool,
) -> Vec<ApplyAction> {
    let mut actions = Vec::new();

    if new_settings != old.settings {
        actions.push(ApplyAction::SaveSettings(new_settings));
    }

    for (i, &ext) in registry::EXTENSIONS.iter().enumerate() {
        match (old.ext_enabled[i], new_ext_enabled[i]) {
            (false, true) => actions.push(ApplyAction::RegisterExtension(ext)),
            (true, false) => actions.push(ApplyAction::UnregisterExtension(ext)),
            _ => {}
        }
    }

    if !old.preview_enabled && new_preview_enabled {
        actions.push(ApplyAction::EnablePreview);
    } else if old.preview_enabled && !new_preview_enabled {
        actions.push(ApplyAction::DisablePreview);
    }

    if !old.folders_enabled && new_folders_enabled {
        actions.push(ApplyAction::EnableFolders);
    } else if old.folders_enabled && !new_folders_enabled {
        actions.push(ApplyAction::DisableFolders);
    }

    actions
}

/// Outcome of running an apply plan: which actions failed and
/// whether anything we did affects the shell.
#[derive(Debug, Default)]
pub struct ApplyOutcome {
    /// `Some(error_text)` iff `SaveSettings` failed. When this is
    /// set, [`apply_plan`] aborts the rest of the plan early so we
    /// don't leave the shell in a half-mutated state.
    pub settings_save_error: Option<String>,
    /// Extensions whose register/unregister call failed. Per-action
    /// failures are recorded but don't stop the rest of the plan.
    pub failed_extensions: Vec<&'static str>,
    /// `Some(error_text)` iff `RegisterProvider` failed.
    pub provider_error: Option<String>,
    /// `Some(error_text)` iff the preview-pane toggle failed.
    pub preview_error: Option<String>,
    /// `Some(error_text)` iff the folder toggle failed.
    pub folders_error: Option<String>,
    /// `true` iff at least one shell registration was actually
    /// touched. Used to decide whether to call
    /// [`RegistryOps::notify_assoc_changed`] at the end.
    pub shell_state_changed: bool,
}

impl ApplyOutcome {
    pub fn is_ok(&self) -> bool {
        self.settings_save_error.is_none()
            && self.provider_error.is_none()
            && self.failed_extensions.is_empty()
            && self.preview_error.is_none()
            && self.folders_error.is_none()
    }
}

/// The set of registry-mutating operations the apply pipeline can
/// perform. Real runs use [`RealRegistryOps`]; tests use a
/// recording mock so they can assert on the calls.
pub trait RegistryOps {
    fn save_settings(&self, settings: &Settings) -> std::io::Result<()>;
    fn register_provider(&self) -> std::io::Result<()>;
    fn register_extension(&self, ext: &'static str) -> std::io::Result<()>;
    fn unregister_extension(&self, ext: &'static str) -> std::io::Result<()>;
    fn enable_preview(&self) -> std::io::Result<()>;
    fn disable_preview(&self) -> std::io::Result<()>;
    fn enable_folders(&self) -> std::io::Result<()>;
    fn disable_folders(&self) -> std::io::Result<()>;
    fn notify_assoc_changed(&self);
}

/// Production implementation that talks to whichever hive the GUI was
/// loaded from, via the `arcthumb::registry` module.
///
/// The scope is determined at construction by looking at where the
/// shell extension is currently registered (HKLM wins if both), so the
/// GUI edits the live install rather than spawning a stale per-user
/// install next to a per-machine one.
pub struct RealRegistryOps {
    scope: Scope,
}

impl RealRegistryOps {
    pub fn new(scope: Scope) -> Self {
        Self { scope }
    }
}

impl RegistryOps for RealRegistryOps {
    fn save_settings(&self, settings: &Settings) -> std::io::Result<()> {
        // Settings stay in HKCU regardless of install scope: a
        // machine-wide install still has per-user UI preferences.
        settings.save_to_registry()
    }

    fn register_provider(&self) -> std::io::Result<()> {
        let dll = dll_path::resolve_dll_path().map_err(std::io::Error::other)?;
        registry::register_clsid(self.scope, &dll)?;
        // The folder handler has its own copy of the DLL's path.
        if registry::is_folders_enabled(self.scope) {
            registry::register_folders(self.scope, &dll)?;
        }
        Ok(())
    }

    // An extension's checkbox covers both handlers: the preview pane
    // follows the thumbnail binding, so unticking `.zip` hands `.zip`
    // back completely instead of leaving ArcThumb in the preview pane.

    fn register_extension(&self, ext: &'static str) -> std::io::Result<()> {
        registry::register_extension(self.scope, ext)?;
        if registry::is_preview_enabled(self.scope) {
            registry::register_preview_extension(self.scope, ext)?;
        }
        Ok(())
    }

    fn unregister_extension(&self, ext: &'static str) -> std::io::Result<()> {
        registry::unregister_extension(self.scope, ext)?;
        registry::unregister_preview_extension(self.scope, ext)
    }

    fn enable_preview(&self) -> std::io::Result<()> {
        let dll = dll_path::resolve_dll_path().map_err(std::io::Error::other)?;
        registry::register_preview_clsid(self.scope, &dll)?;
        for ext in registry::EXTENSIONS {
            if registry::is_extension_registered(self.scope, ext) {
                registry::register_preview_extension(self.scope, ext)?;
            }
        }
        Ok(())
    }

    fn disable_preview(&self) -> std::io::Result<()> {
        // Keep going on per-extension errors so the registry doesn't
        // end up half-cleaned, but surface the first one to Apply so
        // the GUI can warn the user (typically AccessDenied when a
        // non-elevated GUI tries to undo a per-machine install).
        let mut first_err: Option<std::io::Error> = None;
        for ext in registry::EXTENSIONS {
            if let Err(e) = registry::unregister_preview_extension(self.scope, ext) {
                first_err.get_or_insert(e);
            }
        }
        if let Err(e) = registry::unregister_preview_clsid(self.scope) {
            first_err.get_or_insert(e);
        }
        match first_err {
            Some(e) => Err(e),
            None => Ok(()),
        }
    }

    fn enable_folders(&self) -> std::io::Result<()> {
        let dll = dll_path::resolve_dll_path().map_err(std::io::Error::other)?;
        registry::register_folders(self.scope, &dll)
    }

    fn disable_folders(&self) -> std::io::Result<()> {
        registry::unregister_folders(self.scope)
    }

    fn notify_assoc_changed(&self) {
        registry::notify_assoc_changed();
    }
}

/// Execute the plan via the given registry ops.
///
/// * `SaveSettings` failure aborts the rest of the plan to avoid
///   half-mutated shell state.
/// * Per-extension and preview failures are recorded but don't
///   abort, mirroring the original `apply_changes` behaviour where
///   a single broken extension didn't block the others.
pub fn apply_plan(plan: &[ApplyAction], ops: &dyn RegistryOps) -> ApplyOutcome {
    let mut out = ApplyOutcome::default();

    for action in plan {
        match action {
            ApplyAction::SaveSettings(settings) => {
                if let Err(e) = ops.save_settings(settings) {
                    out.settings_save_error = Some(e.to_string());
                    return out;
                }
            }
            ApplyAction::RegisterProvider => {
                if let Err(e) = ops.register_provider() {
                    out.provider_error = Some(e.to_string());
                } else {
                    out.shell_state_changed = true;
                }
            }
            ApplyAction::RegisterExtension(ext) => {
                if ops.register_extension(ext).is_err() {
                    out.failed_extensions.push(ext);
                } else {
                    out.shell_state_changed = true;
                }
            }
            ApplyAction::UnregisterExtension(ext) => {
                if ops.unregister_extension(ext).is_err() {
                    out.failed_extensions.push(ext);
                } else {
                    out.shell_state_changed = true;
                }
            }
            ApplyAction::EnablePreview => {
                if let Err(e) = ops.enable_preview() {
                    out.preview_error = Some(e.to_string());
                } else {
                    out.shell_state_changed = true;
                }
            }
            ApplyAction::DisablePreview => {
                if let Err(e) = ops.disable_preview() {
                    out.preview_error = Some(e.to_string());
                } else {
                    out.shell_state_changed = true;
                }
            }
            ApplyAction::EnableFolders => {
                if let Err(e) = ops.enable_folders() {
                    out.folders_error = Some(e.to_string());
                } else {
                    out.shell_state_changed = true;
                }
            }
            ApplyAction::DisableFolders => {
                if let Err(e) = ops.disable_folders() {
                    out.folders_error = Some(e.to_string());
                } else {
                    out.shell_state_changed = true;
                }
            }
        }
    }

    if out.shell_state_changed {
        ops.notify_assoc_changed();
    }

    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use arcthumb::settings::{CoverMode, SortOrder};
    use std::cell::RefCell;

    #[test]
    fn shell_actions_round_trip_through_args() {
        let plan = vec![
            ApplyAction::SaveSettings(Settings::default()),
            ApplyAction::RegisterExtension(".zip"),
            ApplyAction::UnregisterExtension(".azw3"),
            ApplyAction::EnablePreview,
            ApplyAction::DisablePreview,
            ApplyAction::RegisterProvider,
            ApplyAction::EnableFolders,
            ApplyAction::DisableFolders,
        ];
        let args = shell_actions_to_args(&plan);
        assert_eq!(
            args,
            [
                "+.zip",
                "-.azw3",
                "+preview",
                "-preview",
                "+provider",
                "+folders",
                "-folders"
            ]
        );
        // Settings are saved by the GUI itself and never cross over.
        assert_eq!(shell_actions_from_args(&args).unwrap(), plan[1..].to_vec());
    }

    #[test]
    fn every_extension_round_trips_through_args() {
        for &ext in registry::EXTENSIONS {
            let plan = vec![
                ApplyAction::RegisterExtension(ext),
                ApplyAction::UnregisterExtension(ext),
            ];
            let args = shell_actions_to_args(&plan);
            assert_eq!(shell_actions_from_args(&args).unwrap(), plan);
        }
    }

    #[test]
    fn shell_actions_from_args_rejects_anything_unexpected() {
        for bad in [
            "",
            "+",
            ".zip",
            "+.exe",
            "+zip",
            "*preview",
            "-provider",
            "+preview ",
            "+.ZIP",
        ] {
            assert!(
                shell_actions_from_args(&[bad.to_string()]).is_none(),
                "{bad:?} must be rejected"
            );
        }
        // One bad token poisons the whole list.
        let mixed = ["+.zip".to_string(), "+.exe".to_string()];
        assert!(shell_actions_from_args(&mixed).is_none());
        // No tokens is a valid, empty plan.
        assert_eq!(shell_actions_from_args(&[]), Some(Vec::new()));
    }

    #[test]
    fn only_save_settings_stays_out_of_the_shell() {
        assert!(!ApplyAction::SaveSettings(Settings::default()).touches_shell());
        assert!(ApplyAction::RegisterExtension(".zip").touches_shell());
        assert!(ApplyAction::UnregisterExtension(".zip").touches_shell());
        assert!(ApplyAction::EnablePreview.touches_shell());
        assert!(ApplyAction::DisablePreview.touches_shell());
        assert!(ApplyAction::EnableFolders.touches_shell());
        assert!(ApplyAction::DisableFolders.touches_shell());
    }

    fn baseline_model() -> UiModel {
        // Two extensions on, the rest off, natural sort, cover prio
        // on, preview off. Mid-spectrum so any direction the test
        // mutates produces a meaningful diff.
        let mut ext = [false; EXT_COUNT];
        ext[0] = true; // .zip
        ext[1] = true; // .cbz
        let settings = Settings {
            sort_order: SortOrder::Natural,
            cover_mode: CoverMode::Prefer,
            ..Settings::default()
        };
        UiModel {
            image_ext_enabled: crate::state::image_ext_mask_to_vec(
                settings.enabled_image_exts_mask,
            ),
            settings,
            scope: Scope::PerUser,
            ext_enabled: ext,
            preview_enabled: false,
            folders_enabled: false,
        }
    }

    // ----- compute_apply_plan ---------------------------------------------

    #[test]
    fn empty_plan_when_nothing_changes() {
        let model = baseline_model();
        let plan = compute_apply_plan(
            &model,
            model.settings,
            model.ext_enabled,
            model.preview_enabled,
            model.folders_enabled,
        );
        assert!(plan.is_empty());
    }

    #[test]
    fn settings_change_emits_save_settings() {
        let model = baseline_model();
        let new_settings = Settings {
            sort_order: SortOrder::Alphabetical,
            cover_mode: CoverMode::Prefer,
            ..model.settings
        };
        let plan = compute_apply_plan(&model, new_settings, model.ext_enabled, false, false);
        assert_eq!(plan, vec![ApplyAction::SaveSettings(new_settings)]);
    }

    #[test]
    fn cover_preference_change_emits_save_settings() {
        let model = baseline_model();
        let new_settings = Settings {
            sort_order: model.settings.sort_order,
            cover_mode: CoverMode::Only,
            ..model.settings
        };
        let plan = compute_apply_plan(&model, new_settings, model.ext_enabled, false, false);
        assert_eq!(plan, vec![ApplyAction::SaveSettings(new_settings)]);
    }

    #[test]
    fn enabling_extension_emits_register() {
        let model = baseline_model();
        let mut new_ext = model.ext_enabled;
        new_ext[2] = true; // turn .rar on
        let plan = compute_apply_plan(&model, model.settings, new_ext, false, false);
        assert_eq!(
            plan,
            vec![ApplyAction::RegisterExtension(registry::EXTENSIONS[2])]
        );
    }

    #[test]
    fn disabling_extension_emits_unregister() {
        let model = baseline_model();
        let mut new_ext = model.ext_enabled;
        new_ext[0] = false; // turn .zip off
        let plan = compute_apply_plan(&model, model.settings, new_ext, false, false);
        assert_eq!(
            plan,
            vec![ApplyAction::UnregisterExtension(registry::EXTENSIONS[0])]
        );
    }

    #[test]
    fn extension_diff_preserves_index_order() {
        let model = baseline_model();
        let mut new_ext = [false; EXT_COUNT];
        new_ext[3] = true; // .cbr
        new_ext[8] = true; // .epub
        let plan = compute_apply_plan(&model, model.settings, new_ext, false, false);
        // Baseline had .zip and .cbz on; turning everything except
        // .cbr and .epub off, then turning those two on, should emit
        // unregister .zip, unregister .cbz, register .cbr, register
        // .epub — in index order.
        assert_eq!(
            plan,
            vec![
                ApplyAction::UnregisterExtension(registry::EXTENSIONS[0]),
                ApplyAction::UnregisterExtension(registry::EXTENSIONS[1]),
                ApplyAction::RegisterExtension(registry::EXTENSIONS[3]),
                ApplyAction::RegisterExtension(registry::EXTENSIONS[8]),
            ]
        );
    }

    #[test]
    fn enabling_preview_emits_enable_preview() {
        let model = baseline_model();
        let plan = compute_apply_plan(&model, model.settings, model.ext_enabled, true, false);
        assert_eq!(plan, vec![ApplyAction::EnablePreview]);
    }

    #[test]
    fn disabling_preview_emits_disable_preview() {
        let mut model = baseline_model();
        model.preview_enabled = true;
        let plan = compute_apply_plan(&model, model.settings, model.ext_enabled, false, false);
        assert_eq!(plan, vec![ApplyAction::DisablePreview]);
    }

    #[test]
    fn folder_switch_emits_its_own_action() {
        let mut model = baseline_model();
        let plan = compute_apply_plan(&model, model.settings, model.ext_enabled, false, true);
        assert_eq!(plan, vec![ApplyAction::EnableFolders]);
        model.folders_enabled = true;
        let plan = compute_apply_plan(&model, model.settings, model.ext_enabled, false, false);
        assert_eq!(plan, vec![ApplyAction::DisableFolders]);
    }

    #[test]
    fn combined_changes_produce_combined_plan() {
        let model = baseline_model();
        let new_settings = Settings {
            sort_order: SortOrder::Alphabetical,
            cover_mode: CoverMode::Ignore,
            ..model.settings
        };
        let mut new_ext = model.ext_enabled;
        new_ext[0] = false; // disable .zip
        new_ext[8] = true; // enable .epub
        let plan = compute_apply_plan(&model, new_settings, new_ext, true, false);

        assert_eq!(plan.len(), 4);
        // Settings always come first.
        assert_eq!(plan[0], ApplyAction::SaveSettings(new_settings));
        // Extensions next, in index order.
        assert_eq!(
            plan[1],
            ApplyAction::UnregisterExtension(registry::EXTENSIONS[0])
        );
        assert_eq!(
            plan[2],
            ApplyAction::RegisterExtension(registry::EXTENSIONS[8])
        );
        // Preview last.
        assert_eq!(plan[3], ApplyAction::EnablePreview);
    }

    // ----- MockRegistryOps + apply_plan ----------------------------------

    #[derive(Default)]
    struct MockRegistryOps {
        calls: RefCell<Vec<String>>,
        fail_on: RefCell<Vec<String>>,
        notify_called: RefCell<bool>,
    }

    impl MockRegistryOps {
        fn fail_on(self, action: &str) -> Self {
            self.fail_on.borrow_mut().push(action.to_string());
            self
        }

        fn record(&self, name: String) -> std::io::Result<()> {
            let fail = self.fail_on.borrow().contains(&name);
            self.calls.borrow_mut().push(name);
            if fail {
                Err(std::io::Error::other("mock failure"))
            } else {
                Ok(())
            }
        }
    }

    impl RegistryOps for MockRegistryOps {
        fn save_settings(&self, _settings: &Settings) -> std::io::Result<()> {
            self.record("save_settings".into())
        }
        fn register_provider(&self) -> std::io::Result<()> {
            self.record("register_provider".into())
        }
        fn register_extension(&self, ext: &'static str) -> std::io::Result<()> {
            self.record(format!("register_extension:{ext}"))
        }
        fn unregister_extension(&self, ext: &'static str) -> std::io::Result<()> {
            self.record(format!("unregister_extension:{ext}"))
        }
        fn enable_preview(&self) -> std::io::Result<()> {
            self.record("enable_preview".into())
        }
        fn disable_preview(&self) -> std::io::Result<()> {
            self.record("disable_preview".into())
        }
        fn enable_folders(&self) -> std::io::Result<()> {
            self.record("enable_folders".into())
        }
        fn disable_folders(&self) -> std::io::Result<()> {
            self.record("disable_folders".into())
        }
        fn notify_assoc_changed(&self) {
            *self.notify_called.borrow_mut() = true;
        }
    }

    #[test]
    fn apply_plan_executes_actions_in_order() {
        let plan = vec![
            ApplyAction::RegisterExtension(".zip"),
            ApplyAction::RegisterExtension(".cbz"),
            ApplyAction::EnablePreview,
        ];
        let ops = MockRegistryOps::default();
        let outcome = apply_plan(&plan, &ops);
        assert!(outcome.is_ok());
        assert!(outcome.shell_state_changed);
        assert!(*ops.notify_called.borrow());
        assert_eq!(
            *ops.calls.borrow(),
            vec![
                "register_extension:.zip".to_string(),
                "register_extension:.cbz".to_string(),
                "enable_preview".to_string(),
            ]
        );
    }

    #[test]
    fn apply_plan_records_settings_save_failure() {
        let plan = vec![ApplyAction::SaveSettings(Settings::default())];
        let ops = MockRegistryOps::default().fail_on("save_settings");
        let outcome = apply_plan(&plan, &ops);
        assert!(!outcome.is_ok());
        assert!(outcome.settings_save_error.is_some());
    }

    #[test]
    fn settings_save_failure_aborts_remaining_plan() {
        let plan = vec![
            ApplyAction::SaveSettings(Settings::default()),
            ApplyAction::RegisterExtension(".zip"),
            ApplyAction::EnablePreview,
        ];
        let ops = MockRegistryOps::default().fail_on("save_settings");
        let outcome = apply_plan(&plan, &ops);
        // Only the settings save was attempted.
        assert_eq!(*ops.calls.borrow(), vec!["save_settings".to_string()]);
        assert!(outcome.settings_save_error.is_some());
        // No registrations were attempted, so no notify either.
        assert!(!*ops.notify_called.borrow());
    }

    #[test]
    fn apply_plan_records_extension_failures_but_continues() {
        let plan = vec![
            ApplyAction::RegisterExtension(".zip"),
            ApplyAction::RegisterExtension(".cbz"),
            ApplyAction::RegisterExtension(".rar"),
        ];
        let ops = MockRegistryOps::default().fail_on("register_extension:.cbz");
        let outcome = apply_plan(&plan, &ops);
        assert!(!outcome.is_ok());
        assert_eq!(outcome.failed_extensions, vec![".cbz"]);
        // The .rar registration was still attempted.
        assert_eq!(ops.calls.borrow().len(), 3);
        // .zip and .rar succeeded, so shell state did change.
        assert!(outcome.shell_state_changed);
        assert!(*ops.notify_called.borrow());
    }

    #[test]
    fn apply_plan_records_provider_error() {
        let plan = vec![ApplyAction::RegisterProvider];
        let ops = MockRegistryOps::default().fail_on("register_provider");
        let outcome = apply_plan(&plan, &ops);
        assert!(!outcome.is_ok());
        assert!(outcome.provider_error.is_some());
        assert!(!*ops.notify_called.borrow());
    }

    #[test]
    fn apply_plan_records_preview_error() {
        let plan = vec![ApplyAction::EnablePreview];
        let ops = MockRegistryOps::default().fail_on("enable_preview");
        let outcome = apply_plan(&plan, &ops);
        assert!(!outcome.is_ok());
        assert!(outcome.preview_error.is_some());
        assert!(!outcome.shell_state_changed);
        assert!(!*ops.notify_called.borrow());
    }

    #[test]
    fn apply_plan_records_folder_error() {
        for (action, name) in [
            (ApplyAction::EnableFolders, "enable_folders"),
            (ApplyAction::DisableFolders, "disable_folders"),
        ] {
            let ok = apply_plan(std::slice::from_ref(&action), &MockRegistryOps::default());
            assert!(ok.is_ok() && ok.shell_state_changed);
            let failed = apply_plan(&[action], &MockRegistryOps::default().fail_on(name));
            assert!(!failed.is_ok());
            assert!(failed.folders_error.is_some());
            assert!(!failed.shell_state_changed);
        }
    }

    #[test]
    fn apply_plan_does_not_notify_when_only_settings_changed() {
        let plan = vec![ApplyAction::SaveSettings(Settings::default())];
        let ops = MockRegistryOps::default();
        let outcome = apply_plan(&plan, &ops);
        assert!(outcome.is_ok());
        // Settings save alone doesn't change shell state.
        assert!(!outcome.shell_state_changed);
        assert!(!*ops.notify_called.borrow());
    }

    #[test]
    fn apply_plan_notifies_when_extension_changed() {
        let plan = vec![ApplyAction::RegisterExtension(".zip")];
        let ops = MockRegistryOps::default();
        let outcome = apply_plan(&plan, &ops);
        assert!(outcome.shell_state_changed);
        assert!(*ops.notify_called.borrow());
    }

    #[test]
    fn apply_plan_does_not_notify_when_only_extension_failed() {
        let plan = vec![ApplyAction::RegisterExtension(".zip")];
        let ops = MockRegistryOps::default().fail_on("register_extension:.zip");
        let outcome = apply_plan(&plan, &ops);
        assert!(!outcome.shell_state_changed);
        assert!(!*ops.notify_called.borrow());
    }

    #[test]
    fn empty_plan_is_a_no_op() {
        let ops = MockRegistryOps::default();
        let outcome = apply_plan(&[], &ops);
        assert!(outcome.is_ok());
        assert!(!outcome.shell_state_changed);
        assert!(ops.calls.borrow().is_empty());
        assert!(!*ops.notify_called.borrow());
    }
}
