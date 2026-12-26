//! Window class registration, window procedure, and paint logic for
//! the preview handler's child window.

use std::mem::size_of;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::OnceLock;

use windows::Win32::Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, BitBlt, COLOR_WINDOW, COLOR_WINDOWTEXT, CreateCompatibleBitmap, CreateCompatibleDC,
    CreateSolidBrush, DeleteDC, DeleteObject, EndPaint, FillRect, GetSysColor, HBITMAP, HBRUSH,
    HDC, HGDIOBJ, InvalidateRect, PAINTSTRUCT, SRCCOPY, STRETCH_HALFTONE, SelectObject,
    SetBrushOrgEx, SetStretchBltMode, StretchBlt,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CREATESTRUCTW, CS_HREDRAW, CS_VREDRAW, DefWindowProcW, GWLP_USERDATA, GetClientRect,
    GetWindowLongPtrW, IDC_ARROW, KillTimer, LoadCursorW, RegisterClassExW, SetTimer,
    SetWindowLongPtrW, WM_DESTROY, WM_ERASEBKGND, WM_NCCREATE, WM_PAINT, WM_TIMER, WNDCLASSEXW,
};
use windows::core::{PCWSTR, w};
use winreg::RegKey;
use winreg::enums::HKEY_CURRENT_USER;

use crate::{bitmap, resize};

use super::layout::Rect;
use super::{ArcThumbPreviewHandler, gallery};

/// Owned HBITMAP wrapper that frees the GDI handle on Drop.
///
/// `pub(crate)` so it can appear in the type of
/// `ArcThumbPreviewHandler::cache` (which is itself `pub(crate)`).
/// The `private_interfaces` lint is unhappy when a more-private
/// type leaks through a more-public field, even if no caller
/// outside the module ever names it.
pub(crate) struct CachedBitmap {
    pub width: i32,
    pub height: i32,
    pub hbitmap: HBITMAP,
}

impl CachedBitmap {
    /// Transparent parts get the colour `background`: the bitmap is drawn
    /// with BitBlt, which ignores alpha.
    pub fn new(mut image: image::RgbaImage, background: [u8; 3]) -> Option<Self> {
        bitmap::flatten_onto(&mut image, background);
        Some(Self {
            width: image.width() as i32,
            height: image.height() as i32,
            hbitmap: bitmap::from_rgba(&image).ok()?,
        })
    }

    pub(super) fn whole(&self) -> Rect {
        Rect {
            x: 0,
            y: 0,
            w: self.width,
            h: self.height,
        }
    }

    /// Draw the part `from` of the bitmap into `to`, scaled if the sizes
    /// differ.
    pub(super) fn draw(&self, hdc: HDC, to: Rect, from: Rect) {
        unsafe {
            let mem_dc = CreateCompatibleDC(Some(hdc));
            let old = SelectObject(mem_dc, HGDIOBJ(self.hbitmap.0));
            if (to.w, to.h) == (from.w, from.h) {
                let _ = BitBlt(
                    hdc,
                    to.x,
                    to.y,
                    to.w,
                    to.h,
                    Some(mem_dc),
                    from.x,
                    from.y,
                    SRCCOPY,
                );
            } else {
                let _ = SetStretchBltMode(hdc, STRETCH_HALFTONE);
                let _ = SetBrushOrgEx(hdc, 0, 0, None);
                let _ = StretchBlt(
                    hdc,
                    to.x,
                    to.y,
                    to.w,
                    to.h,
                    Some(mem_dc),
                    from.x,
                    from.y,
                    from.w,
                    from.h,
                    SRCCOPY,
                );
            }
            SelectObject(mem_dc, old);
            let _ = DeleteDC(mem_dc);
        }
    }
}

impl Drop for CachedBitmap {
    fn drop(&mut self) {
        unsafe {
            let _ = DeleteObject(HGDIOBJ(self.hbitmap.0));
        }
    }
}

// =============================================================================
// Window class registration (one per process)
// =============================================================================

pub(super) fn register_window_class() -> u16 {
    static ATOM: OnceLock<u16> = OnceLock::new();
    *ATOM.get_or_init(|| {
        let hmodule = unsafe { GetModuleHandleW(None).unwrap_or_default() };
        let hinstance = HINSTANCE(hmodule.0);
        let cursor = unsafe { LoadCursorW(None, IDC_ARROW).unwrap_or_default() };
        let wcex = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(preview_wnd_proc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: hinstance,
            hIcon: Default::default(),
            hCursor: cursor,
            hbrBackground: HBRUSH::default(),
            lpszMenuName: PCWSTR::null(),
            lpszClassName: w!("ArcThumbPreviewWindow"),
            hIconSm: Default::default(),
        };
        unsafe { RegisterClassExW(&wcex) }
    })
}

