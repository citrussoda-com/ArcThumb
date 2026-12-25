//! CLI `--install` / `--uninstall` drivers for the installer.
//!
//! Same split as `apply.rs`: the exit-code and ordering logic is a
//! driver over the [`CliOps`] trait so it can be unit-tested without
//! touching the real registry. [`RealCliOps`] is the thin production
//! implementation that forwards to `arcthumb::registry`.
//!
//! Exit codes (the Inno Setup installer checks `--install` for
//! non-zero — keep stable):
//! - `0` success
//! - `2` arcthumb.dll not found (`--install` only)
//! - `3` CLSID registration failed
//! - `4` extension binding failed
//! - `6` some registry entries could not be removed (`--uninstall` only)
//! - `7` a registration change failed (`--apply-shell` only)
//! - `8` unrecognised arguments
//!
//! (Exit code `5` — GUI init failure — lives in `main.rs`; it is not
//! part of the CLI drivers.)

use std::io;
use std::path::{Path, PathBuf};

use arcthumb::registry::{self, Scope};

use crate::apply::{self, RealRegistryOps};
use crate::dll_path;

pub const EXIT_OK: i32 = 0;
pub const EXIT_DLL_NOT_FOUND: i32 = 2;
pub const EXIT_CLSID_FAILED: i32 = 3;
pub const EXIT_EXTENSION_FAILED: i32 = 4;
pub const EXIT_UNINSTALL_INCOMPLETE: i32 = 6;
pub const EXIT_APPLY_FAILED: i32 = 7;
pub const EXIT_USAGE: i32 = 8;

/// Flag that starts the elevated copy the GUI uses to change a
/// per-machine registration. See [`run_apply_shell`].
pub const APPLY_SHELL_FLAG: &str = "--apply-shell";

/// Command-line spelling of a [`Scope`], shared by `--install --scope`
/// and `--apply-shell`.
pub fn scope_arg(scope: Scope) -> &'static str {
    match scope {
        Scope::PerUser => "user",
        Scope::PerMachine => "machine",
    }
}

pub fn parse_scope(arg: &str) -> Option<Scope> {
    match arg {
        "user" => Some(Scope::PerUser),
        "machine" => Some(Scope::PerMachine),
        _ => None,
    }
}

/// Parse what follows `--install`: nothing, or `--scope user|machine`.
/// `Ok(None)` means "pick the hive from this process's elevation".
pub fn parse_install_args(args: &[String]) -> Result<Option<Scope>, ()> {
    match args {
        [] => Ok(None),
        [flag, value] if flag == "--scope" => parse_scope(value).map(Some).ok_or(()),
        _ => Err(()),
    }
}

/// `--apply-shell <user|machine> <tokens…>`: perform the registration
/// changes the GUI could not write itself. The tokens are the ones
/// produced by [`apply::shell_actions_to_args`].
pub fn run_apply_shell(args: &[String]) -> i32 {
    let Some((scope, tokens)) = args.split_first() else {
        return EXIT_USAGE;
    };
    let (Some(scope), Some(plan)) = (parse_scope(scope), apply::shell_actions_from_args(tokens))
    else {
        return EXIT_USAGE;
    };
    if apply::apply_plan(&plan, &RealRegistryOps::new(scope)).is_ok() {
        EXIT_OK
    } else {
        EXIT_APPLY_FAILED
    }
}

