//! The list of an archive's images, and the image opened from it.
//!
//! State, drawing and input. `layout` says where things go, `loader`
//! provides the images.

use image::DynamicImage;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, CreateFontW, CreatePen, DEFAULT_CHARSET,
    DRAW_TEXT_FORMAT, DT_CALCRECT, DT_CENTER, DT_END_ELLIPSIS, DT_LEFT, DT_NOPREFIX, DT_RIGHT,
    DT_SINGLELINE, DT_VCENTER, DT_WORDBREAK, DeleteObject, DrawTextW, FW_NORMAL, HDC, HGDIOBJ,
    IntersectClipRect, InvalidateRect, OUT_DEFAULT_PRECIS, PS_SOLID, Polyline, RestoreDC, SaveDC,
    ScreenToClient, SelectObject, SetBkMode, SetTextColor, TRANSPARENT,
};
use windows::Win32::UI::Controls::SetScrollInfo;
use windows::Win32::UI::HiDpi::{GetDpiForWindow, GetSystemMetricsForDpi};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    SetFocus, VIRTUAL_KEY, VK_DOWN, VK_END, VK_ESCAPE, VK_HOME, VK_LEFT, VK_NEXT, VK_PRIOR,
    VK_RIGHT, VK_UP,
};
use windows::Win32::UI::WindowsAndMessaging::{
    DLGC_WANTARROWS, GetCursorPos, GetScrollInfo, GetWindowRect, HTCLIENT, IDC_HAND, LoadCursorW,
    SB_BOTTOM, SB_LINEDOWN, SB_LINEUP, SB_PAGEDOWN, SB_PAGEUP, SB_THUMBPOSITION, SB_THUMBTRACK,
    SB_TOP, SB_VERT, SCROLLBAR_COMMAND, SCROLLINFO, SIF_PAGE, SIF_POS, SIF_RANGE, SIF_TRACKPOS,
    SM_CXVSCROLL, SetCursor, WM_GETDLGCODE, WM_KEYDOWN, WM_LBUTTONDOWN, WM_LBUTTONUP,
    WM_MOUSEWHEEL, WM_SETCURSOR, WM_SIZE, WM_VSCROLL,
};

use super::ArcThumbPreviewHandler;
use super::layout::{Grid, Rect, Single, crop, px};
use super::loader::{Input, Loaded, Loader, WM_LOADED, shrink};
use super::render::{CachedBitmap, Colors, client_rect, colorref, fill, fit_inside, to_win32};
use super::text::Text;
use crate::failure::Failure;
use crate::limits;
use crate::settings::{PreviewLayout, Settings};

/// Size the first image is decoded for. It may be drawn across the pane.
pub(super) const COVER_SIZE: u32 = 512;

const FONT_SIZE: i32 = 12;
const WHEEL_NOTCH: i32 = 120;

enum Tile {
    Loading,
    Ready(CachedBitmap),
    /// The image can't be read.
    Failed,
}

/// What the pointer can act on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Target {
    Image(usize),
    Back,
    Previous,
    Next,
}

pub(super) struct Gallery {
    layout: PreviewLayout,
    text: Text,
    tiles: Vec<Tile>,
    /// Images in the archive. More than there are tiles if the list was
    /// cut short.
    total: usize,
    scroll: i32,
    /// The image shown alone, if any, and whether it turned out to be
    /// unreadable. Its pixels are in `ArcThumbPreviewHandler::source`
    /// once they are loaded.
    open: Option<(usize, bool)>,
    /// Where the mouse button went down.
    pressed: Option<Target>,
    /// Wheel movement that hasn't added up to a notch yet. Touchpads send
    /// many small steps.
    wheel: i32,
    loader: Loader,
    /// The loader is finished: requests are no longer answered.
    ended: bool,
}

