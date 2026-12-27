//! Image decoding with format-specific dispatch.
//!
//! Most formats (JPEG/PNG/GIF/BMP/TIFF/ICO/WebP) go through the
//! `image` crate's `ImageReader`, which auto-detects format from
//! magic bytes and enforces pre-decode dimension/allocation limits.
//!
//! **JXL** (JPEG XL) goes through `jxl-image-rs-integration`, which
//! adapts the pure-Rust `jxl` decoder (jxl-rs) to the `image`
//! crate's `ImageDecoder` trait. That is the same decoder Chrome and
//! Firefox ship. It lives behind the `jxl` Cargo feature, which is
//! on by default; `--no-default-features` drops it and saves ~2.3 MB
//! of DLL.
//!
//! **AVIF** goes through `rav1d`, the Rust port of dav1d, wrapped in
//! [`avif`]. It lives behind the `avif` Cargo feature, also on by
//! default.
//!
//! **HEIC** goes through Windows itself, see [`heic`], and needs
//! extensions from Microsoft Store that not every PC has. AVIF files
//! of a kind [`avif`] doesn't handle get a second chance there.

#[cfg(feature = "avif")]
mod avif;
pub mod heic;

use std::error::Error;
use std::io::Cursor;

use image::metadata::Orientation;
use image::{DynamicImage, ImageDecoder, ImageReader, Limits};

use crate::failure::Failure;
use crate::{alog, limits};

/// Decode image bytes into a full-resolution `DynamicImage`,
/// dispatching by filename extension. The format is still verified
/// by the underlying decoder, so a mislabeled file fails cleanly
/// with a decode error rather than misbehaving.
///
/// This always decodes at full resolution. For the thumbnail path
/// (where only a small target size is needed) prefer
/// [`decode_for_thumbnail`], which skips a large fraction of the
/// JPEG decode cost by asking libjpeg for a pre-scaled output.
pub fn decode_with_limits(name: &str, bytes: &[u8]) -> Result<DynamicImage, Box<dyn Error>> {
    if let Some(brands) = heif_brands(bytes) {
        return decode_heif(brands, bytes);
    }
    #[cfg(feature = "jxl")]
    if name.to_ascii_lowercase().ends_with(".jxl") {
        return decode_jxl(bytes);
    }
    let _ = name; // only used by the `jxl` branch
    decode_via_image_crate(bytes)
}

/// Decode with an intent to resize down to `target_px` on the
/// longest side. For JPEG inputs, this uses the codec's native
/// 1/2 / 1/4 / 1/8 DCT scaling so a 2000×3000 comic page is
/// delivered at ~512×768 (scale=1/4) instead of being decoded at
/// full resolution only to be thrown away by a subsequent
/// `resize`. For other formats — PNG, WebP, GIF, etc. — returns
/// the full-resolution image, because their decoders do not
/// support sub-resolution decoding in any meaningful form.
///
/// The caller is still expected to run a final high-quality
/// `resize` pass to hit the exact target; this function only
/// shrinks the *input* cost.
pub fn decode_for_thumbnail(
    name: &str,
    bytes: &[u8],
    target_px: u32,
) -> Result<DynamicImage, Box<dyn Error>> {
    if let Some(brands) = heif_brands(bytes) {
        return decode_heif(brands, bytes);
    }
    #[cfg(feature = "jxl")]
    if name.to_ascii_lowercase().ends_with(".jxl") {
        return decode_jxl(bytes);
    }
    let _ = name;

    match try_decode_jpeg_scaled(bytes, target_px) {
        Ok(Some(img)) => return Ok(img),
        Ok(None) => {}
        // `jpeg-decoder` rejects files the `image` crate still decodes,
        // most commonly ones cut off before the end. The generic path
        // enforces the same limits, so retrying there is safe.
        Err(e) => alog!("  scaled JPEG decode failed, retrying: {e}"),
    }
    decode_via_image_crate(bytes)
}

