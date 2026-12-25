//! Ask Windows which program's handler it uses for a file type.
//!
//! `registry` knows what ArcThumb wrote. Windows can still pick another
//! handler, for example one bound to the file type's ProgID instead of
//! its extension, so the diagnosis asks the shell for the result of its
//! own lookup.

use std::ffi::c_void;
use std::path::Path;

use windows::Win32::Storage::FileSystem::{
    GetFileVersionInfoSizeW, GetFileVersionInfoW, VerQueryValueW,
};
use windows::Win32::System::Environment::ExpandEnvironmentStringsW;
use windows::Win32::UI::Shell::{ASSOCF_NOTRUNCATE, ASSOCSTR_SHELLEXTENSION, AssocQueryStringW};
use windows::core::{HSTRING, PCWSTR, PWSTR};
use winreg::RegKey;
use winreg::enums::HKEY_CLASSES_ROOT;

use crate::registry::{IID_IPREVIEWHANDLER, IID_ITHUMBNAILPROVIDER};

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum HandlerType {
    Thumbnail,
    Preview,
}

/// The CLSID of the handler Windows uses for `ext` (`".zip"`), or `None`
/// if it finds none.
pub fn active_handler(ext: &str, handler: HandlerType) -> Option<String> {
    let iid = match handler {
        HandlerType::Thumbnail => IID_ITHUMBNAILPROVIDER,
        HandlerType::Preview => IID_IPREVIEWHANDLER,
    };
    // A CLSID string is 38 characters.
    let mut buf = [0u16; 64];
    let mut len = buf.len() as u32;
    unsafe {
        AssocQueryStringW(
            ASSOCF_NOTRUNCATE,
            ASSOCSTR_SHELLEXTENSION,
            &HSTRING::from(ext),
            &HSTRING::from(iid),
            Some(PWSTR(buf.as_mut_ptr())),
            &mut len,
        )
    }
    .ok()
    .ok()?;
    non_empty(from_wide(&buf))
}

/// A name for the program behind a handler that a person can recognise:
/// the product name in its DLL, else the name it registered, else the
/// DLL's file name.
pub fn handler_name(clsid: &str) -> Option<String> {
    let key = RegKey::predef(HKEY_CLASSES_ROOT)
        .open_subkey(format!("CLSID\\{clsid}"))
        .ok()?;
    let registered = key.get_value::<String, _>("").ok().and_then(non_empty);
    let dll = ["InprocServer32", "LocalServer32"]
        .iter()
        .find_map(|sub| key.open_subkey(sub).ok()?.get_value::<String, _>("").ok())
        .and_then(non_empty)
        .map(|path| expand(path.trim_matches('"')));

    let product = dll
        .as_deref()
        .and_then(product_name)
        .filter(|name| !is_part_of_windows(name));
    product.or(registered).or_else(|| {
        let name = Path::new(dll.as_deref()?).file_name()?;
        Some(name.to_string_lossy().into_owned())
    })
}

/// Windows' own DLLs, and `mscoree.dll` which hosts every .NET handler,
/// carry a product name that says nothing about the handler.
fn is_part_of_windows(product: &str) -> bool {
    product.starts_with("Microsoft") && (product.contains("Windows") || product.contains(".NET"))
}

/// `ProductName` from a file's version information.
fn product_name(path: &str) -> Option<String> {
    let path = HSTRING::from(path);
    unsafe {
        let size = GetFileVersionInfoSizeW(&path, None);
        if size == 0 {
            return None;
        }
        // u32 elements, because the block starts with aligned integers.
        let mut data = vec![0u32; (size as usize).div_ceil(4)];
        GetFileVersionInfoW(&path, None, size, data.as_mut_ptr() as *mut c_void).ok()?;

        // The strings are stored per language; take the first one.
        let langs = version_value(&data, "\\VarFileInfo\\Translation")?;
        let (lang, codepage) = (*langs.first()?, *langs.get(1)?);
        let name = version_value(
            &data,
            &format!("\\StringFileInfo\\{lang:04x}{codepage:04x}\\ProductName"),
        )?;
        non_empty(from_wide(name))
    }
}

/// Look up one value in a version block as 16-bit units.
///
/// # Safety
/// `data` must have been filled by `GetFileVersionInfoW`.
unsafe fn version_value<'a>(data: &'a [u32], name: &str) -> Option<&'a [u16]> {
    let mut ptr = std::ptr::null_mut();
    let mut len = 0u32;
    let name_w = HSTRING::from(name);
    let found = unsafe {
        VerQueryValueW(
            data.as_ptr() as *const c_void,
            PCWSTR(name_w.as_ptr()),
            &mut ptr,
            &mut len,
        )
    };
    if !found.as_bool() || ptr.is_null() || len == 0 {
        return None;
    }
    // Counted in characters for strings, in bytes for the language list.
    let units = if name.starts_with("\\VarFileInfo") {
        len as usize / 2
    } else {
        len as usize
    };
    Some(unsafe { std::slice::from_raw_parts(ptr as *const u16, units) })
}

/// Fill in `%SystemRoot%` and the like, which registry paths may hold.
fn expand(path: &str) -> String {
    let mut buf = vec![0u16; 1024];
    let len = unsafe { ExpandEnvironmentStringsW(&HSTRING::from(path), Some(&mut buf)) } as usize;
    if len == 0 || len > buf.len() {
        return path.to_string();
    }
    from_wide(&buf)
}

fn from_wide(buf: &[u16]) -> String {
    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..len])
}

fn non_empty(s: String) -> Option<String> {
    let s = s.trim();
    (!s.is_empty()).then(|| s.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unknown_type_and_class_have_no_handler() {
        assert_eq!(
            active_handler(".arcthumb-no-such-type", HandlerType::Thumbnail),
            None
        );
        assert_eq!(handler_name("{00000000-0000-0000-0000-000000000000}"), None);
    }

    #[test]
    fn product_names_of_windows_itself_are_skipped() {
        assert!(is_part_of_windows("Microsoft® Windows® Operating System"));
        assert!(is_part_of_windows("Microsoft® .NET Framework"));
        assert!(!is_part_of_windows("Microsoft Office"));
        assert!(!is_part_of_windows("SageThumbs 2K"));
    }

    #[test]
    fn expand_fills_in_variables() {
        assert!(!expand("%SystemRoot%\\x.dll").contains('%'));
        assert_eq!(expand("C:\\x.dll"), "C:\\x.dll");
    }

    #[test]
    fn missing_file_has_no_product_name() {
        assert_eq!(product_name("C:\\no\\such\\file.dll"), None);
    }
}
