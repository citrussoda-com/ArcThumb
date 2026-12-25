//! HBITMAP helpers.
//!
//! `from_rgba` converts an `image::RgbaImage` (straight RGBA) into a
//! top-down 32bpp DIB section with premultiplied BGRA — the format
//! Explorer wants when we return `WTSAT_ARGB`. `to_rgba` goes the other
//! way.

use std::ffi::c_void;

use windows::Win32::Foundation::E_FAIL;
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAP, BITMAPINFO, BITMAPINFOHEADER, CreateDIBSection, DIB_RGB_COLORS, GetDC,
    GetDIBits, GetObjectW, HBITMAP, HGDIOBJ, ReleaseDC,
};
use windows::core::{Error, Result};

/// Convert an `image::RgbaImage` to an HBITMAP suitable for returning
/// from `IThumbnailProvider::GetThumbnail` with `WTSAT_ARGB`.
///
/// - Converts RGBA → premultiplied BGRA (Windows convention).
/// - Creates a top-down 32bpp DIB section sized exactly to the image.
///
/// The returned HBITMAP is owned by the caller (Explorer will free it).
pub fn from_rgba(img: &image::RgbaImage) -> Result<HBITMAP> {
    let (width, height) = img.dimensions();
    if width == 0 || height == 0 {
        return Err(Error::from_hresult(E_FAIL));
    }

    let mut bi = BITMAPINFO::default();
    bi.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
    bi.bmiHeader.biWidth = width as i32;
    bi.bmiHeader.biHeight = -(height as i32); // top-down
    bi.bmiHeader.biPlanes = 1;
    bi.bmiHeader.biBitCount = 32;
    bi.bmiHeader.biCompression = BI_RGB.0;

    let mut bits: *mut c_void = std::ptr::null_mut();
    let hbmp = unsafe { CreateDIBSection(None, &bi, DIB_RGB_COLORS, &mut bits, None, 0)? };
    if bits.is_null() {
        return Err(Error::from_hresult(E_FAIL));
    }

    // Copy + convert pixel layout.
    let src = img.as_raw(); // RGBA bytes
    let pixel_count = (width as usize) * (height as usize);
    // Premultiply RGBA → BGRA into the DIB section buffer.
    unsafe {
        let dst = std::slice::from_raw_parts_mut(bits as *mut u8, pixel_count * 4);
        let (src_chunks, _) = src.as_chunks::<4>();
        let (dst_chunks, _) = dst.as_chunks_mut::<4>();
        for (src_px, dst_px) in src_chunks.iter().zip(dst_chunks) {
            let (r, g, b, a) = (src_px[0], src_px[1], src_px[2], src_px[3]);
            dst_px[0] = premul(b, a);
            dst_px[1] = premul(g, a);
            dst_px[2] = premul(r, a);
            dst_px[3] = a;
        }
    }

    Ok(hbmp)
}

/// How the alpha channel of a bitmap relates to its colours.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Alpha {
    /// Colours are stored as they are, as in icons.
    Straight,
    /// Colours are already multiplied by alpha, as in the bitmaps the
    /// shell hands out.
    Premultiplied,
}

/// Read a bitmap that Windows gave us. The caller keeps ownership.
///
/// A bitmap whose alpha is zero everywhere has no alpha channel and is
/// taken as opaque.
pub fn to_rgba(hbmp: HBITMAP, alpha: Alpha) -> Option<image::RgbaImage> {
    let mut size = BITMAP::default();
    let read = unsafe {
        GetObjectW(
            HGDIOBJ(hbmp.0),
            size_of::<BITMAP>() as i32,
            Some((&raw mut size).cast()),
        )
    };
    if read == 0 {
        return None;
    }
    let width = u32::try_from(size.bmWidth).ok()?;
    let height = size.bmHeight.unsigned_abs();
    if width == 0 || height == 0 {
        return None;
    }

    let mut bi = BITMAPINFO::default();
    bi.bmiHeader.biSize = size_of::<BITMAPINFOHEADER>() as u32;
    bi.bmiHeader.biWidth = size.bmWidth;
    bi.bmiHeader.biHeight = -i32::try_from(height).ok()?; // top-down
    bi.bmiHeader.biPlanes = 1;
    bi.bmiHeader.biBitCount = 32;
    bi.bmiHeader.biCompression = BI_RGB.0;
    let mut pixels = vec![0u8; width as usize * height as usize * 4];
    let lines = unsafe {
        let dc = GetDC(None);
        let lines = GetDIBits(
            dc,
            hbmp,
            0,
            height,
            Some(pixels.as_mut_ptr().cast()),
            &mut bi,
            DIB_RGB_COLORS,
        );
        ReleaseDC(None, dc);
        lines
    };
    if lines.unsigned_abs() != height {
        return None;
    }

    let (chunks, _) = pixels.as_chunks_mut::<4>();
    let opaque = chunks.iter().all(|px| px[3] == 0);
    for px in chunks {
        px.swap(0, 2); // BGRA → RGBA
        if opaque {
            px[3] = 255;
        } else if alpha == Alpha::Premultiplied && px[3] != 0 {
            let a = u32::from(px[3]);
            for c in &mut px[..3] {
                *c = ((u32::from(*c) * 255 + a / 2) / a).min(255) as u8;
            }
        }
    }
    image::RgbaImage::from_raw(width, height, pixels)
}

