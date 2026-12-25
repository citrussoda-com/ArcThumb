//! Draws a folder icon with a picture inside.
//!
//! Windows keeps the back and the front of an open folder as two separate
//! icons and puts the picture between them. Using the same two icons
//! makes our folders match the ones Windows draws, whatever version it
//! is. The positions below were measured on Windows' own folder pictures
//! at 256 pixels.

use image::{DynamicImage, Rgba, RgbaImage, imageops};
use windows::Win32::Foundation::S_OK;
use windows::Win32::Graphics::Gdi::{DeleteObject, HGDIOBJ};
use windows::Win32::UI::Shell::SHDefExtractIconW;
use windows::Win32::UI::WindowsAndMessaging::{DestroyIcon, GetIconInfo, HICON, ICONINFO};
use windows::core::HSTRING;

use crate::{bitmap, resize};

/// Resource IDs in `imageres.dll`.
const FOLDER_BACK: i32 = 5;
const FOLDER_FRONT: i32 = 6;

/// The size the positions refer to.
const BASE: f32 = 256.0;

/// Where the picture goes, in pixels of a `BASE`-sized icon.
struct Slot {
    left: f32,
    top: f32,
    width: f32,
    height: f32,
    /// How far the right edge sits below the left one.
    slant: f32,
    /// Corner radius.
    radius: f32,
}

/// Windows 11: a folder seen from the front, with a low front flap.
const FLAT: Slot = Slot {
    left: 24.0,
    top: 66.0,
    width: 208.0,
    height: 140.0,
    slant: 0.0,
    radius: 6.0,
};

/// Windows 10: an upright folder, opened to the left.
const UPRIGHT: Slot = Slot {
    left: 77.0,
    top: 39.0,
    width: 129.0,
    height: 178.0,
    slant: 17.0,
    radius: 0.0,
};

/// Draw `picture` into a folder icon of `size` × `size`. `None` if
/// Windows does not have the icons.
pub fn draw(picture: &RgbaImage, size: u32) -> Option<RgbaImage> {
    let back = system_icon(FOLDER_BACK, size)?;
    let front = system_icon(FOLDER_FRONT, size)?;
    compose(back, picture, &front)
}

fn compose(mut icon: RgbaImage, picture: &RgbaImage, front: &RgbaImage) -> Option<RgbaImage> {
    let slot = slot_for(front)?;
    let scale = icon.width() as f32 / BASE;
    let px = |v: f32| (v * scale).round() as u32;
    let (width, height) = (px(slot.width).max(1), px(slot.height).max(1));
    let mut sheet = fill(picture, width, height)?;
    round_corners(&mut sheet, slot.radius * scale);
    if slot.slant == 0.0 {
        imageops::overlay(&mut icon, &sheet, px(slot.left).into(), px(slot.top).into());
    } else {
        for x in 0..width {
            let column = imageops::crop_imm(&sheet, x, 0, 1, height).to_image();
            let down = px(slot.top + slot.slant * x as f32 / width as f32);
            imageops::overlay(&mut icon, &column, (px(slot.left) + x).into(), down.into());
        }
    }
    imageops::overlay(&mut icon, front, 0, 0);
    Some(icon)
}

/// Tell the two folder shapes apart by the front flap: as wide as the
/// folder on Windows 11, a narrow strip on Windows 10. `None` if the icon
/// is empty.
fn slot_for(front: &RgbaImage) -> Option<Slot> {
    let mut solid = front
        .enumerate_pixels()
        .filter(|(_, _, px)| px.0[3] > 128)
        .map(|(x, _, _)| x);
    let first = solid.next()?;
    let (min, max) = solid.fold((first, first), |(lo, hi), x| (lo.min(x), hi.max(x)));
    Some(if (max - min) * 2 > front.width() {
        FLAT
    } else {
        UPRIGHT
    })
}

/// Scale to cover `width` × `height`, cutting off what sticks out evenly
/// on both sides, as Windows does.
fn fill(picture: &RgbaImage, width: u32, height: u32) -> Option<RgbaImage> {
    let (w, h) = (u64::from(picture.width()), u64::from(picture.height()));
    if w == 0 || h == 0 {
        return None;
    }
    let (tw, th) = (u64::from(width), u64::from(height));
    let (cw, ch) = if w * th > h * tw {
        ((h * tw / th).max(1), h)
    } else {
        (w, (w * th / tw).max(1))
    };
    let (x, y) = ((w - cw) / 2, (h - ch) / 2);
    let part = imageops::crop_imm(picture, x as u32, y as u32, cw as u32, ch as u32).to_image();
    resize::exact(&DynamicImage::from(part), width, height).ok()
}

/// Cut the corners round, with smooth edges.
fn round_corners(img: &mut RgbaImage, radius: f32) {
    let (w, h) = (img.width() as f32, img.height() as f32);
    for (x, y, Rgba([.., a])) in img.enumerate_pixels_mut() {
        let (cx, cy) = (x as f32 + 0.5, y as f32 + 0.5);
        // Distance into the corner square, zero along the edges.
        let dx = (radius - cx.min(w - cx)).max(0.0);
        let dy = (radius - cy.min(h - cy)).max(0.0);
        if dx > 0.0 && dy > 0.0 {
            let inside = (radius + 0.5 - dx.hypot(dy)).clamp(0.0, 1.0);
            *a = (f32::from(*a) * inside).round() as u8;
        }
    }
}

