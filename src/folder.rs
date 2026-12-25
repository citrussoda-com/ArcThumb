//! Thumbnails for folders that hold archives.
//!
//! Windows draws a picture into the folder icon when the folder holds
//! pictures, or files like `.cbz` that have a thumbnail. It skips the
//! archive types it can open itself, because it counts them as folders.
//! `ArcThumbFolderProvider` fills that gap: it is bound to `Directory`
//! and draws the folder icon for folders where only such archives could
//! give a picture.
//!
//! Three things differ from the thumbnail provider in `com`:
//!
//! - A folder has no stream, so the class takes the item itself
//!   (`IInitializeWithItem`). Windows does not offer that to handlers in
//!   its separate thumbnail process, so this one runs **inside
//!   Explorer**. It therefore never opens an archive itself. It asks the
//!   shell for the archive's thumbnail, which comes from the thumbnail
//!   cache or from `ArcThumbProvider` in that separate process.
//! - `Initialize` decides everything. When it fails, Explorer falls back
//!   to its own folder picture. When `GetThumbnail` fails, the folder is
//!   left with a plain icon instead.
//! - The bitmap replaces the whole icon, so the folder around the picture
//!   has to be drawn too. See `folder_art`.

use std::cell::RefCell;
use std::collections::HashMap;
use std::os::windows::fs::MetadataExt;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::Path;

use image::RgbaImage;
use windows::Win32::Foundation::{E_FAIL, E_POINTER, SIZE};
use windows::Win32::Graphics::Gdi::{DeleteObject, HBITMAP, HGDIOBJ};
use windows::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_HIDDEN, FILE_ATTRIBUTE_OFFLINE,
    FILE_ATTRIBUTE_READONLY, FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS, FILE_ATTRIBUTE_RECALL_ON_OPEN,
    FILE_ATTRIBUTE_SYSTEM,
};
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::UI::Shell::Common::{
    PERCEIVED, PERCEIVED_TYPE_AUDIO, PERCEIVED_TYPE_IMAGE, PERCEIVED_TYPE_VIDEO,
};
use windows::Win32::UI::Shell::{
    ASSOCF_INIT_IGNOREUNKNOWN, ASSOCSTR_SHELLEXTENSION, AssocGetPerceivedType, AssocQueryStringW,
    FCS_READ, FCSM_ICONFILE, IInitializeWithItem, IInitializeWithItem_Impl, IShellItem,
    IShellItemImageFactory, IThumbnailProvider, IThumbnailProvider_Impl,
    SHCreateItemFromParsingName, SHFOLDERCUSTOMSETTINGS, SHGetSetFolderCustomSettings,
    SIGDN_FILESYSPATH, SIIGBF_THUMBNAILONLY, WTS_ALPHATYPE, WTSAT_ARGB,
};
use windows::core::{Error, GUID, HSTRING, PWSTR, Ref, Result, implement};

use crate::registry::{self, Scope};
use crate::{alog, bitmap, folder_art, limits, resize, settings};

/// CLSID of the folder thumbnail provider.
/// **DO NOT CHANGE** — baked into users' registries on install.
pub const CLSID_ARCTHUMB_FOLDER: GUID = GUID::from_u128(0x62484A13_92B3_495B_9D22_C4DF373E55B7);

/// The archive types that Windows opens as folders. Every other type
/// ArcThumb handles already shows up on the folder without our help.
const OPENED_AS_FOLDER: &[&str] = &[".zip", ".rar", ".7z", ".tar"];

/// How many archives to try before leaving the folder to Windows. The
/// first may hold no images, and each try can mean unpacking a file.
const MAX_ARCHIVES_TRIED: usize = 3;

/// How many directory entries to look at. Keeps huge folders quick.
const MAX_ENTRIES: usize = 5000;

/// The size Explorer asks for in practice, whatever the icon size.
const USUAL_SIZE: u32 = 256;

