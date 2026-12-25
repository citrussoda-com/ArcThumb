//! Find out why thumbnails or previews don't show up.
//!
//! [`Report::collect`] reads the state of the machine and changes
//! nothing. What counts as a problem is decided by small pure functions,
//! so the rules can be tested without touching the registry. Turning a
//! report into the text on screen is `diagnosis_view`'s job.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use arcthumb::association::{self, HandlerType};
use arcthumb::registry::{self, Scope};
use winreg::RegKey;
use winreg::enums::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE};

use crate::{cli, shell_settings};

/// Who makes the thumbnail or preview for one file type.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Owner {
    ArcThumb,
    Nobody,
    Other {
        clsid: String,
        program: Option<String>,
        /// ArcThumb is registered for the type, but Windows prefers the
        /// other handler. Registering again would not change that.
        overrides_us: bool,
    },
}

/// `slot_is_ours`: our own entry for the type is in place.
/// `active`: the handler Windows picks, as a CLSID.
fn owner(slot_is_ours: bool, active: Option<String>, own_clsid: &str) -> Owner {
    match active {
        Some(clsid) if clsid.eq_ignore_ascii_case(own_clsid) => Owner::ArcThumb,
        Some(clsid) => Owner::Other {
            program: association::handler_name(&clsid),
            clsid,
            overrides_us: slot_is_ours,
        },
        None if slot_is_ours => Owner::ArcThumb,
        None => Owner::Nobody,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileType {
    pub ext: &'static str,
    /// Ticked in the Files tab.
    pub enabled: bool,
    pub thumbnail: Owner,
    pub preview: Owner,
}

/// Where a handler's DLL is registered, and whether it is there.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Registration {
    Ok(PathBuf),
    Missing,
    DllGone(PathBuf),
}

impl Registration {
    fn of(dll: Option<PathBuf>) -> Self {
        match dll {
            None => Self::Missing,
            Some(path) if path.is_file() => Self::Ok(path),
            Some(path) => Self::DllGone(path),
        }
    }

    pub fn is_ok(&self) -> bool {
        matches!(self, Self::Ok(_))
    }
}

/// Windows' own switch for thumbnails.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowsThumbnails {
    On,
    /// "Always show icons, never thumbnails" is ticked.
    Off,
    /// A policy turns them off, so the user can't change it.
    OffByPolicy,
}

/// File types held by the same other program.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Conflict {
    pub program: Option<String>,
    pub overrides_us: bool,
    pub exts: Vec<&'static str>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Report {
    pub scope: Scope,
    pub provider: Registration,
    /// `None` while the preview pane is switched off.
    pub preview: Option<Registration>,
    /// Is the preview handler in Explorer's list? See
    /// `registry::is_preview_handler_listed`.
    pub preview_listed: bool,
    pub windows: WindowsThumbnails,
    /// Parallel to `registry::EXTENSIONS`.
    pub types: Vec<FileType>,
}

impl Report {
    pub fn collect(scope: Scope) -> Self {
        let types = registry::EXTENSIONS
            .iter()
            .map(|&ext| {
                let enabled = registry::is_extension_registered(scope, ext);
                FileType {
                    ext,
                    enabled,
                    thumbnail: owner(
                        enabled,
                        association::active_handler(ext, HandlerType::Thumbnail),
                        registry::CLSID_STR,
                    ),
                    preview: owner(
                        registry::is_preview_extension_registered(scope, ext),
                        association::active_handler(ext, HandlerType::Preview),
                        registry::PREVIEW_CLSID_STR,
                    ),
                }
            })
            .collect();
        Self {
            scope,
            provider: Registration::of(registry::read_registered_dll_path(&[scope])),
            preview: registry::is_preview_enabled(scope)
                .then(|| Registration::of(registry::read_registered_preview_dll_path(scope))),
            preview_listed: registry::is_preview_handler_listed(scope),
            windows: windows_thumbnails(),
            types,
        }
    }

    pub fn file_type(&self, ext: &str) -> Option<&FileType> {
        self.types.iter().find(|t| t.ext.eq_ignore_ascii_case(ext))
    }

    pub fn enabled_count(&self) -> usize {
        self.types.iter().filter(|t| t.enabled).count()
    }

    pub fn thumbnail_conflicts(&self) -> Vec<Conflict> {
        conflicts(self.types.iter().map(|t| (t.ext, &t.thumbnail)))
    }