/// The side effects the CLI drivers need. Production uses
/// [`RealCliOps`]; tests inject a recording mock.
pub trait CliOps {
    fn resolve_dll_path(&self) -> Result<PathBuf, String>;
    fn current_scope(&self) -> Scope;
    fn is_clsid_registered(&self, scope: Scope) -> bool;
    fn is_extension_registered(&self, scope: Scope, ext: &'static str) -> bool;
    fn is_preview_enabled(&self, scope: Scope) -> bool;
    fn is_folders_enabled(&self, scope: Scope) -> bool;
    fn known_extensions(&self, scope: Scope) -> Option<Vec<String>>;
    fn record_known_extensions(&self, scope: Scope) -> io::Result<()>;
    fn register_clsid(&self, scope: Scope, dll_path: &Path) -> io::Result<()>;
    fn register_preview_clsid(&self, scope: Scope, dll_path: &Path) -> io::Result<()>;
    fn register_extension(&self, scope: Scope, ext: &'static str) -> io::Result<()>;
    fn register_preview_extension(&self, scope: Scope, ext: &'static str) -> io::Result<()>;
    fn register_folders(&self, scope: Scope, dll_path: &Path) -> io::Result<()>;
    fn unregister_extension(&self, scope: Scope, ext: &'static str) -> io::Result<()>;
    fn unregister_preview_extension(&self, scope: Scope, ext: &'static str) -> io::Result<()>;
    fn unregister_clsid(&self, scope: Scope) -> io::Result<()>;
    fn unregister_preview_clsid(&self, scope: Scope) -> io::Result<()>;
    fn unregister_folders(&self, scope: Scope) -> io::Result<()>;
    fn notify_assoc_changed(&self);
    fn remove_temp_files(&self);
}

pub struct RealCliOps;

impl CliOps for RealCliOps {
    fn resolve_dll_path(&self) -> Result<PathBuf, String> {
        dll_path::resolve_dll_path()
    }
    fn current_scope(&self) -> Scope {
        arcthumb::elevation::current_scope()
    }
    fn is_clsid_registered(&self, scope: Scope) -> bool {
        registry::is_clsid_registered(scope)
    }
    fn is_extension_registered(&self, scope: Scope, ext: &'static str) -> bool {
        registry::is_extension_registered(scope, ext)
    }
    fn is_preview_enabled(&self, scope: Scope) -> bool {
        registry::is_preview_enabled(scope)
    }
    fn is_folders_enabled(&self, scope: Scope) -> bool {
        registry::is_folders_enabled(scope)
    }
    fn known_extensions(&self, scope: Scope) -> Option<Vec<String>> {
        registry::read_known_extensions(scope)
    }
    fn record_known_extensions(&self, scope: Scope) -> io::Result<()> {
        registry::write_known_extensions(scope)
    }
    fn register_clsid(&self, scope: Scope, dll_path: &Path) -> io::Result<()> {
        registry::register_clsid(scope, dll_path)
    }
    fn register_preview_clsid(&self, scope: Scope, dll_path: &Path) -> io::Result<()> {
        registry::register_preview_clsid(scope, dll_path)
    }
    fn register_extension(&self, scope: Scope, ext: &'static str) -> io::Result<()> {
        registry::register_extension(scope, ext)
    }
    fn register_preview_extension(&self, scope: Scope, ext: &'static str) -> io::Result<()> {
        registry::register_preview_extension(scope, ext)
    }
    fn register_folders(&self, scope: Scope, dll_path: &Path) -> io::Result<()> {
        registry::register_folders(scope, dll_path)
    }
    fn unregister_extension(&self, scope: Scope, ext: &'static str) -> io::Result<()> {
        registry::unregister_extension(scope, ext)
    }
    fn unregister_preview_extension(&self, scope: Scope, ext: &'static str) -> io::Result<()> {
        registry::unregister_preview_extension(scope, ext)
    }
    fn unregister_clsid(&self, scope: Scope) -> io::Result<()> {
        registry::unregister_clsid(scope)
    }
    fn unregister_preview_clsid(&self, scope: Scope) -> io::Result<()> {
        registry::unregister_preview_clsid(scope)
    }
    fn unregister_folders(&self, scope: Scope) -> io::Result<()> {
        registry::unregister_folders(scope)
    }
    fn notify_assoc_changed(&self) {
        registry::notify_assoc_changed();
    }
    fn remove_temp_files(&self) {
        arcthumb::remove_temp_files();
    }
}

/// `--install`: write the full shell-extension registration.
///
/// With no `--scope`, the hive is picked by elevation: HKLM when the
/// process is elevated, HKCU otherwise. The installer passes the scope
/// explicitly instead (see [`run_install_in`]).
pub fn run_install(ops: &dyn CliOps) -> i32 {
    run_install_in(ops, ops.current_scope())
}

/// `--install --scope <user|machine>`: register into the given hive.
///
/// The installer knows which mode the user chose and says so, because
/// elevation alone gets it wrong: setup started with "Run as
/// administrator" can still be told to install for the current user
/// only, and the files then land in the user profile while an
/// elevation-based guess would register them machine-wide. A
/// per-machine registration is what makes the shell extension load
/// under High-Integrity Explorer in Windows Sandbox and enterprise
/// lockdowns where HKCU CLSIDs are ignored.
pub fn run_install_in(ops: &dyn CliOps, scope: Scope) -> i32 {
    let dll_path = match ops.resolve_dll_path() {
        Ok(p) => p,
        Err(_) => return EXIT_DLL_NOT_FOUND,
    };

    // The installer runs `--install` on upgrades too. Read what the
    // user had before writing anything, so an extension or the preview
    // pane they switched off in the GUI stays off.
    let upgrade = ops.is_clsid_registered(scope);
    let known = ops.known_extensions(scope);
    let was_known = |ext: &str| match &known {
        Some(list) => list.iter().any(|k| k == ext),
        None => registry::PRE_TRACKING_EXTENSIONS.contains(&ext),
    };
    // On an upgrade a missing binding means "switched off" only for an
    // extension the previous build already offered. One that is new in
    // this build was never offered, so it starts enabled.
    let thumbnail_exts: Vec<&'static str> = registry::EXTENSIONS
        .iter()
        .copied()
        .filter(|&ext| !upgrade || ops.is_extension_registered(scope, ext) || !was_known(ext))
        .collect();
    // The preview pane is one switch, and it covers the enabled
    // extensions only.
    let preview = !upgrade || ops.is_preview_enabled(scope);
    // Folder thumbnails are newer than the known list, so they follow
    // the same rule as a new extension.
    let folders = !upgrade || ops.is_folders_enabled(scope) || !was_known(registry::FOLDER_FEATURE);

    // A fresh install registers everything, so the user gets every
    // feature by default. The preview pane and the folder thumbnails can
    // be switched off in the GUI, which removes just their handler.
    if ops.register_clsid(scope, &dll_path).is_err() {
        return EXIT_CLSID_FAILED;
    }
    if preview && ops.register_preview_clsid(scope, &dll_path).is_err() {
        return EXIT_CLSID_FAILED;
    }
    for &ext in registry::EXTENSIONS {
        if !thumbnail_exts.contains(&ext) {
            // Builds before this one left the preview handler bound to
            // a switched-off extension. Best effort, like uninstall.
            let _ = ops.unregister_preview_extension(scope, ext);
            continue;
        }
        if ops.register_extension(scope, ext).is_err() {
            return EXIT_EXTENSION_FAILED;
        }
        if preview && ops.register_preview_extension(scope, ext).is_err() {
            return EXIT_EXTENSION_FAILED;
        }
    }
    if folders && ops.register_folders(scope, &dll_path).is_err() {
        return EXIT_EXTENSION_FAILED;
    }
    if ops.record_known_extensions(scope).is_err() {
        return EXIT_CLSID_FAILED;
    }
    // Tell Explorer to drop its icon/thumbnail cache so the freshly
    // registered handlers take effect without a reboot — this is what
    // Microsoft's shell extension docs require us to do.
    ops.notify_assoc_changed();
    EXIT_OK
}

/// `--uninstall`: clean BOTH hives best-effort. The user may have
/// switched modes between versions, or an old per-user install may
/// still be lying around when a new per-machine install is being
/// uninstalled.
///
/// A failure never stops the sweep, but it is reported: an entry that
/// is already absent counts as removed, so any error here is a key
/// that exists and could not be deleted (typically access denied on
/// HKLM without elevation).
///
/// Temp files left by an interrupted RAR thumbnail go too, but only
/// from the `%TEMP%` of the account running the uninstaller.
/// `HKCU\Software\ArcThumb` is kept on purpose, so a reinstall picks
/// the user's settings up again.
pub fn run_uninstall(ops: &dyn CliOps) -> i32 {
    let mut complete = true;
    for scope in Scope::ALL.iter().copied() {
        for &ext in registry::EXTENSIONS {
            complete &= ops.unregister_extension(scope, ext).is_ok();
            complete &= ops.unregister_preview_extension(scope, ext).is_ok();
        }
        complete &= ops.unregister_clsid(scope).is_ok();
        complete &= ops.unregister_preview_clsid(scope).is_ok();
        complete &= ops.unregister_folders(scope).is_ok();
    }
    ops.notify_assoc_changed();
    // After unregistering, so no new thumbnail request spools another.
    ops.remove_temp_files();
    if complete {
        EXIT_OK
    } else {
        EXIT_UNINSTALL_INCOMPLETE
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    /// Recording mock. Each side effect is logged as
    /// `"<op>:<scope>[:<arg>]"`; names listed in `fail_on` return an
    /// error after being recorded.
    struct MockCliOps {
        dll_path: Option<PathBuf>,
        scope: Scope,
        calls: RefCell<Vec<String>>,
        fail_on: RefCell<Vec<String>>,
        notify_called: RefCell<bool>,
        temp_files_removed: RefCell<bool>,
        /// Registry state an earlier install left behind. `None` means
        /// nothing is installed (the default).
        previous: Option<PreviousInstall>,
    }

    struct PreviousInstall {
        bound: Vec<&'static str>,
        preview: bool,
        folders: bool,
        known: Option<Vec<String>>,
    }

    impl MockCliOps {
        fn new() -> Self {
            Self {
                dll_path: Some(PathBuf::from(r"C:\fake\arcthumb.dll")),
                scope: Scope::PerUser,
                calls: RefCell::new(Vec::new()),
                fail_on: RefCell::new(Vec::new()),
                notify_called: RefCell::new(false),
                temp_files_removed: RefCell::new(false),
                previous: None,
            }
        }

        /// Pretend an install by a build that offered `known` is in
        /// place, with only `bound` still ticked in the GUI.
        fn upgrading_from(
            mut self,
            bound: &[&'static str],
            preview: bool,
            known: Option<&[&str]>,
        ) -> Self {
            self.previous = Some(PreviousInstall {
                bound: bound.to_vec(),
                preview,
                folders: false,
                known: known.map(|k| k.iter().map(|e| e.to_string()).collect()),
            });
            self
        }

        /// The earlier install had folder thumbnails switched on.
        fn with_folders(mut self) -> Self {
            self.previous.as_mut().expect("an earlier install").folders = true;
            self
        }

        fn without_dll(mut self) -> Self {
            self.dll_path = None;
            self
        }

        fn with_scope(mut self, scope: Scope) -> Self {
            self.scope = scope;
            self
        }

        fn fail_on(self, call: &str) -> Self {
            self.fail_on.borrow_mut().push(call.to_string());
            self
        }

        fn record(&self, name: String) -> io::Result<()> {
            let fail = self.fail_on.borrow().contains(&name);
            self.calls.borrow_mut().push(name);
            if fail {
                Err(io::Error::other("mock failure"))
            } else {
                Ok(())
            }
        }
    }

    fn tag(scope: Scope) -> &'static str {
        match scope {
            Scope::PerUser => "user",
            Scope::PerMachine => "machine",
        }
    }

    impl CliOps for MockCliOps {
        fn resolve_dll_path(&self) -> Result<PathBuf, String> {
            self.dll_path.clone().ok_or_else(|| "not found".to_string())
        }
        fn current_scope(&self) -> Scope {
            self.scope
        }
        fn is_clsid_registered(&self, _scope: Scope) -> bool {
            self.previous.is_some()
        }
        fn is_extension_registered(&self, _scope: Scope, ext: &'static str) -> bool {
            self.previous
                .as_ref()
                .is_some_and(|p| p.bound.contains(&ext))
        }
        fn is_preview_enabled(&self, _scope: Scope) -> bool {
            self.previous.as_ref().is_some_and(|p| p.preview)
        }
        fn is_folders_enabled(&self, _scope: Scope) -> bool {
            self.previous.as_ref().is_some_and(|p| p.folders)
        }
        fn known_extensions(&self, _scope: Scope) -> Option<Vec<String>> {
            self.previous.as_ref().and_then(|p| p.known.clone())
        }
        fn record_known_extensions(&self, scope: Scope) -> io::Result<()> {
            self.record(format!("record_known_extensions:{}", tag(scope)))
        }
        fn register_clsid(&self, scope: Scope, _dll_path: &Path) -> io::Result<()> {
            self.record(format!("register_clsid:{}", tag(scope)))
        }
        fn register_preview_clsid(&self, scope: Scope, _dll_path: &Path) -> io::Result<()> {
            self.record(format!("register_preview_clsid:{}", tag(scope)))
        }
        fn register_extension(&self, scope: Scope, ext: &'static str) -> io::Result<()> {
            self.record(format!("register_extension:{}:{ext}", tag(scope)))
        }
        fn register_preview_extension(&self, scope: Scope, ext: &'static str) -> io::Result<()> {
            self.record(format!("register_preview_extension:{}:{ext}", tag(scope)))
        }
        fn register_folders(&self, scope: Scope, _dll_path: &Path) -> io::Result<()> {
            self.record(format!("register_folders:{}", tag(scope)))
        }
        fn unregister_extension(&self, scope: Scope, ext: &'static str) -> io::Result<()> {
            self.record(format!("unregister_extension:{}:{ext}", tag(scope)))
        }
        fn unregister_preview_extension(&self, scope: Scope, ext: &'static str) -> io::Result<()> {
            self.record(format!("unregister_preview_extension:{}:{ext}", tag(scope)))
        }
        fn unregister_clsid(&self, scope: Scope) -> io::Result<()> {
            self.record(format!("unregister_clsid:{}", tag(scope)))
        }
        fn unregister_preview_clsid(&self, scope: Scope) -> io::Result<()> {
            self.record(format!("unregister_preview_clsid:{}", tag(scope)))
        }
        fn unregister_folders(&self, scope: Scope) -> io::Result<()> {
            self.record(format!("unregister_folders:{}", tag(scope)))
        }
        fn notify_assoc_changed(&self) {
            *self.notify_called.borrow_mut() = true;
        }
        fn remove_temp_files(&self) {
            *self.temp_files_removed.borrow_mut() = true;
        }
    }

    // ----- run_install ----------------------------------------------------

    #[test]
    fn install_registers_clsids_then_every_extension_and_notifies() {
        let ops = MockCliOps::new();
        assert_eq!(run_install(&ops), EXIT_OK);
        assert!(*ops.notify_called.borrow());

        let calls = ops.calls.borrow();
        // Both CLSIDs first, in thumbnail → preview order.
        assert_eq!(calls[0], "register_clsid:user");
        assert_eq!(calls[1], "register_preview_clsid:user");
        // Then thumbnail + preview bindings for every extension, the
        // folders, and the known-extension list last.
        assert_eq!(calls.len(), 2 + registry::EXTENSIONS.len() * 2 + 2);
        assert_eq!(calls[calls.len() - 2], "register_folders:user");
        assert_eq!(calls.last().unwrap(), "record_known_extensions:user");
        for (i, &ext) in registry::EXTENSIONS.iter().enumerate() {
            assert_eq!(calls[2 + i * 2], format!("register_extension:user:{ext}"));
            assert_eq!(
                calls[3 + i * 2],
                format!("register_preview_extension:user:{ext}")
            );
        }
    }

    #[test]
    fn install_targets_the_scope_reported_by_elevation() {
        let ops = MockCliOps::new().with_scope(Scope::PerMachine);
        assert_eq!(run_install(&ops), EXIT_OK);
        assert!(
            ops.calls.borrow().iter().all(|c| c.contains(":machine")),
            "every registration must hit the elevated hive"
        );
    }

    #[test]
    fn install_with_an_explicit_scope_ignores_elevation() {
        // Elevated setup, "install for me only".
        let ops = MockCliOps::new().with_scope(Scope::PerMachine);
        assert_eq!(run_install_in(&ops, Scope::PerUser), EXIT_OK);
        assert!(ops.calls.borrow().iter().all(|c| c.contains(":user")));
    }

    #[test]
    fn install_args_accept_only_an_optional_scope() {
        let args = |list: &[&str]| list.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(parse_install_args(&args(&[])), Ok(None));
        assert_eq!(
            parse_install_args(&args(&["--scope", "user"])),
            Ok(Some(Scope::PerUser))
        );
        assert_eq!(
            parse_install_args(&args(&["--scope", "machine"])),
            Ok(Some(Scope::PerMachine))
        );
        assert!(parse_install_args(&args(&["--scope"])).is_err());
        assert!(parse_install_args(&args(&["--scope", "all"])).is_err());
        assert!(parse_install_args(&args(&["--scope", "user", "x"])).is_err());
        assert!(parse_install_args(&args(&["user"])).is_err());
    }

    #[test]
    fn scope_args_round_trip() {
        for scope in [Scope::PerUser, Scope::PerMachine] {
            assert_eq!(parse_scope(scope_arg(scope)), Some(scope));
        }
    }

    #[test]
    fn apply_shell_rejects_bad_arguments_before_touching_anything() {
        let args = |list: &[&str]| list.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(run_apply_shell(&args(&[])), EXIT_USAGE);
        assert_eq!(run_apply_shell(&args(&["everyone", "+.zip"])), EXIT_USAGE);
        assert_eq!(run_apply_shell(&args(&["user", "+.exe"])), EXIT_USAGE);
        assert_eq!(run_apply_shell(&args(&["user", "zip"])), EXIT_USAGE);
    }

    #[test]
    fn install_returns_2_when_dll_is_missing() {
        let ops = MockCliOps::new().without_dll();
        assert_eq!(run_install(&ops), EXIT_DLL_NOT_FOUND);
        assert!(ops.calls.borrow().is_empty(), "no registry writes");
        assert!(!*ops.notify_called.borrow());
    }

    #[test]
    fn install_returns_3_when_thumbnail_clsid_fails() {
        let ops = MockCliOps::new().fail_on("register_clsid:user");
        assert_eq!(run_install(&ops), EXIT_CLSID_FAILED);
        // Aborts before any extension binding, and Explorer is not
        // told to reload a registration that was never written.
        assert_eq!(ops.calls.borrow().len(), 1);
        assert!(!*ops.notify_called.borrow());
    }

    #[test]
    fn install_returns_3_when_preview_clsid_fails() {
        let ops = MockCliOps::new().fail_on("register_preview_clsid:user");
        assert_eq!(run_install(&ops), EXIT_CLSID_FAILED);
        assert_eq!(ops.calls.borrow().len(), 2);
        assert!(!*ops.notify_called.borrow());
    }

    #[test]
    fn install_returns_4_when_an_extension_binding_fails() {
        let ext = registry::EXTENSIONS[2];
        let ops = MockCliOps::new().fail_on(&format!("register_extension:user:{ext}"));
        assert_eq!(run_install(&ops), EXIT_EXTENSION_FAILED);
        // Stops at the failing extension: both CLSIDs, two full
        // extensions before it, then the failing call itself.
        assert_eq!(ops.calls.borrow().len(), 2 + 2 * 2 + 1);
        assert!(!*ops.notify_called.borrow());
    }

    #[test]
    fn install_returns_4_when_a_preview_extension_binding_fails() {
        let ext = registry::EXTENSIONS[0];
        let ops = MockCliOps::new().fail_on(&format!("register_preview_extension:user:{ext}"));
        assert_eq!(run_install(&ops), EXIT_EXTENSION_FAILED);
        assert!(!*ops.notify_called.borrow());
    }

    #[test]
    fn install_returns_4_when_the_folder_binding_fails() {
        let ops = MockCliOps::new().fail_on("register_folders:user");
        assert_eq!(run_install(&ops), EXIT_EXTENSION_FAILED);
        assert!(!*ops.notify_called.borrow());
    }

    #[test]
    fn install_returns_3_when_recording_known_extensions_fails() {
        let ops = MockCliOps::new().fail_on("record_known_extensions:user");
        assert_eq!(run_install(&ops), EXIT_CLSID_FAILED);
        assert!(!*ops.notify_called.borrow());
    }

    // ----- run_install over an existing install ---------------------------

    #[test]
    fn upgrade_keeps_extensions_the_user_switched_off() {
        let all = registry::EXTENSIONS;
        let bound: Vec<&'static str> = all.iter().copied().filter(|&e| e != ".zip").collect();
        let ops = MockCliOps::new().upgrading_from(&bound, true, Some(all));
        assert_eq!(run_install(&ops), EXIT_OK);

        let calls = ops.calls.borrow();
        assert!(!calls.contains(&"register_extension:user:.zip".to_string()));
        for &ext in &bound {
            assert!(calls.contains(&format!("register_extension:user:{ext}")));
        }
        // The DLL path may have moved, so the CLSID is always rewritten.
        assert!(calls.contains(&"register_clsid:user".to_string()));
        // A switched-off extension loses the preview handler as well,
        // including a binding left behind by an older build.
        assert!(!calls.contains(&"register_preview_extension:user:.zip".to_string()));
        assert!(calls.contains(&"unregister_preview_extension:user:.zip".to_string()));
        for &ext in &bound {
            assert!(calls.contains(&format!("register_preview_extension:user:{ext}")));
        }
        assert!(*ops.notify_called.borrow());
    }

    #[test]
    fn upgrade_keeps_the_preview_pane_switched_off() {
        let all = registry::EXTENSIONS;
        let ops = MockCliOps::new().upgrading_from(all, false, Some(all));
        assert_eq!(run_install(&ops), EXIT_OK);

        let calls = ops.calls.borrow();
        assert!(calls.iter().all(|c| !c.starts_with("register_preview_")));
        assert_eq!(
            calls.len(),
            1 + all.len() + 2,
            "thumbnail CLSID, every thumbnail binding, folders, known list"
        );
    }

    #[test]
    fn upgrade_enables_folders_once_and_then_keeps_the_choice() {
        let all = registry::EXTENSIONS;
        let with_folders = [all, &[registry::FOLDER_FEATURE]].concat();
        let registers = |ops: MockCliOps| {
            assert_eq!(run_install(&ops), EXIT_OK);
            let calls = ops.calls.borrow();
            calls.contains(&"register_folders:user".to_string())
        };
        let from = |known| MockCliOps::new().upgrading_from(all, true, known);
        // Builds that never offered it.
        assert!(registers(from(None)));
        assert!(registers(from(Some(all))));
        // Offered: off stays off, on stays on.
        assert!(!registers(from(Some(&with_folders))));
        assert!(registers(from(Some(&with_folders)).with_folders()));
    }

    #[test]
    fn upgrade_enables_extensions_the_previous_build_did_not_offer() {
        // The previous build knew everything but `.epub`, so its missing
        // binding is "new format", not "switched off".
        let all = registry::EXTENSIONS;
        let known: Vec<&str> = all.iter().copied().filter(|&e| e != ".epub").collect();
        let bound: Vec<&'static str> = all
            .iter()
            .copied()
            .filter(|&e| e != ".epub" && e != ".rar")
            .collect();
        let ops = MockCliOps::new().upgrading_from(&bound, true, Some(&known));
        assert_eq!(run_install(&ops), EXIT_OK);

        let calls = ops.calls.borrow();
        assert!(calls.contains(&"register_extension:user:.epub".to_string()));
        assert!(!calls.contains(&"register_extension:user:.rar".to_string()));
    }

    #[test]
    fn upgrade_from_a_build_without_a_known_list_uses_the_frozen_one() {
        let bound: Vec<&'static str> = registry::PRE_TRACKING_EXTENSIONS
            .iter()
            .copied()
            .filter(|&e| e != ".cbz")
            .collect();
        let ops = MockCliOps::new().upgrading_from(&bound, true, None);
        assert_eq!(run_install(&ops), EXIT_OK);

        let calls = ops.calls.borrow();
        assert!(!calls.contains(&"register_extension:user:.cbz".to_string()));
        // Added after the frozen list, so it was never switched off.
        assert!(calls.contains(&"register_extension:user:.tar".to_string()));
        assert!(calls.contains(&"record_known_extensions:user".to_string()));
    }

    // ----- run_uninstall --------------------------------------------------

    #[test]
    fn uninstall_cleans_both_hives_and_notifies() {
        let ops = MockCliOps::new();
        assert_eq!(run_uninstall(&ops), EXIT_OK);
        assert!(*ops.notify_called.borrow());
        assert!(*ops.temp_files_removed.borrow());

        let calls = ops.calls.borrow();
        // Per scope: thumbnail + preview unbind per extension, then
        // both CLSID removals and the folders. Machine first
        // (Scope::ALL order).
        let per_scope = registry::EXTENSIONS.len() * 2 + 3;
        assert_eq!(calls.len(), per_scope * 2);
        assert!(calls[..per_scope].iter().all(|c| c.contains(":machine")));
        assert!(calls[per_scope..].iter().all(|c| c.contains(":user")));
        for scope in ["machine", "user"] {
            assert!(calls.contains(&format!("unregister_clsid:{scope}")));
            assert!(calls.contains(&format!("unregister_preview_clsid:{scope}")));
            assert!(calls.contains(&format!("unregister_folders:{scope}")));
            for &ext in registry::EXTENSIONS {
                assert!(calls.contains(&format!("unregister_extension:{scope}:{ext}")));
                assert!(calls.contains(&format!("unregister_preview_extension:{scope}:{ext}")));
            }
        }
    }

    #[test]
    fn uninstall_reports_a_single_failure_without_stopping() {
        let ops = MockCliOps::new().fail_on("unregister_clsid:machine");
        assert_eq!(run_uninstall(&ops), EXIT_UNINSTALL_INCOMPLETE);
        let per_scope = registry::EXTENSIONS.len() * 2 + 3;
        assert_eq!(ops.calls.borrow().len(), per_scope * 2, "nothing skipped");
    }

    #[test]
    fn uninstall_is_best_effort_and_reports_failures() {
        // Fail every single unregister call — typically AccessDenied
        // on HKLM from a non-elevated uninstaller. The driver must
        // keep going, still notify Explorer, and say it was incomplete.
        let ops = MockCliOps::new();
        for scope in ["machine", "user"] {
            ops.fail_on
                .borrow_mut()
                .push(format!("unregister_clsid:{scope}"));
            ops.fail_on
                .borrow_mut()
                .push(format!("unregister_preview_clsid:{scope}"));
            ops.fail_on
                .borrow_mut()
                .push(format!("unregister_folders:{scope}"));
            for &ext in registry::EXTENSIONS {
                ops.fail_on
                    .borrow_mut()
                    .push(format!("unregister_extension:{scope}:{ext}"));
                ops.fail_on
                    .borrow_mut()
                    .push(format!("unregister_preview_extension:{scope}:{ext}"));
            }
        }
        assert_eq!(run_uninstall(&ops), EXIT_UNINSTALL_INCOMPLETE);
        let per_scope = registry::EXTENSIONS.len() * 2 + 3;
        assert_eq!(ops.calls.borrow().len(), per_scope * 2, "nothing skipped");
        assert!(*ops.notify_called.borrow());
        assert!(*ops.temp_files_removed.borrow());
    }
}