// =============================================================================
// Window procedure + paint
// =============================================================================

/// Timer ID for the resize debounce timer.
const DEBOUNCE_TIMER_ID: usize = 1;
/// Delay in milliseconds before committing a resize after the last
/// WM_PAINT with a changed size. Short enough to feel responsive,
/// long enough to skip intermediate frames during a drag.
const DEBOUNCE_DELAY_MS: u32 = 80;

unsafe extern "system" fn preview_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    unsafe {
        match msg {
            WM_NCCREATE => {
                // Stash the user pointer we passed via lpCreateParams.
                let cs = lparam.0 as *const CREATESTRUCTW;
                if !cs.is_null() {
                    SetWindowLongPtrW(hwnd, GWLP_USERDATA, (*cs).lpCreateParams as isize);
                }
                return DefWindowProcW(hwnd, msg, wparam, lparam);
            }
            WM_ERASEBKGND => return LRESULT(1), // we erase in WM_PAINT
            WM_DESTROY => {
                let _ = KillTimer(Some(hwnd), DEBOUNCE_TIMER_ID);
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                return LRESULT(0);
            }
            _ => {}
        }

        let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const ArcThumbPreviewHandler;
        let handled = catch_unwind(AssertUnwindSafe(|| {
            let this = ptr.as_ref();
            match msg {
                WM_PAINT => {
                    paint(hwnd, this);
                    Some(LRESULT(0))
                }
                WM_TIMER if wparam.0 == DEBOUNCE_TIMER_ID => {
                    let _ = KillTimer(Some(hwnd), DEBOUNCE_TIMER_ID);
                    if this.is_some_and(|this| rebuild_cache(hwnd, this)) {
                        // Draw through WM_PAINT. `BeginPaint` clips to the
                        // window's update region, which is empty while a
                        // timer message is handled, so painting from here
                        // would not reach the screen.
                        let _ = InvalidateRect(Some(hwnd), None, false);
                    }
                    Some(LRESULT(0))
                }
                _ => gallery::handle_message(hwnd, this?, msg, wparam, lparam),
            }
        }));
        match handled {
            Ok(Some(result)) => result,
            Ok(None) => DefWindowProcW(hwnd, msg, wparam, lparam),
            // Not passed on: for WM_PAINT that would only ask again.
            Err(_) => LRESULT(0),
        }
    }
}

/// The colours of the pane, as `[r, g, b]`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Colors {
    pub background: [u8; 3],
    pub text: [u8; 3],
}

impl Default for Colors {
    /// The system colours.
    fn default() -> Self {
        let system = |index| rgb(COLORREF(unsafe { GetSysColor(index) }));
        Self {
            background: system(COLOR_WINDOW),
            text: system(COLOR_WINDOWTEXT),
        }
    }
}

impl Colors {
    /// The background of Explorer's preview pane in dark mode, and a text
    /// colour to go with it.
    const DARK: Self = Self {
        background: [32, 32, 32],
        text: [255, 255, 255],
    };