impl Gallery {
    /// `first` is the image at `first_index`, already decoded.
    pub fn new(
        window: HWND,
        input: Input,
        settings: Settings,
        total: usize,
        first_index: usize,
        first: &DynamicImage,
        colors: Colors,
    ) -> Self {
        let shown = total.min(limits::MAX_PREVIEW_IMAGES);
        let mut tiles: Vec<Tile> = (0..shown).map(|_| Tile::Loading).collect();
        // The ones before it were tried and could not be decoded.
        tiles[..first_index].fill_with(|| Tile::Failed);
        // Drawn across the pane as a cover, so keep it larger.
        let first = if settings.preview_layout == PreviewLayout::CoverAndGrid {
            Some(first.thumbnail(2 * COVER_SIZE, 2 * COVER_SIZE).into_rgba8())
        } else {
            shrink(first).ok()
        };
        tiles[first_index] = first
            .and_then(|image| CachedBitmap::new(image, colors.background))
            .into();
        let todo = (first_index + 1..shown).collect();
        Self {
            layout: settings.preview_layout,
            text: Text::current(),
            tiles,
            total,
            scroll: 0,
            open: None,
            pressed: None,
            wheel: 0,
            loader: Loader::start(window, input, settings, todo),
            ended: false,
        }
    }

    /// Is a single image shown instead of the list?
    pub fn is_image_open(&self) -> bool {
        self.open.is_some()
    }

    fn grid(&self, hwnd: HWND) -> Grid {
        let dpi = dpi(hwnd);
        let cover = match &self.tiles[0] {
            _ if self.layout != PreviewLayout::CoverAndGrid => None,
            Tile::Ready(b) => Some((b.width as u32, b.height as u32)),
            _ => Some((4, 3)),
        };
        // Leave room for the scroll bar whether it is there or not.
        // Otherwise its appearance could change the layout so that it is
        // no longer needed, and the other way round.
        let mut window = RECT::default();
        let _ = unsafe { GetWindowRect(hwnd, &mut window) };
        let bar = unsafe { GetSystemMetricsForDpi(SM_CXVSCROLL, dpi) };
        let width = window.right - window.left - bar;
        Grid::new(self.tiles.len(), cover, width, client_rect(hwnd).h, dpi)
    }

    fn hit(&self, hwnd: HWND, x: i32, y: i32) -> Option<Target> {
        if self.is_image_open() {
            let single = single(hwnd, client_rect(hwnd));
            return [
                (single.back, Target::Back),
                (single.previous, Target::Previous),
                (single.next, Target::Next),
            ]
            .into_iter()
            .find_map(|(area, target)| area.contains(x, y).then_some(target));
        }
        let grid = self.grid(hwnd);
        if y < 0 || y >= grid.view {
            return None;
        }
        grid.hit(x, y + self.scroll)
            .filter(|&i| !matches!(self.tiles[i], Tile::Failed))
            .map(Target::Image)
    }

    pub fn paint(&self, hwnd: HWND, hdc: HDC, client: Rect, colors: Colors) {
        let dpi = dpi(hwnd);
        with_font(hdc, dpi, self.text, colors, || match self.open {
            Some((index, failed)) => {
                self.paint_single(hdc, single(hwnd, client), dpi, colors, index, failed)
            }
            None => self.paint_grid(hwnd, hdc, dpi, colors),
        });
    }

    fn paint_grid(&self, hwnd: HWND, hdc: HDC, dpi: u32, colors: Colors) {
        let grid = self.grid(hwnd);
        let placeholder = colors.shade(10);
        unsafe { SaveDC(hdc) };
        unsafe { IntersectClipRect(hdc, 0, 0, grid.footer.w * 2, grid.view) };
        for index in grid.visible(self.scroll) {
            let mut cell = grid.cell(index);
            cell.y -= self.scroll;
            match &self.tiles[index] {
                Tile::Ready(bitmap) if grid.is_cover(index) => {
                    let to = centred(bitmap.width, bitmap.height, cell);
                    bitmap.draw(hdc, to, bitmap.whole());
                }
                Tile::Ready(bitmap) => {
                    bitmap.draw(hdc, cell, crop(bitmap.width, bitmap.height, cell));
                }
                Tile::Loading => fill(hdc, cell, placeholder),
                Tile::Failed => {
                    fill(hdc, cell, placeholder);
                    let m = cell.w.min(cell.h) * 2 / 5;
                    let (cx, cy) = (cell.x + cell.w / 2, cell.y + cell.h / 2);
                    let r = (cell.w.min(cell.h) - 2 * m) / 2;
                    let color = colors.shade(45);
                    line(hdc, dpi, color, &[(cx - r, cy - r), (cx + r, cy + r)]);
                    line(hdc, dpi, color, &[(cx + r, cy - r), (cx - r, cy + r)]);
                }
            }
        }
        unsafe {
            let _ = RestoreDC(hdc, -1);
        }

        let mut footer = grid.footer;
        fill(
            hdc,
            Rect {
                h: 1,
                w: footer.w * 2,
                ..footer
            },
            colors.shade(20),
        );
        footer.x += px(10, dpi);
        footer.w -= px(20, dpi);
        let count = self.text.count(self.tiles.len(), self.total);
        let loading = self.tiles.iter().any(|t| matches!(t, Tile::Loading));
        if loading {
            draw_text(hdc, self.text.loading(), footer, DT_RIGHT);
            footer.w = footer.w * 2 / 3;
        }
        draw_text(hdc, &count, footer, DT_LEFT);
    }