/// The brands of a file in the HEIF container, which both AVIF and HEIC
/// use: the content of its `ftyp` box, a list of four-letter codes.
fn heif_brands(bytes: &[u8]) -> Option<&[u8]> {
    let size = u32::from_be_bytes(*bytes.first_chunk()?) as usize;
    (bytes.get(4..8)? == b"ftyp").then(|| bytes.get(8..size))?
}

fn decode_heif(brands: &[u8], bytes: &[u8]) -> Result<DynamicImage, Box<dyn Error>> {
    let is_avif = brands.chunks(4).any(|b| b == b"avif" || b == b"avis");
    if !is_avif {
        return heic::decode(bytes);
    }
    #[cfg(feature = "avif")]
    return avif::decode(bytes).or_else(|e| {
        // Animations and images put together from tiles, for example.
        if Failure::of(&*e) == Failure::Unsupported {
            alog!("  AVIF not supported, asking Windows: {e}");
            heic::decode(bytes).map_err(|_| e)
        } else {
            Err(e)
        }
    });
    #[cfg(not(feature = "avif"))]
    heic::decode(bytes)
}

/// JPEG magic bytes: every JPEG starts with `FF D8 FF`. Sniffing
/// the content (not the filename) means a `.png` that is actually
/// a JPEG still hits the fast path, and — more importantly — a
/// `.jpg` that is actually a PNG falls through instead of crashing
/// the JPEG decoder.
fn is_jpeg(bytes: &[u8]) -> bool {
    bytes.len() >= 3 && &bytes[..3] == b"\xFF\xD8\xFF"
}