    /// The colours that match Explorer. Dark mode does not change the
    /// system colours, and `IPreviewHandlerVisuals` is no help either:
    /// Explorer passes white there in dark mode too.
    pub fn current() -> Self {
        let system = Self::default();
        let light_apps = RegKey::predef(HKEY_CURRENT_USER)
            .open_subkey(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize")
            .and_then(|key| key.get_value::<u32, _>("AppsUseLightTheme"));
        Self::choose(system, light_apps.unwrap_or(1) == 0)
    }

    /// A contrast theme sets its own system colours, which win.
    fn choose(system: Self, dark_mode: bool) -> Self {
        if dark_mode && system.background == [255; 3] {
            Self::DARK
        } else {
            system
        }
    }

    /// `percent` of the way from the background to the text colour, so
    /// that it works with a light, dark or high-contrast theme.
    pub fn shade(self, percent: u32) -> [u8; 3] {
        std::array::from_fn(|i| {
            let mix =
                u32::from(self.background[i]) * (100 - percent) + u32::from(self.text[i]) * percent;
            (mix / 100) as u8
        })
    }

    pub fn is_dark(self) -> bool {
        let sum = |color: [u8; 3]| color.iter().map(|&c| u32::from(c)).sum::<u32>();
        sum(self.background) < sum(self.text)
    }
}

pub(super) fn rgb(color: COLORREF) -> [u8; 3] {
    // COLORREF is 0x00BBGGRR.
    let [r, g, b, _] = color.0.to_le_bytes();
    [r, g, b]
}

pub(super) fn colorref([r, g, b]: [u8; 3]) -> COLORREF {
    COLORREF(u32::from_le_bytes([r, g, b, 0]))
}

/// The client area of `hwnd`.
pub(super) fn client_rect(hwnd: HWND) -> Rect {
    let mut client = RECT::default();
    let _ = unsafe { GetClientRect(hwnd, &mut client) };
    Rect {
        x: 0,
        y: 0,
        w: client.right - client.left,
        h: client.bottom - client.top,
    }
}

/// Where the single image goes: the whole pane, or the part of it that
/// the buttons of an opened list image leave.
fn image_area(hwnd: HWND, this: &ArcThumbPreviewHandler) -> Rect {
    let client = client_rect(hwnd);
    match this.gallery.borrow().as_ref() {
        Some(_) => gallery::single(hwnd, client).image,
        None => client,
    }
}

/// Build a pixel-perfect bitmap of the source at the window's current
/// size and store it in the cache. Returns `true` if the cache changed
/// and the window has to be repainted.
fn rebuild_cache(hwnd: HWND, this: &ArcThumbPreviewHandler) -> bool {
    let area = image_area(hwnd, this);
    let source = this.source.borrow();
    let Some(img) = source.as_ref() else {
        return false;
    };
    let (dest_w, dest_h, _, _) = fit_inside(img.width(), img.height(), area.w, area.h);
    if dest_w <= 0 || dest_h <= 0 {
        return false;
    }

    let Ok(resized) = resize::exact(img, dest_w as u32, dest_h as u32) else {
        return false;
    };
    let Some(cached) = CachedBitmap::new(resized, this.colors.get().background) else {
        return false;
    };
    *this.cache.borrow_mut() = Some(cached);
    true
}

/// Paint the window into a buffer first, so that nothing flickers while
/// scrolling or resizing.
fn paint(hwnd: HWND, this: Option<&ArcThumbPreviewHandler>) {
    let mut ps = PAINTSTRUCT::default();
    let hdc = unsafe { BeginPaint(hwnd, &mut ps) };
    let client = client_rect(hwnd);
    unsafe {
        let buffer_dc = CreateCompatibleDC(Some(hdc));
        let buffer = CreateCompatibleBitmap(hdc, client.w.max(1), client.h.max(1));
        let old = SelectObject(buffer_dc, HGDIOBJ(buffer.0));

        let colors = this.map_or_else(Colors::default, |this| this.colors.get());
        fill(buffer_dc, client, colors.background);
        // Caught here so that the buffer is freed and `EndPaint` runs:
        // without it Windows would send WM_PAINT forever.
        let _ = catch_unwind(AssertUnwindSafe(|| {
            if let Some(this) = this {
                paint_content(hwnd, buffer_dc, client, this);
            }
        }));

        let _ = BitBlt(
            hdc,
            0,
            0,
            client.w,
            client.h,
            Some(buffer_dc),
            0,
            0,
            SRCCOPY,
        );
        SelectObject(buffer_dc, old);
        let _ = DeleteObject(HGDIOBJ(buffer.0));
        let _ = DeleteDC(buffer_dc);
        let _ = EndPaint(hwnd, &ps);
    }
}

fn paint_content(hwnd: HWND, hdc: HDC, client: Rect, this: &ArcThumbPreviewHandler) {
    if let Some(gallery) = this.gallery.borrow().as_ref() {
        gallery.paint(hwnd, hdc, client, this.colors.get());
        if !gallery.is_image_open() {
            return;
        }
    } else if let Some(failure) = this.failure.get() {
        gallery::paint_failure(hwnd, hdc, client, this.colors.get(), failure);
        return;
    }
    paint_image(hwnd, hdc, this);
}

/// Paint the single image: blit the cached bitmap if it matches the
/// current size, otherwise stretch the stale one as a placeholder and
/// schedule a debounced [`rebuild_cache`].
fn paint_image(hwnd: HWND, hdc: HDC, this: &ArcThumbPreviewHandler) {
    let area = image_area(hwnd, this);
    let source = this.source.borrow();
    let Some(img) = source.as_ref() else {
        return;
    };
    let (dest_w, dest_h, off_x, off_y) = fit_inside(img.width(), img.height(), area.w, area.h);
    if dest_w <= 0 || dest_h <= 0 {
        return;
    }
    let dest = Rect {
        x: area.x + off_x,
        y: area.y + off_y,
        w: dest_w,
        h: dest_h,
    };
    let cache = this.cache.borrow();
    match cache.as_ref() {
        // Exact match: no timer needed.
        Some(c) if c.width == dest_w && c.height == dest_h => c.draw(hdc, dest, c.whole()),
        // First paint or mid-drag: stretch the stale cache (if any) as a
        // placeholder and schedule a debounced rebuild.
        stale => {
            if let Some(c) = stale {
                c.draw(hdc, dest, c.whole());
            }
            unsafe {
                let _ = SetTimer(Some(hwnd), DEBOUNCE_TIMER_ID, DEBOUNCE_DELAY_MS, None);
            }
        }
    }
}

/// Fill `area` with a colour.
pub(super) fn fill(hdc: HDC, area: Rect, color: [u8; 3]) {
    unsafe {
        let brush = CreateSolidBrush(colorref(color));
        FillRect(hdc, &to_win32(area), brush);
        let _ = DeleteObject(HGDIOBJ(brush.0));
    }
}

pub(super) fn to_win32(r: Rect) -> RECT {
    RECT {
        left: r.x,
        top: r.y,
        right: r.x + r.w,
        bottom: r.y + r.h,
    }
}

/// Aspect-fit `(src_w, src_h)` inside a `(box_w, box_h)` rectangle,
/// returning `(dest_w, dest_h, x_offset, y_offset)` for centering.
/// Pure function — easy to unit test.
pub(super) fn fit_inside(src_w: u32, src_h: u32, box_w: i32, box_h: i32) -> (i32, i32, i32, i32) {
    if src_w == 0 || src_h == 0 || box_w <= 0 || box_h <= 0 {
        return (0, 0, 0, 0);
    }
    let scale_x = box_w as f64 / src_w as f64;
    let scale_y = box_h as f64 / src_h as f64;
    let scale = scale_x.min(scale_y);
    let dest_w = (src_w as f64 * scale).round() as i32;
    let dest_h = (src_h as f64 * scale).round() as i32;
    let off_x = (box_w - dest_w) / 2;
    let off_y = (box_h - dest_h) / 2;
    (dest_w, dest_h, off_x, off_y)
}

// =============================================================================
// Tests
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shades_run_from_background_to_text() {
        assert_eq!(Colors::DARK.shade(0), Colors::DARK.background);
        assert_eq!(Colors::DARK.shade(50), [143; 3]);
        assert_eq!(Colors::DARK.shade(100), Colors::DARK.text);
    }