    /// Only types ArcThumb is enabled for: with a type switched off, its
    /// preview is another program's business.
    pub fn preview_conflicts(&self) -> Vec<Conflict> {
        conflicts(
            self.types
                .iter()
                .filter(|t| t.enabled)
                .map(|t| (t.ext, &t.preview)),
        )
    }

    /// The preview pane is on, but part of its registration is missing.
    pub fn preview_is_broken(&self) -> bool {
        self.preview.as_ref().is_some_and(|registration| {
            !registration.is_ok()
                || !self.preview_listed
                || self
                    .types
                    .iter()
                    .any(|t| t.enabled && t.preview == Owner::Nobody)
        })
    }

    /// Plain text for a bug report. English on purpose, whatever the
    /// language of the window, and without the user's name in paths.
    pub fn to_text(&self) -> String {
        let mut s = String::new();
        let _ = writeln!(s, "ArcThumb {}", env!("CARGO_PKG_VERSION"));
        let _ = writeln!(s, "Windows build {}", windows_build());
        let _ = writeln!(s, "Install scope: {}", cli::scope_arg(self.scope));
        let _ = writeln!(s, "Thumbnail DLL: {}", registration_text(&self.provider));
        match &self.preview {
            None => s.push_str("Preview pane: off\n"),
            Some(registration) => {
                let _ = writeln!(s, "Preview DLL: {}", registration_text(registration));
                let _ = writeln!(s, "Preview handler listed: {}", self.preview_listed);
            }
        }
        let _ = writeln!(s, "Windows thumbnails: {:?}", self.windows);
        for t in &self.types {
            let _ = writeln!(
                s,
                "{}: {}; thumbnail: {}; preview: {}",
                t.ext,
                if t.enabled { "on" } else { "off" },
                owner_text(&t.thumbnail),
                owner_text(&t.preview)
            );
        }
        s
    }
}

/// Group the types that belong to another program, one group per program.
fn conflicts<'a>(types: impl Iterator<Item = (&'static str, &'a Owner)>) -> Vec<Conflict> {
    let mut found: Vec<Conflict> = Vec::new();
    for (ext, owner) in types {
        let Owner::Other {
            program,
            overrides_us,
            ..
        } = owner
        else {
            continue;
        };
        match found
            .iter_mut()
            .find(|c| c.program == *program && c.overrides_us == *overrides_us)
        {
            Some(conflict) => conflict.exts.push(ext),
            None => found.push(Conflict {
                program: program.clone(),
                overrides_us: *overrides_us,
                exts: vec![ext],
            }),
        }
    }
    found
}

fn windows_thumbnails() -> WindowsThumbnails {
    const POLICY: &str = r"Software\Microsoft\Windows\CurrentVersion\Policies\Explorer";
    let by_policy = [HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE].iter().any(|&hive| {
        RegKey::predef(hive)
            .open_subkey(POLICY)
            .and_then(|key| key.get_value::<u32, _>("DisableThumbnails"))
            .is_ok_and(|v| v != 0)
    });
    if by_policy {
        WindowsThumbnails::OffByPolicy
    } else if shell_settings::icons_only() {
        WindowsThumbnails::Off
    } else {
        WindowsThumbnails::On
    }
}

fn windows_build() -> String {
    let Ok(key) = RegKey::predef(HKEY_LOCAL_MACHINE)
        .open_subkey(r"SOFTWARE\Microsoft\Windows NT\CurrentVersion")
    else {
        return "unknown".into();
    };
    let build: String = key.get_value("CurrentBuildNumber").unwrap_or_default();
    match key.get_value::<u32, _>("UBR") {
        Ok(revision) => format!("{build}.{revision}"),
        Err(_) => build,
    }
}

fn registration_text(registration: &Registration) -> String {
    match registration {
        Registration::Ok(path) => without_user_name(path),
        Registration::Missing => "not registered".into(),
        Registration::DllGone(path) => format!("{} (file not found)", without_user_name(path)),
    }
}

fn owner_text(owner: &Owner) -> String {
    match owner {
        Owner::ArcThumb => "ArcThumb".into(),
        Owner::Nobody => "none".into(),
        Owner::Other { clsid, program, .. } => {
            format!("{} {clsid}", program.as_deref().unwrap_or("unknown"))
        }
    }
}

