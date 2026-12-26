//! Checks on one file the user picked: can ArcThumb read it, and does
//! Windows hold its preview back.

use std::io;
use std::path::{Path, PathBuf};

use arcthumb::registry;
use slint::{Rgba8Pixel, SharedPixelBuffer};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
    CoTaskMemFree, CoUninitialize,
};
use windows::Win32::UI::Input::KeyboardAndMouse::GetActiveWindow;
use windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC;
use windows::Win32::UI::Shell::{FileOpenDialog, IFileOpenDialog, SIGDN_FILESYSPATH};
use windows::core::{HSTRING, PCWSTR};

/// Pixels on the longer side; the window shows it at half that size or
/// less.
const THUMBNAIL_SIZE: u32 = 256;

/// Let the user pick a file. `None` if they cancel.
pub fn pick_file(archives_label: &str, all_label: &str) -> Option<PathBuf> {
    let patterns: Vec<String> = registry::EXTENSIONS
        .iter()
        .map(|ext| format!("*{ext}"))
        .collect();
    let patterns = HSTRING::from(patterns.join(";"));
    let archives_label = HSTRING::from(archives_label);
    let all_label = HSTRING::from(all_label);
    let everything = HSTRING::from("*.*");
    let filters = [
        COMDLG_FILTERSPEC {
            pszName: PCWSTR(archives_label.as_ptr()),
            pszSpec: PCWSTR(patterns.as_ptr()),
        },
        COMDLG_FILTERSPEC {
            pszName: PCWSTR(all_label.as_ptr()),
            pszSpec: PCWSTR(everything.as_ptr()),
        },
    ];

    unsafe {
        let initialized = CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_ok();
        let picked = (|| {
            let dialog: IFileOpenDialog =
                CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER)?;
            dialog.SetFileTypes(&filters)?;
            // Cancelling is an error as well.
            dialog.Show(Some(GetActiveWindow()))?;
            let name = dialog.GetResult()?.GetDisplayName(SIGDN_FILESYSPATH)?;
            let path = PathBuf::from(name.to_hstring().to_os_string());
            CoTaskMemFree(Some(name.0 as *const _));
            windows::core::Result::Ok(path)
        })();
        if initialized {
            CoUninitialize();
        }
        picked.ok()
    }
}

/// The thumbnail Explorer would get for this file, or `None` if ArcThumb
/// can't make one. Can take a while, so call it off the UI thread.
pub fn make_thumbnail(path: &Path) -> Option<SharedPixelBuffer<Rgba8Pixel>> {
    // The decoders run on whatever the user picked. In Explorer the DLL
    // catches their panics, so do the same here.
    let image = std::panic::catch_unwind(|| arcthumb::thumbnail_of_file(path, THUMBNAIL_SIZE).ok())
        .ok()
        .flatten()?;
    Some(SharedPixelBuffer::clone_from_slice(
        image.as_raw(),
        image.width(),
        image.height(),
    ))
}

/// The file's extension as ArcThumb spells it, e.g. `".zip"`.
pub fn dotted_extension(path: &Path) -> String {
    path.extension()
        .map(|ext| format!(".{}", ext.to_string_lossy().to_ascii_lowercase()))
        .unwrap_or_default()
}

/// The hidden stream in which browsers note where a file came from.
fn zone_stream(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(":Zone.Identifier");
    name.into()
}

/// Is the file marked as coming from the internet? Explorer shows no
/// preview for such files (Windows updates since October 2025).
pub fn is_blocked(path: &Path) -> bool {
    std::fs::read(zone_stream(path))
        .is_ok_and(|bytes| is_internet_zone(&String::from_utf8_lossy(&bytes)))
}

/// Zone 3 is the internet and 4 is restricted sites.
fn is_internet_zone(stream: &str) -> bool {
    stream
        .lines()
        .filter_map(|line| line.trim().strip_prefix("ZoneId="))
        .any(|zone| zone.trim().parse::<u32>().is_ok_and(|zone| zone >= 3))
}

/// What "Unblock" in the file's Properties does.
pub fn unblock(path: &Path) -> io::Result<()> {
    std::fs::remove_file(zone_stream(path))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_internet_and_restricted_zones_block() {
        assert!(is_internet_zone(
            "[ZoneTransfer]\r\nZoneId=3\r\nHostUrl=https://example.com/\r\n"
        ));
        assert!(is_internet_zone("[ZoneTransfer]\r\nZoneId=4"));
        assert!(!is_internet_zone("[ZoneTransfer]\r\nZoneId=1\r\n"));
        assert!(!is_internet_zone(""));
        assert!(!is_internet_zone("HostUrl=https://example.com/?ZoneId=3"));
    }

    #[test]
    fn dotted_extension_is_lowercase() {
        assert_eq!(dotted_extension(Path::new(r"C:\a\B.ZIP")), ".zip");
        assert_eq!(dotted_extension(Path::new(r"C:\a\none")), "");
    }

    #[test]
    fn unreadable_file_gives_no_thumbnail() {
        assert!(make_thumbnail(Path::new(r"C:\no\such\file.zip")).is_none());
    }

    /// Needs NTFS: Wine has no alternate data streams.
    #[test]
    #[ignore = "needs NTFS; run by e2e.yml"]
    fn unblock_removes_the_mark_and_keeps_the_file() {
        let path = std::env::temp_dir().join(format!("arcthumb-zone-{}.zip", std::process::id()));
        std::fs::write(&path, b"content").unwrap();
        assert!(!is_blocked(&path));
        std::fs::write(zone_stream(&path), "[ZoneTransfer]\r\nZoneId=3\r\n").unwrap();
        assert!(is_blocked(&path));
        unblock(&path).unwrap();
        assert!(!is_blocked(&path));
        assert_eq!(std::fs::read(&path).unwrap(), b"content");
        std::fs::remove_file(&path).unwrap();
    }
}