    #[test]
    fn dark_mode_replaces_only_the_plain_white_background() {
        let light = Colors {
            background: [255; 3],
            text: [0; 3],
        };
        let contrast = Colors {
            background: [45, 50, 54],
            text: [255; 3],
        };
        assert_eq!(Colors::choose(light, false), light);
        assert_eq!(Colors::choose(light, true), Colors::DARK);
        assert_eq!(Colors::choose(contrast, true), contrast);
        assert!(Colors::DARK.is_dark() && contrast.is_dark() && !light.is_dark());
        assert_eq!(rgb(colorref([1, 2, 3])), [1, 2, 3]);
    }

    #[test]
    fn fit_inside_square_in_square() {
        // 100×100 inside 200×200 → scaled to 200×200, no offset.
        assert_eq!(fit_inside(100, 100, 200, 200), (200, 200, 0, 0));
    }

    #[test]
    fn fit_inside_landscape_in_square() {
        // 100×50 → fills width, top/bottom letterboxed.
        assert_eq!(fit_inside(100, 50, 200, 200), (200, 100, 0, 50));
    }

    #[test]
    fn fit_inside_portrait_in_square() {
        // 50×100 → fills height, left/right pillarboxed.
        assert_eq!(fit_inside(50, 100, 200, 200), (100, 200, 50, 0));
    }

    #[test]
    fn fit_inside_smaller_source_still_scales_up() {
        // 40×20 inside 200×200 → scale=5x → 200×100, offset y=50.
        assert_eq!(fit_inside(40, 20, 200, 200), (200, 100, 0, 50));
    }

    #[test]
    fn fit_inside_zero_source() {
        assert_eq!(fit_inside(0, 100, 200, 200), (0, 0, 0, 0));
        assert_eq!(fit_inside(100, 0, 200, 200), (0, 0, 0, 0));
    }

    #[test]
    fn fit_inside_zero_box() {
        assert_eq!(fit_inside(100, 100, 0, 200), (0, 0, 0, 0));
        assert_eq!(fit_inside(100, 100, 200, 0), (0, 0, 0, 0));
        assert_eq!(fit_inside(100, 100, -1, 200), (0, 0, 0, 0));
    }

    #[test]
    fn fit_inside_non_square_box() {
        // 100×100 inside 400×200 → constrained by height, → 200×200,
        // centered horizontally.
        assert_eq!(fit_inside(100, 100, 400, 200), (200, 200, 100, 0));
    }

    #[test]
    fn fit_inside_centers_when_aspect_matches() {
        // 100×50 inside 200×100 → exact fit.
        assert_eq!(fit_inside(100, 50, 200, 100), (200, 100, 0, 0));
    }
}
