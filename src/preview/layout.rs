//! Where things go in the preview pane. Pure arithmetic, no windows.
//!
//! Lengths written as constants are for 96 DPI and scaled by
//! [`px`].

const PAD: i32 = 8;
const GAP: i32 = 6;
/// Smallest side of a tile. Columns are added as soon as they fit.
const MIN_TILE: i32 = 100;
/// The same below a cover, where the tiles are secondary.
const MIN_SMALL_TILE: i32 = 72;
const FOOTER: i32 = 32;
const BAR: i32 = 52;
const BUTTON: i32 = 36;
const BACK_WIDTH: i32 = 128;

/// Scale a 96-DPI length to `dpi`.
pub(super) fn px(length: i32, dpi: u32) -> i32 {
    (i64::from(length) * i64::from(dpi) / 96) as i32
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(super) struct Rect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

impl Rect {
    pub fn contains(&self, x: i32, y: i32) -> bool {
        x >= self.x && x < self.x + self.w && y >= self.y && y < self.y + self.h
    }
}

/// The scrolling list of images. Coordinates are relative to the top of
/// the content, so subtract the scroll position to draw.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Grid {
    count: usize,
    /// The first image, when it is drawn large above the others.
    cover: Option<Rect>,
    cols: usize,
    tile: i32,
    gap: i32,
    pad: i32,
    /// Top of the first row of tiles.
    top: i32,
    /// Height of everything, padding included.
    pub height: i32,
    /// Height of the part of the pane the list scrolls in.
    pub view: i32,
    pub footer: Rect,
}

impl Grid {
    /// Lay out `count` images in a pane of `width` × `height`.
    /// `cover` is the size of the first image if it is to be drawn
    /// large.
    pub fn new(count: usize, cover: Option<(u32, u32)>, width: i32, height: i32, dpi: u32) -> Self {
        let (pad, gap, footer) = (px(PAD, dpi), px(GAP, dpi), px(FOOTER, dpi));
        let view = (height - footer).max(0);
        let inner = (width - 2 * pad).max(1);
        let min_tile = px(
            if cover.is_some() {
                MIN_SMALL_TILE
            } else {
                MIN_TILE
            },
            dpi,
        );
        // Two columns at least: a single one is no overview.
        let cols = ((inner + gap) / (min_tile + gap)).max(2);
        let tile = ((inner - (cols - 1) * gap) / cols).max(1);

        let mut top = pad;
        let cover = cover.map(|(w, h)| {
            // As wide as the pane, but leave room for some tiles.
            let wanted = f64::from(inner) * f64::from(h) / f64::from(w.max(1));
            let h = (wanted.round() as i32).min(view * 6 / 10).max(1);
            top += h + gap;
            Rect {
                x: pad,
                y: pad,
                w: inner,
                h,
            }
        });
        let tiles = count - usize::from(cover.is_some() && count > 0);
        let cols = cols as usize;
        let rows = tiles.div_ceil(cols) as i32;
        let bottom = top + rows * (tile + gap) - gap;
        Self {
            count,
            cover,
            cols,
            tile,
            gap,
            pad,
            top,
            height: bottom + pad,
            view,
            footer: Rect {
                x: 0,
                y: view,
                w: width,
                h: footer,
            },
        }
    }

    /// The area of image `index`.
    pub fn cell(&self, index: usize) -> Rect {
        let index = match self.cover {
            Some(cover) if index == 0 => return cover,
            Some(_) => index - 1,
            None => index,
        };
        let step = self.tile + self.gap;
        Rect {
            x: self.pad + (index % self.cols) as i32 * step,
            y: self.top + (index / self.cols) as i32 * step,
            w: self.tile,
            h: self.tile,
        }
    }

    /// Is image `index` drawn whole instead of cropped to a square?
    pub fn is_cover(&self, index: usize) -> bool {
        self.cover.is_some() && index == 0
    }

    /// The image at a point of the content.
    pub fn hit(&self, x: i32, y: i32) -> Option<usize> {
        (0..self.count).find(|&i| self.cell(i).contains(x, y))
    }

    /// The images at least partly in view when scrolled to `scroll`.
    pub fn visible(&self, scroll: i32) -> impl Iterator<Item = usize> + '_ {
        (0..self.count).filter(move |&i| {
            let cell = self.cell(i);
            cell.y + cell.h > scroll && cell.y < scroll + self.view
        })
    }

    /// Distance between the tops of two rows.
    pub fn row(&self) -> i32 {
        self.tile + self.gap
    }

    pub fn max_scroll(&self) -> i32 {
        (self.height - self.view).max(0)
    }
}

/// One image filling the pane, with a way back and to its neighbours.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Single {
    pub back: Rect,
    pub image: Rect,
    pub bar: Rect,
    pub previous: Rect,
    pub next: Rect,
}