/// If `bytes` is a JPEG, decode it via `jpeg-decoder` using the
/// largest DCT scale factor (1/1, 1/2, 1/4, 1/8) whose output is
/// still ≥ `target_px * 2`. The ×2 headroom is so the subsequent
/// high-quality resize has enough input to work with — scaling
/// down 2× in the resizer looks much better than scaling up 1.2×
/// from an over-shrunken source.
///
/// `jpeg-decoder` handles the "source already small" case itself:
/// `scale(requested)` returns 1/1 when no sub-resolution factor
/// produces an output ≥ `requested`.
///
/// Returns `Ok(None)` when the input isn't JPEG (magic bytes don't
/// match) or when the source's pixel format isn't one we can map
/// to a `DynamicImage` losslessly. On `Ok(None)` and on errors the
/// caller falls through to the generic `image`-crate decoder.
fn try_decode_jpeg_scaled(
    bytes: &[u8],
    target_px: u32,
) -> Result<Option<DynamicImage>, Box<dyn Error>> {
    if !is_jpeg(bytes) {
        return Ok(None);
    }
    use image::{ImageBuffer, Luma, Rgb};
    use jpeg_decoder::{CodingProcess, Decoder, PixelFormat};

    let mut decoder = Decoder::new(Cursor::new(bytes));
    decoder.read_info()?;
    let info = decoder
        .info()
        .ok_or("JPEG info unavailable after read_info")?;

    // Pre-scale dimension guard — matches the cap the `image` crate
    // would enforce via its `Limits` on the full-decode path.
    let src_w = info.width as u32;
    let src_h = info.height as u32;
    if src_w > limits::MAX_IMAGE_DIMENSION || src_h > limits::MAX_IMAGE_DIMENSION {
        return Err(
            Failure::TooLarge.because(format!("JPEG dimensions too large: {src_w}x{src_h}"))
        );
    }

    // Ask for target×2. jpeg-decoder picks the largest supported
    // scale (8/4/2/1) whose output on the longer axis is still
    // ≥ requested. Small sources collapse to 1/1 naturally.
    let (out_w, out_h) = if target_px > 0 {
        let requested = target_px.saturating_mul(2).min(u16::MAX as u32) as u16;
        decoder.scale(requested, requested)?
    } else {
        (info.width, info.height)
    };
    let w = out_w as u32;
    let h = out_h as u32;

    // Post-scale allocation guard. Even after a successful scale the
    // output could be enormous if the source was 16000×16000.
    let bpp = match info.pixel_format {
        PixelFormat::L8 => 1u64,
        PixelFormat::L16 => 2,
        PixelFormat::RGB24 => 3,
        PixelFormat::CMYK32 => 4,
    };
    let pixel_bytes = (w as u64).saturating_mul(h as u64).saturating_mul(bpp);
    if pixel_bytes > limits::MAX_IMAGE_ALLOC {
        return Err(Failure::TooLarge.because(format!(
            "JPEG decoded buffer would exceed allocation limit: {pixel_bytes}"
        )));
    }

    // Progressive frames are the exception to "scaling shrinks the
    // cost": jpeg-decoder keeps every DCT coefficient of the unscaled
    // image (one i16 per sample) and allocates that as soon as it sees
    // the first scan header. Hand those to the `image` crate, which
    // enforces `MAX_IMAGE_ALLOC` on its own allocations.
    if info.coding_process == CodingProcess::DctProgressive {
        let components = match info.pixel_format {
            PixelFormat::L8 | PixelFormat::L16 => 1u64,
            PixelFormat::RGB24 => 3,
            PixelFormat::CMYK32 => 4,
        };
        let coefficient_bytes = (src_w as u64)
            .saturating_mul(src_h as u64)
            .saturating_mul(components)
            .saturating_mul(2);
        if coefficient_bytes > limits::MAX_IMAGE_ALLOC {
            return Ok(None);
        }
    }

    let pixels = decoder.decode()?;

    let mut img = match info.pixel_format {
        PixelFormat::RGB24 => {
            let buf: ImageBuffer<Rgb<u8>, Vec<u8>> =
                ImageBuffer::from_raw(w, h, pixels).ok_or("JPEG RGB24 buffer size mismatch")?;
            DynamicImage::ImageRgb8(buf)
        }
        PixelFormat::L8 => {
            let buf: ImageBuffer<Luma<u8>, Vec<u8>> =
                ImageBuffer::from_raw(w, h, pixels).ok_or("JPEG L8 buffer size mismatch")?;
            DynamicImage::ImageLuma8(buf)
        }
        // L16 (16-bit grey) and CMYK32 are rare in JPEGs and need
        // a colour-space conversion we'd rather not hand-roll. Fall
        // back to the full-featured `image`-crate decoder for these.
        PixelFormat::L16 | PixelFormat::CMYK32 => return Ok(None),
    };
    if let Some(orientation) = decoder.exif_data().and_then(Orientation::from_exif_chunk) {
        img.apply_orientation(orientation);
    }
    Ok(Some(img))
}

fn make_limits() -> Limits {
    let mut l = Limits::default();
    l.max_image_width = Some(limits::MAX_IMAGE_DIMENSION);
    l.max_image_height = Some(limits::MAX_IMAGE_DIMENSION);
    l.max_alloc = Some(limits::MAX_IMAGE_ALLOC);
    l
}

fn decode_via_image_crate(bytes: &[u8]) -> Result<DynamicImage, Box<dyn Error>> {
    let mut reader = ImageReader::new(Cursor::new(bytes)).with_guessed_format()?;
    reader.limits(make_limits());
    let mut decoder = reader.into_decoder()?;

    // `ImageReader::decode` would do this for us, but it has no way to
    // ask for the orientation: count the output buffer against the
    // budget and leave the decoder what remains.
    let mut limits = make_limits();
    limits.reserve(decoder.total_bytes())?;
    decoder.set_limits(limits)?;

    // Cameras and phones store the sensor image as is and record how to
    // turn it. Unreadable metadata is no reason to drop the picture.
    let orientation = decoder.orientation().unwrap_or(Orientation::NoTransforms);
    let mut img = DynamicImage::from_decoder(decoder)?;
    img.apply_orientation(orientation);
    Ok(img)
}

