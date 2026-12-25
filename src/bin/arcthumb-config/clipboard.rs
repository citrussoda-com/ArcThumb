//! Put text on the clipboard.

use windows::Win32::Foundation::{GlobalFree, HANDLE};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData,
};
use windows::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock};
use windows::Win32::System::Ole::CF_UNICODETEXT;
use windows::core::{Error, Result};

pub fn set_text(text: &str) -> Result<()> {
    let wide: Vec<u16> = text
        .replace('\n', "\r\n")
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    unsafe {
        let memory = GlobalAlloc(GMEM_MOVEABLE, size_of_val(wide.as_slice()))?;
        let target = GlobalLock(memory) as *mut u16;
        if target.is_null() {
            let error = Error::from_thread();
            let _ = GlobalFree(Some(memory));
            return Err(error);
        }
        std::ptr::copy_nonoverlapping(wide.as_ptr(), target, wide.len());
        // Reports "not locked any more" as an error.
        let _ = GlobalUnlock(memory);

        let stored = OpenClipboard(None).and_then(|()| {
            let result = EmptyClipboard()
                .and_then(|()| SetClipboardData(CF_UNICODETEXT.0 as u32, Some(HANDLE(memory.0))));
            let _ = CloseClipboard();
            result
        });
        // On success the clipboard owns the memory.
        if stored.is_err() {
            let _ = GlobalFree(Some(memory));
        }
        stored.map(|_| ())
    }
}