    /// Everything around the opened image. The image itself is painted
    /// by `render` once it is loaded; until then its tile stands in.
    fn paint_single(
        &self,
        hdc: HDC,
        single: Single,
        dpi: u32,
        colors: Colors,
        index: usize,
        failed: bool,
    ) {
        if failed {
            draw_text(hdc, self.text.unreadable(), single.image, DT_CENTER);
        } else if let Tile::Ready(bitmap) = &self.tiles[index] {
            let to = centred(bitmap.width, bitmap.height, single.image);
            bitmap.draw(hdc, to, bitmap.whole());
        } else {
            draw_text(hdc, self.text.loading(), single.image, DT_CENTER);
        }

        let text_color = colors.shade(100);
        let frame = |area: Rect| {
            fill(hdc, area, colors.shade(25));
            let inner = Rect {
                x: area.x + 1,
                y: area.y + 1,
                w: area.w - 2,
                h: area.h - 2,
            };
            fill(hdc, inner, colors.background);
        };
        // A chevron pointing left (-1) or right (1), centred at (x, y).
        let chevron = |x: i32, y: i32, direction: i32| {
            let r = px(5, dpi);
            let tip = x + direction * r / 2;
            let tail = x - direction * r / 2;
            line(
                hdc,
                dpi,
                text_color,
                &[(tail, y - r), (tip, y), (tail, y + r)],
            );
        };

        let back = single.back;
        frame(back);
        chevron(back.x + px(16, dpi), back.y + back.h / 2, -1);
        let label = Rect {
            x: back.x + px(28, dpi),
            w: back.w - px(34, dpi),
            ..back
        };
        draw_text(hdc, self.text.back(), label, DT_LEFT);

        fill(hdc, Rect { h: 1, ..single.bar }, colors.shade(20));
        for (area, direction) in [(single.previous, -1), (single.next, 1)] {
            frame(area);
            chevron(area.x + area.w / 2, area.y + area.h / 2, direction);
        }
        let position = format!("{} / {}", index + 1, self.tiles.len());
        draw_text(hdc, &position, single.bar, DT_CENTER);
    }
}

impl From<Option<CachedBitmap>> for Tile {
    fn from(bitmap: Option<CachedBitmap>) -> Self {
        bitmap.map_or(Self::Failed, Self::Ready)
    }
}

fn dpi(hwnd: HWND) -> u32 {
    match unsafe { GetDpiForWindow(hwnd) } {
        0 => 96,
        dpi => dpi,
    }
}

/// The layout of a single image in the pane `client`.
pub(super) fn single(hwnd: HWND, client: Rect) -> Single {
    Single::new(client.w, client.h, dpi(hwnd))
}

/// `w` × `h` scaled to fit in the middle of `area`.
fn centred(w: i32, h: i32, area: Rect) -> Rect {
    let (dest_w, dest_h, x, y) = fit_inside(w as u32, h as u32, area.w, area.h);
    Rect {
        x: area.x + x,
        y: area.y + y,
        w: dest_w,
        h: dest_h,
    }
}