#[cfg(feature = "jxl")]
fn decode_jxl(bytes: &[u8]) -> Result<DynamicImage, Box<dyn Error>> {
    use image::ImageDecoder;
    use jxl_image_rs_integration::JxlDecoder;

    let decoder = JxlDecoder::new(Cursor::new(bytes))?;
    let (w, h) = decoder.dimensions();

    // Pre-decode size guard — `image::Limits` isn't honoured by every
    // third-party decoder, so we check manually before committing.
    if w > limits::MAX_IMAGE_DIMENSION || h > limits::MAX_IMAGE_DIMENSION {
        return Err(Failure::TooLarge.because(format!("JXL dimensions too large: {w}x{h}")));
    }
    // Not simply 4 bytes per pixel: 16-bit and float images need more.
    let pixel_bytes = decoder.total_bytes();
    if pixel_bytes > limits::MAX_IMAGE_ALLOC {
        return Err(Failure::TooLarge.because(format!(
            "JXL would allocate {pixel_bytes} bytes, exceeds limit"
        )));
    }

    Ok(DynamicImage::from_decoder(decoder)?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{ImageBuffer, Rgba};

    /// Check the picture the `quarters.*` fixtures show: red, green,
    /// blue and white, from the top left. Generous, because Windows
    /// converts the colours a little differently.
    pub(super) fn assert_quarters(image: &DynamicImage) {
        let image = image.to_rgb8();
        let (w, h) = image.dimensions();
        for (x, y, want) in [
            (w / 8, h / 8, [220, 30, 30]),
            (w * 7 / 8, h / 8, [30, 180, 60]),
            (w / 8, h * 7 / 8, [30, 60, 200]),
            (w * 7 / 8, h * 7 / 8, [240, 240, 240]),
        ] {
            let got = image.get_pixel(x, y).0;
            let close = got.iter().zip(want).all(|(a, b)| a.abs_diff(b) < 30);
            assert!(close, "({x}, {y}) is {got:?}, not {want:?}");
        }
    }

    #[cfg(feature = "avif")]
    #[test]
    fn avif_is_recognised_whatever_its_name() {
        let bytes = include_bytes!("../tests/fixtures/quarters.avif");
        for name in ["a.avif", "a.jpg"] {
            assert_quarters(&decode_with_limits(name, bytes).expect(name));
            assert_quarters(&decode_for_thumbnail(name, bytes, 32).expect(name));
        }
    }

    #[cfg(feature = "avif")]
    #[test]
    fn an_animated_avif_is_unsupported_or_left_to_windows() {
        let mut bytes = include_bytes!("../tests/fixtures/quarters.avif").to_vec();
        bytes[8..12].copy_from_slice(b"avis");
        if let Err(e) = decode_with_limits("a.avif", &bytes) {
            assert_eq!(Failure::of(&*e), Failure::Unsupported);
        }
    }

    /// Encode a tiny solid-colour image to PNG bytes via the `image`
    /// crate. Used as a known-good fixture for round-tripping through
    /// `decode_with_limits`.
    fn make_png(w: u32, h: u32) -> Vec<u8> {
        let img: ImageBuffer<Rgba<u8>, Vec<u8>> =
            ImageBuffer::from_fn(w, h, |_, _| Rgba([10, 20, 30, 255]));
        let mut out = Vec::new();
        DynamicImage::ImageRgba8(img)
            .write_to(&mut Cursor::new(&mut out), image::ImageFormat::Png)
            .unwrap();
        out
    }

    #[cfg(feature = "jxl")]
    #[test]
    fn a_huge_16_bit_jxl_is_too_large() {
        // 10000 x 9500 pixels: 570 MB at 6 bytes each.
        let bytes = include_bytes!("../tests/fixtures/huge-16-bit.jxl");
        let e = decode_with_limits("a.jxl", bytes).expect_err("over the limit");
        assert_eq!(Failure::of(&*e), Failure::TooLarge);
        assert!(e.to_string().contains("would allocate"), "{e}");
    }

    fn make_jpeg(w: u32, h: u32) -> Vec<u8> {
        let img: ImageBuffer<image::Rgb<u8>, Vec<u8>> =
            ImageBuffer::from_fn(w, h, |_, _| image::Rgb([200, 100, 50]));
        let mut out = Vec::new();
        DynamicImage::ImageRgb8(img)
            .write_to(&mut Cursor::new(&mut out), image::ImageFormat::Jpeg)
            .unwrap();
        out
    }

    /// `make_jpeg` with an Exif segment that says "rotate 90° clockwise
    /// to display" (orientation 6).
    fn make_rotated_jpeg(w: u32, h: u32) -> Vec<u8> {
        let mut exif = b"Exif\0\0II*\0\x08\0\0\0\x01\0".to_vec();
        // One IFD entry: tag 0x0112, type SHORT, count 1, value 6.
        exif.extend_from_slice(&[0x12, 0x01, 3, 0, 1, 0, 0, 0, 6, 0, 0, 0]);
        exif.extend_from_slice(&[0; 4]); // no further IFD

        let jpeg = make_jpeg(w, h);
        let mut out = jpeg[..2].to_vec(); // SOI
        out.extend_from_slice(&[0xFF, 0xE1]);
        out.extend_from_slice(&(exif.len() as u16 + 2).to_be_bytes());
        out.extend_from_slice(&exif);
        out.extend_from_slice(&jpeg[2..]);
        out
    }

    #[test]
    fn exif_orientation_is_applied() {
        let bytes = make_rotated_jpeg(400, 200);
        let full = decode_with_limits("photo.jpg", &bytes).expect("full decode");
        assert_eq!((full.width(), full.height()), (200, 400));
        let thumb = decode_for_thumbnail("photo.jpg", &bytes, 256).expect("thumbnail decode");
        assert_eq!((thumb.width(), thumb.height()), (200, 400));
        // Large enough for the scaled JPEG path to shrink it.
        let bytes = make_rotated_jpeg(2048, 1024);
        let thumb = decode_for_thumbnail("photo.jpg", &bytes, 128).expect("scaled decode");
        assert!(thumb.width() < 1024 && thumb.width() < thumb.height());
    }

    #[test]
    fn truncated_jpeg_still_decodes_for_a_thumbnail() {
        for (w, h) in [(400, 600), (1600, 2400)] {
            let bytes = make_jpeg(w, h);
            let cut = &bytes[..bytes.len() * 9 / 10];
            let img = decode_for_thumbnail("cut.jpg", cut, 256).expect("truncated JPEG");
            assert_eq!(img.width(), w);
        }
    }

    #[test]
    fn decode_png_roundtrip() {
        let bytes = make_png(8, 5);
        let img = decode_with_limits("foo.png", &bytes).expect("decode");
        assert_eq!(img.width(), 8);
        assert_eq!(img.height(), 5);
    }

    #[test]
    fn decode_jpeg_roundtrip() {
        let bytes = make_jpeg(16, 9);
        let img = decode_with_limits("foo.jpg", &bytes).expect("decode");
        assert_eq!(img.width(), 16);
        assert_eq!(img.height(), 9);
    }

    #[test]
    fn decode_uses_content_not_filename() {
        // The file is named .jpg but the bytes are PNG. Decoding
        // should still succeed because the image crate sniffs the
        // magic bytes rather than trusting the filename.
        let bytes = make_png(4, 4);
        let img = decode_with_limits("lying.jpg", &bytes).expect("decode");
        assert_eq!(img.width(), 4);
    }

    #[test]
    fn decode_rejects_garbage() {
        let bytes = b"this is not an image at all";
        assert!(decode_with_limits("foo.png", bytes).is_err());
    }

    #[test]
    fn decode_rejects_empty() {
        assert!(decode_with_limits("foo.png", b"").is_err());
    }

    #[test]
    fn decode_for_thumbnail_large_jpeg_is_scaled_down() {
        // Source 2048×2048. Target 256. The JPEG DCT scale options
        // are 1/1, 1/2, 1/4, 1/8 — the smallest that still leaves
        // >= target*2 (512) on the long side is 1/2 (→ 1024) since
        // 1/4 (→ 512) is exactly the threshold. Either 1/2 or 1/4
        // is acceptable here; what we verify is that we got back an
        // image materially smaller than the source.
        let bytes = make_jpeg(2048, 2048);
        let img = decode_for_thumbnail("big.jpg", &bytes, 256).expect("decode_for_thumbnail");
        assert!(
            img.width() < 2048,
            "expected scaled-down decode, got {}×{}",
            img.width(),
            img.height()
        );
        // And it should be >= target*2 so the resizer has enough
        // input quality to work with.
        assert!(
            img.width() >= 512,
            "scaled output too small: {}×{}",
            img.width(),
            img.height()
        );
    }

    #[test]
    fn decode_for_thumbnail_small_jpeg_is_not_scaled() {
        // Source 128×128. Target 256. No scaling possible (source
        // is already smaller than target*2), so we get the full
        // image back.
        let bytes = make_jpeg(128, 128);
        let img = decode_for_thumbnail("small.jpg", &bytes, 256).expect("decode_for_thumbnail");
        assert_eq!(img.width(), 128);
        assert_eq!(img.height(), 128);
    }

    #[test]
    fn decode_for_thumbnail_png_falls_through_to_full_decode() {
        // PNG doesn't support sub-resolution decoding in the image
        // crate, so we expect the full image back even under
        // `decode_for_thumbnail`.
        let bytes = make_png(512, 512);
        let img = decode_for_thumbnail("foo.png", &bytes, 64).expect("decode_for_thumbnail");
        assert_eq!(img.width(), 512);
        assert_eq!(img.height(), 512);
    }

    #[test]
    fn decode_for_thumbnail_png_labeled_jpg_is_decoded_correctly() {
        // Magic-bytes sniffing: a PNG named `.jpg` must NOT hit the
        // JPEG scale path (it would crash the JPEG decoder).
        let bytes = make_png(64, 64);
        let img = decode_for_thumbnail("lying.jpg", &bytes, 32).expect("decode_for_thumbnail");
        assert_eq!(img.width(), 64);
    }

    #[test]
    fn decode_for_thumbnail_jpeg_labeled_png_still_scales() {
        // Inverse: a JPEG named `.png` should still benefit from
        // the scaled path, because we check magic bytes, not name.
        let bytes = make_jpeg(1024, 1024);
        let img = decode_for_thumbnail("lying.png", &bytes, 128).expect("decode_for_thumbnail");
        assert!(img.width() < 1024, "expected scaled-down JPEG");
    }

    #[test]
    fn decode_for_thumbnail_rejects_garbage() {
        assert!(decode_for_thumbnail("foo.jpg", b"not an image", 64).is_err());
    }

    #[test]
    fn decode_for_thumbnail_target_zero_is_full_decode() {
        // Defensive: a target of 0 shouldn't crash. We just decode
        // the source at full resolution.
        let bytes = make_jpeg(64, 64);
        let img = decode_for_thumbnail("foo.jpg", &bytes, 0).expect("decode_for_thumbnail");
        assert_eq!(img.width(), 64);
    }

    #[test]
    fn limits_are_set_from_module_constants() {
        // Guard against a future refactor that forgets to wire the
        // image crate's Limits to our `limits` module.
        let l = make_limits();
        assert_eq!(l.max_image_width, Some(limits::MAX_IMAGE_DIMENSION));
        assert_eq!(l.max_image_height, Some(limits::MAX_IMAGE_DIMENSION));
        assert_eq!(l.max_alloc, Some(limits::MAX_IMAGE_ALLOC));
    }
}