// =============================================================================
// COM object
// =============================================================================

/// `Agile = false` for the same reason as in `com::ArcThumbProvider`.
#[implement(IThumbnailProvider, IInitializeWithItem, Agile = false)]
#[derive(Default)]
pub struct ArcThumbFolderProvider {
    found: RefCell<Option<Found>>,
}

struct Found {
    /// The archive whose thumbnail goes on the folder.
    archive: String,
    /// The finished icon at `USUAL_SIZE`.
    icon: RgbaImage,
}

// SAFETY: as for `com::ArcThumbProvider`. The class is registered as
// apartment-threaded and is not agile, so one thread does everything.
unsafe impl Send for ArcThumbFolderProvider {}
unsafe impl Sync for ArcThumbFolderProvider {}

impl IInitializeWithItem_Impl for ArcThumbFolderProvider_Impl {
    fn Initialize(&self, item: Ref<'_, IShellItem>, _grfmode: u32) -> Result<()> {
        guard("folder Initialize", || {
            let found = find(&path_of(item.ok()?)?).ok_or_else(fail)?;
            *self.found.borrow_mut() = Some(found);
            Ok(())
        })
    }
}

impl IThumbnailProvider_Impl for ArcThumbFolderProvider_Impl {
    fn GetThumbnail(
        &self,
        cx: u32,
        phbmp: *mut HBITMAP,
        pdwalpha: *mut WTS_ALPHATYPE,
    ) -> Result<()> {
        guard("folder GetThumbnail", || {
            if phbmp.is_null() || pdwalpha.is_null() {
                return Err(E_POINTER.into());
            }
            let found = self.found.borrow();
            let found = found.as_ref().ok_or_else(fail)?;
            let size = cx.clamp(limits::MIN_THUMBNAIL_SIZE, limits::MAX_THUMBNAIL_SIZE);
            let hbmp = if size == USUAL_SIZE {
                bitmap::from_rgba(&found.icon)?
            } else {
                let icon = draw(&found.archive, size)
                    .or_else(|| resize::fit_square(&found.icon.clone().into(), size).ok())
                    .ok_or_else(fail)?;
                bitmap::from_rgba(&icon)?
            };
            unsafe {
                *phbmp = hbmp;
                *pdwalpha = WTSAT_ARGB;
            }
            Ok(())
        })
    }
}

fn fail() -> Error {
    Error::from_hresult(E_FAIL)
}

/// Turn a panic into an error. This code runs inside Explorer.
fn guard(what: &str, f: impl FnOnce() -> Result<()>) -> Result<()> {
    catch_unwind(AssertUnwindSafe(f)).unwrap_or_else(|_| {
        alog!("PANIC caught in {what}");
        Err(fail())
    })
}

fn path_of(item: &IShellItem) -> Result<String> {
    unsafe {
        let raw = item.GetDisplayName(SIGDN_FILESYSPATH)?;
        let path = raw.to_string();
        CoTaskMemFree(Some(raw.0 as *const _));
        path.map_err(|_| fail())
    }
}

// =============================================================================
// Choosing the picture
// =============================================================================

/// Find the archive for a folder and draw the icon, or `None` to leave
/// the folder to Windows.
fn find(folder: &str) -> Option<Found> {
    let archives = pick_archives(entries_of(folder), shown_by_windows, |ext| {
        Scope::ALL
            .iter()
            .any(|&scope| registry::is_extension_registered(scope, ext))
    })?;
    if has_own_icon(folder) {
        return None;
    }
    archives.into_iter().find_map(|name| {
        let archive = Path::new(folder).join(name).to_str()?.to_owned();
        let icon = draw(&archive, USUAL_SIZE)?;
        alog!("folder {folder}: {archive}");
        Some(Found { archive, icon })
    })
}