/// Run `draw` with the font and colour of the pane's texts selected.
fn with_font(hdc: HDC, dpi: u32, text: Text, colors: Colors, draw: impl FnOnce()) {
    let saved = unsafe { SaveDC(hdc) };
    let font = unsafe {
        CreateFontW(
            -px(FONT_SIZE, dpi),
            0,
            0,
            0,
            FW_NORMAL.0 as i32,
            0,
            0,
            0,
            DEFAULT_CHARSET,
            OUT_DEFAULT_PRECIS,
            CLIP_DEFAULT_PRECIS,
            CLEARTYPE_QUALITY,
            0,
            text.font(),
        )
    };
    unsafe {
        SelectObject(hdc, HGDIOBJ(font.0));
        SetBkMode(hdc, TRANSPARENT);
        SetTextColor(hdc, colorref(colors.text));
    }
    draw();
    unsafe {
        let _ = RestoreDC(hdc, saved);
        let _ = DeleteObject(HGDIOBJ(font.0));
    }
}

/// Say in the middle of the pane why there is nothing to see. Wraps if
/// the pane is narrow.
pub(super) fn paint_failure(hwnd: HWND, hdc: HDC, client: Rect, colors: Colors, failure: Failure) {
    let dpi = dpi(hwnd);
    let text = Text::current();
    let mut message: Vec<u16> = text.failure(failure).encode_utf16().collect();
    let margin = px(10, dpi);
    let mut area = Rect {
        x: margin,
        w: (client.w - 2 * margin).max(1),
        ..client
    };
    with_font(hdc, dpi, text, colors, || {
        let format = DT_CENTER | DT_WORDBREAK | DT_NOPREFIX;
        let mut measured = to_win32(area);
        let height = unsafe { DrawTextW(hdc, &mut message, &mut measured, format | DT_CALCRECT) };
        area.y += (client.h - height).max(0) / 2;
        unsafe { DrawTextW(hdc, &mut message, &mut to_win32(area), format) };
    });
}

fn draw_text(hdc: HDC, text: &str, area: Rect, align: DRAW_TEXT_FORMAT) {
    let mut text: Vec<u16> = text.encode_utf16().collect();
    let format = align | DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX | DT_END_ELLIPSIS;
    unsafe { DrawTextW(hdc, &mut text, &mut to_win32(area), format) };
}

fn line(hdc: HDC, dpi: u32, color: [u8; 3], points: &[(i32, i32)]) {
    let points: Vec<POINT> = points.iter().map(|&(x, y)| POINT { x, y }).collect();
    unsafe {
        let pen = CreatePen(PS_SOLID, px(2, dpi).max(1), colorref(color));
        let old = SelectObject(hdc, HGDIOBJ(pen.0));
        let _ = Polyline(hdc, &points);
        SelectObject(hdc, old);
        let _ = DeleteObject(HGDIOBJ(pen.0));
    }
}

// =============================================================================
// Input
// =============================================================================
//
// `SetScrollInfo`, `SetFocus` and the like send messages back to our
// window procedure before they return, so none of them may be called
// while `gallery` is borrowed.

