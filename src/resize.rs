//! Image scaling for thumbnails and the preview pane.

use std::error::Error;

use fast_image_resize::{FilterType, ResizeAlg, ResizeOptions, Resizer};
use image::{DynamicImage, RgbaImage};

/// Scale to fit inside a `size` × `size` square, keeping the aspect
/// ratio. Smaller images are scaled up.
pub fn fit_square(img: &DynamicImage, size: u32) -> Result<RgbaImage, Box<dyn Error>> {
    let (width, height) = (img.width(), img.height());
    let scale = f64::from(size) / f64::from(width.max(height).max(1));
    let side = |len: u32| ((f64::from(len) * scale).round() as u32).max(1);
    exact(img, side(width), side(height))
}

/// Scale to exactly `width` × `height`.
///
/// Uses a bilinear filter whose support grows with the scale factor, so
/// shrinking averages over all source pixels. Fast, and visually fine at
/// thumbnail sizes. Colours are weighted by alpha: otherwise the colour
/// hidden in transparent pixels, mostly black, would bleed into the
/// edges of the visible part.
pub fn exact(img: &DynamicImage, width: u32, height: u32) -> Result<RgbaImage, Box<dyn Error>> {
    let mut out = DynamicImage::new(width, height, img.color());
    let options = ResizeOptions::new()
        .resize_alg(ResizeAlg::Convolution(FilterType::Bilinear))
        .use_alpha(true);
    Resizer::new().resize(img, &mut out, &options)?;
    Ok(out.into_rgba8())
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{ColorType, Rgba};

    #[test]
    fn fit_square_keeps_the_aspect_ratio() {
        for (source, expected) in [
            ((200, 300), (171, 256)),
            ((300, 200), (256, 171)),
            ((60, 90), (171, 256)), // scaled up
            ((256, 256), (256, 256)),
            ((10_000, 1), (256, 1)), // never down to zero
        ] {
            let img = DynamicImage::new_rgb8(source.0, source.1);
            let out = fit_square(&img, 256).unwrap();
            assert_eq!(out.dimensions(), expected, "{source:?}");
        }
    }

    #[test]
    fn every_pixel_type_is_supported() {
        for color in [
            ColorType::L8,
            ColorType::La8,
            ColorType::Rgb8,
            ColorType::Rgba8,
            ColorType::L16,
            ColorType::La16,
            ColorType::Rgb16,
            ColorType::Rgba16,
            ColorType::Rgb32F,
            ColorType::Rgba32F,
        ] {
            let mut white = image::RgbaImage::new(40, 40);
            white.fill(255);
            let img = match color {
                ColorType::L8 => DynamicImage::from(white).into_luma8().into(),
                ColorType::La8 => DynamicImage::from(white).into_luma_alpha8().into(),
                ColorType::Rgb8 => DynamicImage::from(white).into_rgb8().into(),
                ColorType::Rgba8 => DynamicImage::from(white),
                ColorType::L16 => DynamicImage::from(white).into_luma16().into(),
                ColorType::La16 => DynamicImage::from(white).into_luma_alpha16().into(),
                ColorType::Rgb16 => DynamicImage::from(white).into_rgb16().into(),
                ColorType::Rgba16 => DynamicImage::from(white).into_rgba16().into(),
                ColorType::Rgb32F => DynamicImage::from(white).into_rgb32f().into(),
                _ => DynamicImage::from(white).into_rgba32f().into(),
            };
            assert_eq!(img.color(), color);
            let out = fit_square(&img, 16).unwrap();
            assert_eq!(out.get_pixel(8, 8), &Rgba([255; 4]), "{color:?}");
        }
    }

    #[test]
    fn transparent_pixels_do_not_darken_the_edge() {
        // White on the left, transparent black on the right. The edge
        // falls inside an output pixel, which must stay white.
        let img = RgbaImage::from_fn(400, 400, |x, _| {
            if x < 203 {
                Rgba([255, 255, 255, 255])
            } else {
                Rgba([0, 0, 0, 0])
            }
        });
        let out = fit_square(&img.into(), 100).unwrap();
        let mut partly_covered = 0;
        for Rgba([r, g, b, a]) in out.pixels().copied() {
            if a > 0 {
                assert!(r.min(g).min(b) >= 250, "dark edge: {:?}", [r, g, b, a]);
            }
            partly_covered += usize::from(a > 0 && a < 255);
        }
        assert!(partly_covered > 0, "the edge must not fall between pixels");
    }
}