/// Name and `FILE_ATTRIBUTE_*` bits of what is in the folder. Both come
/// with the directory listing, so no file is opened.
fn entries_of(folder: &str) -> impl Iterator<Item = (String, u32)> {
    std::fs::read_dir(folder)
        .into_iter()
        .flatten()
        .take(MAX_ENTRIES)
        .filter_map(|entry| {
            let entry = entry.ok()?;
            let attributes = entry.metadata().ok()?.file_attributes();
            Some((entry.file_name().into_string().ok()?, attributes))
        })
}

/// The archives to try, best first, or `None` if the folder holds none
/// or holds a file that gives Windows a picture of its own.
///
/// `shown_by_windows` and `enabled` take a lowercase extension with its
/// dot. They are asked once per extension.
fn pick_archives(
    entries: impl Iterator<Item = (String, u32)>,
    shown_by_windows: impl Fn(&str) -> bool,
    enabled: impl Fn(&str) -> bool,
) -> Option<Vec<String>> {
    // Reading a file that is only in the cloud would download it.
    let unusable = FILE_ATTRIBUTE_HIDDEN
        | FILE_ATTRIBUTE_OFFLINE
        | FILE_ATTRIBUTE_RECALL_ON_OPEN
        | FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS;

    let mut archives = Vec::new();
    let mut answers: HashMap<String, bool> = HashMap::new();
    for (name, attributes) in entries {
        if attributes & FILE_ATTRIBUTE_DIRECTORY.0 != 0 {
            continue;
        }
        let Some(dot) = name.rfind('.') else { continue };
        let ext = name[dot..].to_ascii_lowercase();
        let is_archive = OPENED_AS_FOLDER.contains(&ext.as_str());
        let yes = *answers.entry(ext).or_insert_with_key(|ext| {
            if is_archive {
                enabled(ext)
            } else {
                shown_by_windows(ext)
            }
        });
        match (is_archive, yes) {
            (false, true) => return None,
            (true, true) if attributes & unusable.0 == 0 => archives.push(name),
            _ => {}
        }
    }
    let settings = settings::current();
    archives.sort_by(|a, b| settings.compare_names(a, b));
    archives.truncate(MAX_ARCHIVES_TRIED);
    (!archives.is_empty()).then_some(archives)
}

/// Does Windows put files of this type on the folder icon by itself?
fn shown_by_windows(ext: &str) -> bool {
    let ext = HSTRING::from(ext);
    let mut kind = PERCEIVED::default();
    let mut flags = 0;
    let known = unsafe { AssocGetPerceivedType(&ext, &mut kind, &mut flags, None) }.is_ok();
    if known
        && [
            PERCEIVED_TYPE_IMAGE,
            PERCEIVED_TYPE_VIDEO,
            PERCEIVED_TYPE_AUDIO,
        ]
        .contains(&kind)
    {
        return true;
    }
    // Anything else with a thumbnail handler, such as `.cbz` or `.pdf`.
    let iid = HSTRING::from(registry::IID_ITHUMBNAILPROVIDER);
    let mut clsid = [0u16; 64];
    let mut len = clsid.len() as u32;
    unsafe {
        AssocQueryStringW(
            ASSOCF_INIT_IGNOREUNKNOWN,
            ASSOCSTR_SHELLEXTENSION,
            &ext,
            &iid,
            Some(PWSTR(clsid.as_mut_ptr())),
            &mut len,
        )
    }
    .is_ok()
}

/// Did the user or Windows give this folder its own icon? Only folders
/// marked read-only or system can have one.
fn has_own_icon(folder: &str) -> bool {
    let customised = FILE_ATTRIBUTE_READONLY | FILE_ATTRIBUTE_SYSTEM;
    let marked = std::fs::metadata(folder).is_ok_and(|m| m.file_attributes() & customised.0 != 0);
    if !marked {
        return false;
    }
    let mut icon = [0u16; 260];
    let mut custom = SHFOLDERCUSTOMSETTINGS {
        dwSize: size_of::<SHFOLDERCUSTOMSETTINGS>() as u32,
        dwMask: FCSM_ICONFILE,
        pszIconFile: PWSTR(icon.as_mut_ptr()),
        cchIconFile: icon.len() as u32,
        ..Default::default()
    };
    unsafe { SHGetSetFolderCustomSettings(&mut custom, &HSTRING::from(folder), FCS_READ) }.is_ok()
        && icon[0] != 0
}