fn without_user_name(path: &Path) -> String {
    let home = std::env::var("USERPROFILE").unwrap_or_default();
    replace_home(&path.to_string_lossy(), &home)
}

fn replace_home(path: &str, home: &str) -> String {
    match path.get(..home.len()) {
        Some(start) if !home.is_empty() && start.eq_ignore_ascii_case(home) => {
            format!("%USERPROFILE%{}", &path[home.len()..])
        }
        _ => path.to_string(),
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;

    pub fn other(program: &str, overrides_us: bool) -> Owner {
        Owner::Other {
            clsid: "{OTHER}".into(),
            program: Some(program.into()),
            overrides_us,
        }
    }

    pub fn healthy() -> Report {
        let dll = PathBuf::from(r"C:\ArcThumb\arcthumb.dll");
        Report {
            scope: Scope::PerUser,
            provider: Registration::Ok(dll.clone()),
            preview: Some(Registration::Ok(dll)),
            preview_listed: true,
            windows: WindowsThumbnails::On,
            types: registry::EXTENSIONS
                .iter()
                .map(|&ext| FileType {
                    ext,
                    enabled: true,
                    thumbnail: Owner::ArcThumb,
                    preview: Owner::ArcThumb,
                })
                .collect(),
        }
    }

    #[test]
    fn owner_follows_what_windows_picks() {
        let ours = Some(registry::CLSID_STR.to_lowercase());
        let theirs = Some("{00000000-0000-0000-0000-00000000ABCD}".to_string());
        let own = registry::CLSID_STR;
        assert_eq!(owner(true, ours.clone(), own), Owner::ArcThumb);
        // Registered in the other hive.
        assert_eq!(owner(false, ours, own), Owner::ArcThumb);
        assert_eq!(owner(true, None, own), Owner::ArcThumb);
        assert_eq!(owner(false, None, own), Owner::Nobody);
        for slot_is_ours in [true, false] {
            assert!(matches!(
                owner(slot_is_ours, theirs.clone(), own),
                Owner::Other { overrides_us, .. } if overrides_us == slot_is_ours
            ));
        }
    }

    #[test]
    fn conflicts_are_grouped_by_program() {
        let mut report = healthy();
        report.types[3].thumbnail = other("A", false);
        report.types[4].thumbnail = other("B", false);
        report.types[5].thumbnail = other("A", false);
        let found = report.thumbnail_conflicts();
        assert_eq!(found.len(), 2);
        assert_eq!(found[0].exts, [".cbr", ".cb7"]);
        assert_eq!(found[1].exts, [".7z"]);
    }

    #[test]
    fn preview_conflicts_skip_types_that_are_off() {
        let mut report = healthy();
        report.types[0].preview = other("A", false);
        report.types[0].enabled = false;
        assert!(report.preview_conflicts().is_empty());
        report.types[0].enabled = true;
        assert_eq!(report.preview_conflicts().len(), 1);
    }

    #[test]
    fn preview_is_broken_when_any_part_is_missing() {
        assert!(!healthy().preview_is_broken());

        let mut unlisted = healthy();
        unlisted.preview_listed = false;
        assert!(unlisted.preview_is_broken());

        let mut unbound = healthy();
        unbound.types[2].preview = Owner::Nobody;
        assert!(unbound.preview_is_broken());

        let mut gone = healthy();
        gone.preview = Some(Registration::DllGone("x".into()));
        assert!(gone.preview_is_broken());

        // Switched off by the user is not broken.
        let mut off = unlisted;
        off.preview = None;
        assert!(!off.preview_is_broken());
    }

    #[test]
    fn report_text_hides_the_user_name() {
        assert_eq!(
            replace_home(r"c:\users\Dana\AppData\x.dll", r"C:\Users\dana"),
            r"%USERPROFILE%\AppData\x.dll"
        );
        assert_eq!(replace_home(r"D:\x.dll", r"C:\Users\dana"), r"D:\x.dll");
        assert_eq!(replace_home(r"D:\x.dll", ""), r"D:\x.dll");
    }

    #[test]
    fn report_text_names_the_other_program() {
        let mut report = healthy();
        report.types[0].thumbnail = other("Other Viewer", false);
        let text = report.to_text();
        assert!(text.contains(".zip: on; thumbnail: Other Viewer {OTHER}; preview: ArcThumb"));
    }
}