/// Handle a window message for the list. `None` means it is not for us.
pub(super) fn handle_message(
    hwnd: HWND,
    this: &ArcThumbPreviewHandler,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> Option<LRESULT> {
    // Without a list there is nothing to operate.
    let open = this.gallery.borrow().as_ref()?.open;
    let low = |v: usize| (v & 0xFFFF) as u16;
    let high = |v: usize| (v >> 16 & 0xFFFF) as u16;
    let point = || {
        let v = lparam.0 as usize;
        (i32::from(low(v) as i16), i32::from(high(v) as i16))
    };

    match msg {
        WM_LOADED => take_loaded(hwnd, this),
        WM_SIZE => {
            update_scroll_bar(hwnd, this);
            invalidate(hwnd);
        }
        WM_VSCROLL if open.is_none() => on_scroll_bar(hwnd, this, low(wparam.0)),
        WM_MOUSEWHEEL => {
            let delta = i32::from(high(wparam.0) as i16);
            if open.is_some() {
                let notches = {
                    let mut gallery = this.gallery.borrow_mut();
                    let gallery = gallery.as_mut()?;
                    gallery.wheel += delta;
                    let notches = gallery.wheel / WHEEL_NOTCH;
                    gallery.wheel %= WHEEL_NOTCH;
                    notches
                };
                for _ in 0..notches.abs() {
                    step(hwnd, this, notches < 0);
                }
            } else {
                let row = this.gallery.borrow().as_ref()?.grid(hwnd).row();
                scroll_by(hwnd, this, -delta * row / WHEEL_NOTCH);
            }
        }
        WM_LBUTTONDOWN => {
            let (x, y) = point();
            {
                let mut gallery = this.gallery.borrow_mut();
                let gallery = gallery.as_mut()?;
                gallery.pressed = gallery.hit(hwnd, x, y);
            }
            // For the keyboard.
            let _ = unsafe { SetFocus(Some(hwnd)) };
        }
        WM_LBUTTONUP => {
            let (x, y) = point();
            let target = {
                let mut gallery = this.gallery.borrow_mut();
                let gallery = gallery.as_mut()?;
                let pressed = gallery.pressed.take();
                gallery.hit(hwnd, x, y).filter(|t| Some(*t) == pressed)
            };
            match target {
                Some(Target::Image(index)) => open_image(hwnd, this, Some(index)),
                Some(Target::Back) => open_image(hwnd, this, None),
                Some(Target::Previous) => step(hwnd, this, false),
                Some(Target::Next) => step(hwnd, this, true),
                None => {}
            }
        }
        WM_SETCURSOR if u32::from(low(lparam.0 as usize)) == HTCLIENT => {
            let mut p = POINT::default();
            unsafe {
                let _ = GetCursorPos(&mut p);
                let _ = ScreenToClient(hwnd, &mut p);
            }
            this.gallery.borrow().as_ref()?.hit(hwnd, p.x, p.y)?;
            unsafe { SetCursor(LoadCursorW(None, IDC_HAND).ok()) };
            return Some(LRESULT(1));
        }
        WM_GETDLGCODE => return Some(LRESULT(DLGC_WANTARROWS as isize)),
        WM_KEYDOWN => return on_key(hwnd, this, VIRTUAL_KEY(low(wparam.0)), open.is_some()),
        _ => return None,
    }
    Some(LRESULT(0))
}

fn on_key(
    hwnd: HWND,
    this: &ArcThumbPreviewHandler,
    key: VIRTUAL_KEY,
    image_open: bool,
) -> Option<LRESULT> {
    if image_open {
        match key {
            VK_LEFT | VK_UP | VK_PRIOR => step(hwnd, this, false),
            VK_RIGHT | VK_DOWN | VK_NEXT => step(hwnd, this, true),
            VK_ESCAPE => open_image(hwnd, this, None),
            _ => return None,
        }
    } else {
        let grid = this.gallery.borrow().as_ref()?.grid(hwnd);
        scroll_by(
            hwnd,
            this,
            match key {
                VK_UP => -grid.row(),
                VK_DOWN => grid.row(),
                VK_PRIOR => -grid.view,
                VK_NEXT => grid.view,
                VK_HOME => -grid.height,
                VK_END => grid.height,
                _ => return None,
            },
        );
    }
    Some(LRESULT(0))
}

fn on_scroll_bar(hwnd: HWND, this: &ArcThumbPreviewHandler, request: u16) {
    let Some(grid) = this.gallery.borrow().as_ref().map(|g| g.grid(hwnd)) else {
        return;
    };
    let by = match SCROLLBAR_COMMAND(i32::from(request)) {
        SB_LINEUP => -grid.row(),
        SB_LINEDOWN => grid.row(),
        SB_PAGEUP => -grid.view,
        SB_PAGEDOWN => grid.view,
        SB_TOP => -grid.height,
        SB_BOTTOM => grid.height,
        SB_THUMBTRACK | SB_THUMBPOSITION => {
            // The message itself only has room for 16 bits.
            let mut info = SCROLLINFO {
                cbSize: size_of::<SCROLLINFO>() as u32,
                fMask: SIF_TRACKPOS,
                ..Default::default()
            };
            if unsafe { GetScrollInfo(hwnd, SB_VERT, &mut info) }.is_err() {
                return;
            }
            let scroll = this.gallery.borrow().as_ref().map_or(0, |g| g.scroll);
            info.nTrackPos - scroll
        }
        _ => return,
    };
    scroll_by(hwnd, this, by);
}

fn scroll_by(hwnd: HWND, this: &ArcThumbPreviewHandler, by: i32) {
    if let Some(gallery) = this.gallery.borrow_mut().as_mut() {
        gallery.scroll = gallery.scroll.saturating_add(by);
    }
    update_scroll_bar(hwnd, this); // clamps
    invalidate(hwnd);
}

/// Bring the scroll position and the scroll bar in line with the size of
/// the pane and with what it shows. Hides the bar if nothing scrolls.
pub(super) fn update_scroll_bar(hwnd: HWND, this: &ArcThumbPreviewHandler) {
    let mut info = SCROLLINFO {
        cbSize: size_of::<SCROLLINFO>() as u32,
        fMask: SIF_RANGE | SIF_PAGE | SIF_POS,
        ..Default::default()
    };
    if let Some(gallery) = this.gallery.borrow_mut().as_mut()
        && !gallery.is_image_open()
    {
        let grid = gallery.grid(hwnd);
        gallery.scroll = gallery.scroll.clamp(0, grid.max_scroll());
        let first_visible = grid.visible(gallery.scroll).next();
        gallery
            .loader
            .set_first_visible(first_visible.unwrap_or_default());
        if grid.max_scroll() > 0 {
            info.nMax = grid.height - 1;
            info.nPage = grid.view as u32;
            info.nPos = gallery.scroll;
        }
    }
    unsafe { SetScrollInfo(hwnd, SB_VERT, &info, true) };
}

/// Show image `index` alone, or go back to the list.
fn open_image(hwnd: HWND, this: &ArcThumbPreviewHandler, index: Option<usize>) {
    *this.source.borrow_mut() = None;
    *this.cache.borrow_mut() = None;
    if let Some(gallery) = this.gallery.borrow_mut().as_mut() {
        if gallery.open.is_none() {
            gallery.wheel = 0;
        }
        gallery.open = index.map(|index| (index, gallery.ended));
        if let Some(index) = index {
            let client = client_rect(hwnd);
            let size = client.w.max(client.h).max(1) as u32;
            gallery.loader.request(index, size);
        }
    }
    update_scroll_bar(hwnd, this);
    invalidate(hwnd);
}

/// From the opened image to the next or previous one, around the ends.
fn step(hwnd: HWND, this: &ArcThumbPreviewHandler, forward: bool) {
    let target = this.gallery.borrow().as_ref().and_then(|gallery| {
        let count = gallery.tiles.len();
        let (index, _) = gallery.open?;
        Some((index + if forward { 1 } else { count - 1 }) % count)
    });
    if target.is_some() {
        open_image(hwnd, this, target);
    }
}

/// Take over what the loader finished.
fn take_loaded(hwnd: HWND, this: &ArcThumbPreviewHandler) {
    let mut gallery = this.gallery.borrow_mut();
    let Some(gallery) = gallery.as_mut() else {
        return;
    };
    let background = this.colors.get().background;
    for loaded in gallery.loader.take() {
        match loaded {
            Loaded::Tile(index, image) => {
                gallery.tiles[index] = image
                    .and_then(|image| CachedBitmap::new(image, background))
                    .into();
            }
            // Unless the user has moved on.
            Loaded::Large(index, image) if gallery.open == Some((index, false)) => match image {
                Some(image) => *this.source.borrow_mut() = Some(image),
                None => gallery.open = Some((index, true)),
            },
            Loaded::Large(..) => {}
            Loaded::Ended => {
                gallery.ended = true;
                for tile in &mut gallery.tiles {
                    if matches!(tile, Tile::Loading) {
                        *tile = Tile::Failed;
                    }
                }
                if let Some((_, failed)) = &mut gallery.open {
                    *failed = this.source.borrow().is_none();
                }
            }
        }
    }
    invalidate(hwnd);
}

fn invalidate(hwnd: HWND) {
    let _ = unsafe { InvalidateRect(Some(hwnd), None, false) };
}