// =============================================================================
// Drawing
// =============================================================================

fn draw(archive: &str, size: u32) -> Option<RgbaImage> {
    let picture = thumbnail_of(archive, size)?;
    folder_art::draw(&picture, size)
}

/// The thumbnail the shell has, or makes, for a file.
fn thumbnail_of(path: &str, size: u32) -> Option<RgbaImage> {
    let side = i32::try_from(size).ok()?;
    unsafe {
        let factory: IShellItemImageFactory =
            SHCreateItemFromParsingName(&HSTRING::from(path), None).ok()?;
        let hbmp = factory
            .GetImage(SIZE { cx: side, cy: side }, SIIGBF_THUMBNAILONLY)
            .ok()?;
        let image = bitmap::to_rgba(hbmp, bitmap::Alpha::Premultiplied);
        let _ = DeleteObject(HGDIOBJ(hbmp.0));
        image
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NORMAL: u32 = 0x80;

    /// Runs the rule with `.jpg` and `.cbz` shown by Windows and `.rar`
    /// switched off in ArcThumb.
    fn pick(entries: &[(&str, u32)]) -> Option<Vec<String>> {
        pick_archives(
            entries.iter().map(|&(name, a)| (name.to_string(), a)),
            |ext| [".jpg", ".cbz"].contains(&ext),
            |ext| ext != ".rar",
        )
    }

    fn pick_names(names: &[&str]) -> Option<Vec<String>> {
        pick(&names.iter().map(|&n| (n, NORMAL)).collect::<Vec<_>>())
    }

    #[test]
    fn archives_come_in_name_order() {
        assert_eq!(
            pick_names(&["b10.zip", "notes.txt", "B2.ZIP", "b3.7z", "b1.tar"]).unwrap(),
            ["b1.tar", "B2.ZIP", "b3.7z"]
        );
    }

    #[test]
    fn files_windows_can_show_win() {
        assert_eq!(pick_names(&["a.zip", "photo.JPG"]), None);
        assert_eq!(pick_names(&["book.cbz", "a.zip"]), None);
    }

    #[test]
    fn folders_without_a_usable_archive_are_left_alone() {
        assert_eq!(pick_names(&[]), None);
        assert_eq!(pick_names(&["notes.txt", "README"]), None);
        assert_eq!(pick_names(&["off.rar"]), None);
        assert_eq!(pick(&[("dir.zip", FILE_ATTRIBUTE_DIRECTORY.0)]), None);
        assert_eq!(pick(&[("h.zip", FILE_ATTRIBUTE_HIDDEN.0)]), None);
        let in_cloud = NORMAL | FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS.0;
        assert_eq!(pick(&[("cloud.zip", in_cloud)]), None);
    }

    #[test]
    fn a_folder_is_read_from_disk() {
        let dir = std::env::temp_dir().join(format!("arcthumb-folder-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("sub.zip")).unwrap();
        std::fs::write(dir.join("a.zip"), b"x").unwrap();
        let mut seen: Vec<_> = entries_of(dir.to_str().unwrap())
            .map(|(name, a)| (name, a & FILE_ATTRIBUTE_DIRECTORY.0 != 0))
            .collect();
        std::fs::remove_dir_all(&dir).unwrap();
        seen.sort();
        assert_eq!(seen, [("a.zip".into(), false), ("sub.zip".into(), true)]);
        assert_eq!(entries_of(dir.to_str().unwrap()).count(), 0);
    }
}