impl Single {
    pub fn new(width: i32, height: i32, dpi: u32) -> Self {
        let (pad, bar, button) = (px(PAD, dpi), px(BAR, dpi), px(BUTTON, dpi));
        let inset = (bar - button) / 2;
        let bottom = height - bar;
        Self {
            back: Rect {
                x: pad,
                y: inset,
                w: px(BACK_WIDTH, dpi).min(width - 2 * pad),
                h: button,
            },
            image: Rect {
                x: 0,
                y: bar,
                w: width,
                h: (bottom - bar).max(0),
            },
            bar: Rect {
                x: 0,
                y: bottom,
                w: width,
                h: bar,
            },
            previous: Rect {
                x: pad,
                y: bottom + inset,
                w: button,
                h: button,
            },
            next: Rect {
                x: width - pad - button,
                y: bottom + inset,
                w: button,
                h: button,
            },
        }
    }
}

/// The largest centred part of a `w` × `h` image with the shape of
/// `cell`: what a tile shows of it.
pub(super) fn crop(w: i32, h: i32, cell: Rect) -> Rect {
    let (w64, h64) = (i64::from(w), i64::from(h));
    let (cw, ch) = (i64::from(cell.w.max(1)), i64::from(cell.h.max(1)));
    let (crop_w, crop_h) = if w64 * ch > h64 * cw {
        (((h64 * cw / ch) as i32).max(1), h)
    } else {
        (w, ((w64 * ch / cw) as i32).max(1))
    };
    Rect {
        x: (w - crop_w) / 2,
        y: (h - crop_h) / 2,
        w: crop_w,
        h: crop_h,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn columns_follow_the_width() {
        let cols = |width, dpi| Grid::new(50, None, width, 600, dpi).cols;
        assert_eq!(cols(60, 96), 2);
        assert_eq!(cols(220, 96), 2);
        assert_eq!(cols(363, 96), 3);
        assert_eq!(cols(640, 96), 5);
        // Twice the pixels at twice the DPI is the same picture.
        assert_eq!(cols(726, 192), 3);
    }

    #[test]
    fn cells_stay_inside_and_do_not_overlap() {
        for cover in [None, Some((400, 300))] {
            for width in [40, 200, 377, 900] {
                let grid = Grid::new(11, cover, width, 500, 96);
                let cells: Vec<Rect> = (0..11).map(|i| grid.cell(i)).collect();
                for (i, a) in cells.iter().enumerate() {
                    assert!(a.x >= PAD && a.x + a.w <= width - PAD, "{width}: {a:?}");
                    assert!(a.y + a.h <= grid.height - PAD, "{width}: {a:?}");
                    assert_eq!(grid.hit(a.x + a.w / 2, a.y + a.h / 2), Some(i));
                    for b in &cells[i + 1..] {
                        assert!(
                            a.x + a.w <= b.x
                                || b.x + b.w <= a.x
                                || a.y + a.h <= b.y
                                || b.y + b.h <= a.y,
                            "{a:?} overlaps {b:?}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn a_tall_cover_leaves_room_for_tiles() {
        let grid = Grid::new(5, Some((100, 1000)), 380, 600, 96);
        assert!(grid.cell(1).y < grid.view);
        assert!(grid.is_cover(0) && !grid.is_cover(1));
    }

    #[test]
    fn scrolling_ends_with_the_last_row_in_view() {
        let grid = Grid::new(40, None, 380, 400, 96);
        assert!(grid.visible(0).eq(0..grid.visible(0).count()));
        let end: Vec<usize> = grid.visible(grid.max_scroll()).collect();
        assert_eq!(end.last(), Some(&39));
        assert!(!end.contains(&0));
        // Everything fits: nothing to scroll.
        assert_eq!(Grid::new(2, None, 380, 400, 96).max_scroll(), 0);
    }

    #[test]
    fn degenerate_panes_do_not_panic() {
        for (w, h) in [(0, 0), (1, 1), (5, 2000)] {
            for cover in [None, Some((0, 0)), Some((1, 30_000))] {
                let grid = Grid::new(3, cover, w, h, 96);
                let _ = (grid.max_scroll(), grid.visible(0).count(), grid.hit(0, 0));
            }
            let _ = Single::new(w, h, 96);
        }
    }

    #[test]
    fn crop_takes_the_middle() {
        let square = Rect {
            x: 0,
            y: 0,
            w: 50,
            h: 50,
        };
        let rect = |x, y, w, h| Rect { x, y, w, h };
        assert_eq!(crop(400, 300, square), rect(50, 0, 300, 300));
        assert_eq!(crop(300, 400, square), rect(0, 50, 300, 300));
        assert_eq!(crop(1, 5000, square), rect(0, 2499, 1, 1));
    }
}