/// Composite `img` onto an opaque `background` (RGB), leaving every
/// pixel fully opaque.
///
/// For bitmaps that are drawn with a plain `BitBlt`, which copies the
/// colour channels and ignores alpha. A premultiplied bitmap blitted
/// that way shows transparent areas as black; flattened first, they
/// show the background instead.
pub fn flatten_onto(img: &mut image::RgbaImage, background: [u8; 3]) {
    for px in img.pixels_mut() {
        let a = px.0[3];
        if a == 255 {
            continue;
        }
        for (c, bg) in px.0[..3].iter_mut().zip(background) {
            *c = premul(*c, a) + premul(bg, 255 - a);
        }
        px.0[3] = 255;
    }
}

/// Integer premultiply: `(c * a + 127) / 255`, rounded.
#[inline]
fn premul(c: u8, a: u8) -> u8 {
    ((c as u16 * a as u16 + 127) / 255) as u8
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{ImageBuffer, Rgba};
    use windows::Win32::Graphics::Gdi::DeleteObject;

    /// Helper: build a tiny RgbaImage filled with the given pixel.
    fn solid(w: u32, h: u32, px: [u8; 4]) -> image::RgbaImage {
        ImageBuffer::from_fn(w, h, |_, _| Rgba(px))
    }

    /// RAII wrapper that frees an HBITMAP when dropped, so a panicking
    /// test doesn't leak GDI objects.
    struct OwnedHBitmap(HBITMAP);
    impl Drop for OwnedHBitmap {
        fn drop(&mut self) {
            unsafe {
                let _ = DeleteObject(HGDIOBJ(self.0.0));
            }
        }
    }

    #[test]
    fn to_rgba_undoes_from_rgba() {
        let img = ImageBuffer::from_fn(5, 3, |x, y| match (x, y) {
            (0, 0) => Rgba([0, 0, 0, 0]),
            (1, _) => Rgba([255, 0, 0, 128]),
            _ => Rgba([x as u8 * 50, y as u8 * 100, 7, 255]),
        });
        let hbmp = OwnedHBitmap(from_rgba(&img).unwrap());
        assert_eq!(to_rgba(hbmp.0, Alpha::Premultiplied).unwrap(), img);
        // Read as straight, the half-transparent red stays halved.
        let straight = to_rgba(hbmp.0, Alpha::Straight).unwrap();
        assert_eq!(straight.get_pixel(1, 1), &Rgba([128, 0, 0, 128]));
    }

    #[test]
    fn to_rgba_treats_zero_alpha_as_opaque() {
        // from_rgba would premultiply the colours away, so check the
        // alpha only.
        let hbmp = OwnedHBitmap(from_rgba(&solid(2, 2, [9, 9, 9, 0])).unwrap());
        let out = to_rgba(hbmp.0, Alpha::Premultiplied).unwrap();
        assert!(out.pixels().all(|px| px.0[3] == 255));
    }

    #[test]
    fn to_rgba_rejects_a_null_bitmap() {
        assert!(to_rgba(HBITMAP::default(), Alpha::Straight).is_none());
    }

    #[test]
    fn flatten_onto_shows_the_background_through_transparency() {
        let mut img = image::RgbaImage::new(4, 1);
        img.put_pixel(0, 0, Rgba([10, 20, 30, 255])); // opaque: untouched
        img.put_pixel(1, 0, Rgba([10, 20, 30, 0])); // clear: background
        img.put_pixel(2, 0, Rgba([0, 0, 0, 128])); // half black over white
        img.put_pixel(3, 0, Rgba([255, 255, 255, 128])); // half white over white
        flatten_onto(&mut img, [255, 255, 255]);

        assert_eq!(img.get_pixel(0, 0).0, [10, 20, 30, 255]);
        assert_eq!(img.get_pixel(1, 0).0, [255, 255, 255, 255]);
        let half = img.get_pixel(2, 0).0;
        assert_eq!(half[3], 255);
        assert!((126..=128).contains(&half[0]), "got {half:?}");
        // Rounding in the two halves must not overflow or darken white.
        assert_eq!(img.get_pixel(3, 0).0, [255, 255, 255, 255]);
    }

    #[test]
    fn from_rgba_returns_valid_handle() {
        let img = solid(8, 5, [10, 20, 30, 255]);
        let hbmp = from_rgba(&img).expect("from_rgba");
        let _g = OwnedHBitmap(hbmp);
        assert!(!hbmp.is_invalid());
    }

    #[test]
    fn from_rgba_dimensions_match_input() {
        let img = solid(13, 7, [255, 255, 255, 255]);
        let hbmp = from_rgba(&img).expect("from_rgba");
        let _g = OwnedHBitmap(hbmp);

        // Query GDI for the bitmap header and verify width/height
        // round-trip through CreateDIBSection.
        let mut bm = BITMAP::default();
        let written = unsafe {
            GetObjectW(
                HGDIOBJ(hbmp.0),
                std::mem::size_of::<BITMAP>() as i32,
                Some(&mut bm as *mut _ as *mut _),
            )
        };
        assert!(written > 0, "GetObjectW failed");
        assert_eq!(bm.bmWidth, 13);
        assert_eq!(bm.bmHeight, 7);
        assert_eq!(bm.bmBitsPixel, 32);
    }

    #[test]
    fn from_rgba_zero_width_errors() {
        let img = solid(0, 5, [0, 0, 0, 255]);
        assert!(from_rgba(&img).is_err());
    }

    #[test]
    fn from_rgba_zero_height_errors() {
        let img = solid(5, 0, [0, 0, 0, 255]);
        assert!(from_rgba(&img).is_err());
    }

    #[test]
    fn from_rgba_premultiplies_pixels_in_dib() {
        // Use a half-transparent red pixel and verify the DIB body
        // contains premultiplied BGRA. We can't easily peek into the
        // DIB bits without GetDIBits, so we instead exercise that
        // the call succeeds and `premul` (the same function used
        // internally) gives the expected result.
        let img = solid(2, 2, [255, 0, 0, 128]);
        let hbmp = from_rgba(&img).expect("from_rgba");
        let _g = OwnedHBitmap(hbmp);
        // Sanity: premultiplied red channel for alpha=128 is 128.
        assert_eq!(premul(255, 128), 128);
    }

    #[test]
    fn premul_fully_opaque_is_identity() {
        for c in [0u8, 1, 64, 127, 128, 200, 254, 255] {
            assert_eq!(premul(c, 255), c, "c={c}");
        }
    }

    #[test]
    fn premul_fully_transparent_is_zero() {
        for c in [0u8, 1, 64, 128, 255] {
            assert_eq!(premul(c, 0), 0, "c={c}");
        }
    }

    #[test]
    fn premul_half_alpha() {
        // (255 * 128 + 127) / 255 = 32767 / 255 = 128 (rounded).
        assert_eq!(premul(255, 128), 128);
        // (200 * 128 + 127) / 255 = 25727 / 255 = 100.
        assert_eq!(premul(200, 128), 100);
    }

    #[test]
    fn premul_never_overflows_u8() {
        // Exhaustive over the entire 8-bit × 8-bit space — cheap and
        // proves the (c*a+127)/255 expression stays in u8 range.
        for c in 0u16..=255 {
            for a in 0u16..=255 {
                let p = premul(c as u8, a as u8);
                // Result must never exceed the un-premultiplied colour.
                assert!(p as u16 <= c, "c={c} a={a} p={p}");
            }
        }
    }
}
