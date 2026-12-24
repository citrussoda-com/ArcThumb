//! The Windows display languages. Shared by the settings GUI and the
//! text in the preview pane.

/// The user's Windows display languages as BCP-47 tags, most preferred
/// first (e.g. `["ja-JP", "en-US"]`). This is the language Windows
/// itself is shown in, not the regional format: a user can run English
/// Windows with Japanese date formats, and the format locale (which is
/// what Slint's own auto-detection reads) would then pick the wrong UI.
pub fn os_preferred_ui_languages() -> Vec<String> {
    use windows::Win32::Globalization::{GetUserPreferredUILanguages, MUI_LANGUAGE_NAME};
    use windows_core::PWSTR;

    let mut count = 0u32;
    let mut len = 0u32;
    // First call sizes the buffer, second fills it. The result is a
    // double-NUL-terminated list of NUL-terminated UTF-16 strings.
    if unsafe { GetUserPreferredUILanguages(MUI_LANGUAGE_NAME, &mut count, None, &mut len) }
        .is_err()
    {
        return Vec::new();
    }
    let mut buf = vec![0u16; len as usize];
    if unsafe {
        GetUserPreferredUILanguages(
            MUI_LANGUAGE_NAME,
            &mut count,
            Some(PWSTR(buf.as_mut_ptr())),
            &mut len,
        )
    }
    .is_err()
    {
        return Vec::new();
    }
    buf.split(|&c| c == 0)
        .filter(|s| !s.is_empty())
        .map(String::from_utf16_lossy)
        .collect()
}