/// Load an icon from `imageres.dll` at exactly `size` × `size`.
fn system_icon(id: i32, size: u32) -> Option<RgbaImage> {
    let dll = format!(
        r"{}\System32\imageres.dll",
        std::env::var("SystemRoot").ok()?
    );
    let mut hicon = HICON::default();
    // A negative index means a resource ID.
    let hr =
        unsafe { SHDefExtractIconW(&HSTRING::from(dll), -id, 0, Some(&mut hicon), None, size) };
    // S_FALSE means "no such icon".
    if hr != S_OK || hicon.is_invalid() {
        return None;
    }
    let image = icon_pixels(hicon);
    let _ = unsafe { DestroyIcon(hicon) };
    let image = image?;
    if image.dimensions() == (size, size) {
        return Some(image);
    }
    resize::exact(&DynamicImage::from(image), size, size).ok()
}

fn icon_pixels(hicon: HICON) -> Option<RgbaImage> {
    let mut info = ICONINFO::default();
    unsafe {
        GetIconInfo(hicon, &mut info).ok()?;
        let image = bitmap::to_rgba(info.hbmColor, bitmap::Alpha::Straight);
        for bmp in [info.hbmColor, info.hbmMask] {
            let _ = DeleteObject(HGDIOBJ(bmp.0));
        }
        image
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RED: Rgba<u8> = Rgba([255, 0, 0, 255]);
    const BLUE: Rgba<u8> = Rgba([0, 0, 255, 255]);
    const YELLOW: Rgba<u8> = Rgba([255, 200, 0, 255]);

    /// An icon that is solid inside the given area of a 256-pixel icon
    /// and transparent elsewhere.
    fn icon(size: u32, x: std::ops::Range<u32>, y: std::ops::Range<u32>) -> RgbaImage {
        RgbaImage::from_fn(size, size, |px, py| {
            let at = |v: u32| v * 256 / size;
            if x.contains(&at(px)) && y.contains(&at(py)) {
                YELLOW
            } else {
                Rgba([0; 4])
            }
        })
    }

    #[test]
    fn picture_sits_between_back_and_front() {
        for size in [32, 48, 96, 256, 768] {
            let back = icon(size, 16..240, 34..208);
            let front = icon(size, 16..240, 128..208);
            let out = compose(back, &RgbaImage::from_pixel(90, 120, RED), &front).unwrap();
            let at = |x: u32, y: u32| *out.get_pixel(x * size / 256, y * size / 256);
            assert_eq!(out.dimensions(), (size, size));
            assert_eq!(at(128, 100), RED, "picture at {size}");
            assert_eq!(at(128, 180), YELLOW, "front at {size}");
            assert_eq!(at(128, 45), YELLOW, "back at {size}");
            assert_eq!(at(4, 4).0[3], 0, "outside at {size}");
        }
    }

    #[test]
    fn upright_folders_get_a_slanted_page() {
        let back = icon(256, 44..190, 40..230);
        let front = icon(256, 44..94, 40..255);
        let out = compose(back, &RgbaImage::from_pixel(90, 120, RED), &front).unwrap();
        assert_eq!(out.get_pixel(60, 128), &YELLOW, "front");
        assert_eq!(out.get_pixel(150, 128), &RED, "page");
        // The right edge starts lower than the left part.
        assert_eq!(out.get_pixel(110, 45), &RED);
        assert_ne!(out.get_pixel(204, 45), &RED);
        assert_eq!(out.get_pixel(204, 225), &RED);
    }

    #[test]
    fn an_empty_front_icon_is_refused() {
        let empty = RgbaImage::new(64, 64);
        let picture = RgbaImage::from_pixel(10, 10, RED);
        assert!(compose(empty.clone(), &picture, &empty).is_none());
    }

    #[test]
    fn fill_keeps_the_middle() {
        // Blue ends that must be cut off, in both directions.
        let wide = RgbaImage::from_fn(
            300,
            100,
            |x, _| {
                if (90..210).contains(&x) { RED } else { BLUE }
            },
        );
        let tall = imageops::rotate90(&wide);
        for picture in [wide, tall] {
            let out = fill(&picture, 50, 50).unwrap();
            assert_eq!(out.dimensions(), (50, 50));
            assert!(out.pixels().all(|px| *px == RED));
        }
        assert!(fill(&RgbaImage::new(0, 0), 5, 5).is_none());
    }

    #[test]
    fn only_the_corners_are_rounded() {
        let mut img = RgbaImage::from_pixel(40, 30, RED);
        round_corners(&mut img, 6.0);
        for (x, y) in [(0, 0), (39, 0), (0, 29), (39, 29)] {
            assert_eq!(img.get_pixel(x, y).0[3], 0, "corner {x},{y}");
        }
        for (x, y) in [(20, 0), (0, 15), (39, 15), (20, 29), (6, 6)] {
            assert_eq!(img.get_pixel(x, y), &RED, "{x},{y}");
        }
    }
}
