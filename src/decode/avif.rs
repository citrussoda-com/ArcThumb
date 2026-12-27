//! AVIF decoding: `avif-parse` for the container, `rav1d` (the Rust
//! port of dav1d) for the AV1 data, and the conversion to RGB here.
//!
//! `rav1d` exposes little more than dav1d's C interface, so this wraps the few
//! calls a still image needs. Its assembly is switched off: it would
//! need NASM to build.

use std::error::Error;
use std::mem::MaybeUninit;
use std::ptr::{self, NonNull};

use avif_parse::AV1Metadata;
use image::metadata::Orientation;
use image::{DynamicImage, GrayImage, RgbImage, RgbaImage};
use rav1d::Dav1dResult;
use rav1d::include::dav1d::data::Dav1dData;
use rav1d::include::dav1d::dav1d::{Dav1dContext, Dav1dSettings};
use rav1d::include::dav1d::headers::{
    DAV1D_MC_BT709, DAV1D_MC_BT2020_CL, DAV1D_MC_BT2020_NCL, DAV1D_MC_IDENTITY,
    DAV1D_MC_SMPTE_YCGCO, DAV1D_MC_SMPTE240, DAV1D_PIXEL_LAYOUT_I400, DAV1D_PIXEL_LAYOUT_I420,
    DAV1D_PIXEL_LAYOUT_I422,
};
use rav1d::include::dav1d::picture::Dav1dPicture;
use rav1d::src::lib::{
    dav1d_close, dav1d_data_create, dav1d_data_unref, dav1d_default_settings, dav1d_get_picture,
    dav1d_open, dav1d_picture_unref, dav1d_send_data,
};

use crate::failure::Failure;
use crate::limits;

/// Most pixels an image may have: the result takes up to 4 bytes each.
const MAX_PIXELS: u64 = limits::MAX_IMAGE_ALLOC / 4;

pub fn decode(bytes: &[u8]) -> Result<DynamicImage, Box<dyn Error>> {
    let avif = match avif_parse::read_avif(&mut &bytes[..]) {
        Ok(avif) => avif,
        Err(avif_parse::Error::Unsupported(what)) => return Err(Failure::Unsupported.because(what)),
        Err(e) => return Err(e.into()),
    };

    let color = Picture::decode(&avif.primary_item)?;
    let mut image = match &avif.alpha_item {
        None if color.is_gray() => DynamicImage::ImageLuma8(color.to_gray()),
        None => DynamicImage::ImageRgb8(color.to_rgb()),
        Some(alpha) => {
            let alpha = Picture::decode(alpha)?.to_gray();
            let rgb = color.to_rgb();
            DynamicImage::ImageRgba8(add_alpha(&rgb, &alpha, avif.premultiplied_alpha)?)
        }
    };
    for orientation in orientations(bytes).unwrap_or_default() {
        image.apply_orientation(orientation);
    }
    Ok(image)
}

fn check_size(av1: &[u8]) -> Result<(), Box<dyn Error>> {
    let meta = AV1Metadata::parse_av1_bitstream(av1)?;
    let (w, h) = (meta.max_frame_width.get(), meta.max_frame_height.get());
    if w > limits::MAX_IMAGE_DIMENSION
        || h > limits::MAX_IMAGE_DIMENSION
        || u64::from(w) * u64::from(h) > MAX_PIXELS
    {
        return Err(Failure::TooLarge.because(format!("AVIF dimensions too large: {w}x{h}")));
    }
    Ok(())
}

fn add_alpha(
    rgb: &RgbImage,
    alpha: &GrayImage,
    premultiplied: bool,
) -> Result<RgbaImage, Box<dyn Error>> {
    if rgb.dimensions() != alpha.dimensions() {
        return Err("AVIF alpha has another size than the image".into());
    }
    let mut out = RgbaImage::new(rgb.width(), rgb.height());
    for ((to, rgb), alpha) in out.pixels_mut().zip(rgb.pixels()).zip(alpha.pixels()) {
        let a = alpha[0];
        let color = rgb.0.map(|c| match a {
            1..=254 if premultiplied => (u32::from(c) * 255 / u32::from(a)).min(255) as u8,
            _ => c,
        });
        to.0 = [color[0], color[1], color[2], a];
    }
    Ok(out)
}

// ---------------------------------------------------------------------
// rav1d
// ---------------------------------------------------------------------

fn check(result: Dav1dResult) -> Result<(), Box<dyn Error>> {
    match result.0 {
        0 => Ok(()),
        code => Err(format!("rav1d error {code}").into()),
    }
}

struct Decoder(Option<Dav1dContext>);

impl Decoder {
    fn open() -> Result<Self, Box<dyn Error>> {
        let mut settings = MaybeUninit::<Dav1dSettings>::uninit();
        let mut context = None;
        // SAFETY: `dav1d_default_settings` initialises all of `settings`.
        unsafe {
            dav1d_default_settings(NonNull::from(&mut settings).cast());
            let settings = settings.assume_init_mut();
            // rav1d doesn't wait for its worker threads to end, and they
            // must not outlive the DLL. One thread means no workers.
            settings.n_threads = 1;
            settings.max_frame_delay = 1;
            settings.all_layers = 0;
            settings.frame_size_limit = MAX_PIXELS as u32;
            check(dav1d_open(
                Some(NonNull::from(&mut context)),
                Some(NonNull::from(settings)),
            ))?;
        }
        Ok(Self(context))
    }

    /// The next finished picture, if there is one.
    fn picture(&mut self) -> Option<Picture> {
        let mut picture = Picture(Dav1dPicture::default());
        // SAFETY: the context is open and the picture is writable.
        let result = unsafe { dav1d_get_picture(self.0, Some(NonNull::from(&mut picture.0))) };
        (result.0 == 0).then_some(picture)
    }
}

impl Drop for Decoder {
    fn drop(&mut self) {
        // SAFETY: the context came from `dav1d_open`.
        unsafe { dav1d_close(Some(NonNull::from(&mut self.0))) };
    }
}

/// Compressed data on its way into the decoder.
struct Data(Dav1dData);

impl Data {
    fn copy_of(bytes: &[u8]) -> Result<Self, Box<dyn Error>> {
        let mut data = Self(Dav1dData::default());
        // SAFETY: a buffer that isn't null has room for `bytes.len()`.
        unsafe {
            let buffer = dav1d_data_create(Some(NonNull::from(&mut data.0)), bytes.len());
            if buffer.is_null() {
                return Err("rav1d could not allocate its input".into());
            }
            ptr::copy_nonoverlapping(bytes.as_ptr(), buffer, bytes.len());
        }
        Ok(data)
    }
}

impl Drop for Data {
    fn drop(&mut self) {
        // SAFETY: valid also after the decoder took the buffer.
        unsafe { dav1d_data_unref(Some(NonNull::from(&mut self.0))) };
    }
}

/// A decoded picture. Its buffers stay valid without the decoder.
struct Picture(Dav1dPicture);

impl Drop for Picture {
    fn drop(&mut self) {
        // SAFETY: a default or a filled-in picture, unreferenced once.
        unsafe { dav1d_picture_unref(Some(NonNull::from(&mut self.0))) };
    }
}

impl Picture {
    fn decode(av1: &[u8]) -> Result<Self, Box<dyn Error>> {
        check_size(av1)?;
        let mut decoder = Decoder::open()?;
        let mut data = Data::copy_of(av1)?;
        let mut last = None;
        // Progressive images hold several pictures; the last is the full one.
        loop {
            // SAFETY: the context is open and `data` holds a buffer.
            let sent = unsafe { dav1d_send_data(decoder.0, Some(NonNull::from(&mut data.0))) };
            if sent.0 == 0 {
                break;
            }
            // Not accepted: a finished picture may be in the way.
            match decoder.picture() {
                Some(picture) => last = Some(picture),
                None => check(sent)?,
            }
        }
        while let Some(picture) = decoder.picture() {
            last = Some(picture);
        }
        let picture = last.ok_or("AVIF holds no picture")?;
        // A later sequence header can differ from the one checked above.
        let (w, h) = (picture.0.p.w, picture.0.p.h);
        if w <= 0 || h <= 0 || w as u64 * h as u64 > MAX_PIXELS {
            return Err(Failure::TooLarge.because(format!("AVIF picture is {w}x{h}")));
        }
        Ok(picture)
    }

    fn is_gray(&self) -> bool {
        self.0.p.layout == DAV1D_PIXEL_LAYOUT_I400
    }

    /// `width` samples of a row. The bit depth decides the sample type,
    /// so `T` must be `u8` for 8 bits and `u16` above.
    fn row<T: Sample>(&self, plane: usize, y: usize, width: usize) -> &[T] {
        let bytes = if self.0.p.bpc == 8 { 1 } else { 2 };
        assert_eq!(size_of::<T>(), bytes);
        let stride = self.0.stride[usize::from(plane != 0)];
        assert!(stride.unsigned_abs() >= width * bytes);
        let data = self.0.data[plane].expect("plane of a decoded picture");
        // SAFETY: rav1d allocates every row of the planes the layout has,
        // aligned for the sample type. Callers stay within the height.
        unsafe {
            let start = data.as_ptr().cast::<u8>().offset(stride * y as isize);
            std::slice::from_raw_parts(start.cast::<T>(), width)
        }
    }

    fn matrix_and_range(&self) -> (Matrix, bool) {
        // SAFETY: a decoded picture keeps its sequence header alive.
        let Some(header) = self.0.seq_hdr.map(|h| unsafe { h.as_ref() }) else {
            return (Matrix::BT601, false);
        };
        let matrix = match header.mtrx {
            DAV1D_MC_IDENTITY => Matrix::Identity,
            DAV1D_MC_SMPTE_YCGCO => Matrix::YCgCo,
            DAV1D_MC_BT709 => Matrix::Weights(0.2126, 0.0722),
            DAV1D_MC_BT2020_NCL | DAV1D_MC_BT2020_CL => Matrix::Weights(0.2627, 0.0593),
            DAV1D_MC_SMPTE240 => Matrix::Weights(0.212, 0.087),
            _ => Matrix::BT601,
        };
        (matrix, header.color_range != 0)
    }

    fn to_gray(&self) -> GrayImage {
        if self.0.p.bpc == 8 {
            self.convert_gray::<u8>()
        } else {
            self.convert_gray::<u16>()
        }
    }

    fn to_rgb(&self) -> RgbImage {
        if self.is_gray() {
            return DynamicImage::ImageLuma8(self.to_gray()).into_rgb8();
        }
        if self.0.p.bpc == 8 {
            self.convert_rgb::<u8>()
        } else {
            self.convert_rgb::<u16>()
        }
    }

    fn convert_gray<T: Sample>(&self) -> GrayImage {
        let (w, h) = (self.0.p.w as usize, self.0.p.h as usize);
        let scale = Scale::new(self.0.p.bpc, self.matrix_and_range().1);
        let mut out = GrayImage::new(w as u32, h as u32);
        for (y, to) in out.chunks_exact_mut(w).enumerate() {
            for (to, &from) in to.iter_mut().zip(self.row::<T>(0, y, w)) {
                *to = to_byte(scale.luma(from.into()));
            }
        }
        out
    }

    fn convert_rgb<T: Sample>(&self) -> RgbImage {
        let (w, h) = (self.0.p.w as usize, self.0.p.h as usize);
        let (matrix, full_range) = self.matrix_and_range();
        let scale = Scale::new(self.0.p.bpc, full_range);
        let half_width =
            [DAV1D_PIXEL_LAYOUT_I420, DAV1D_PIXEL_LAYOUT_I422].contains(&self.0.p.layout);
        let half_height = self.0.p.layout == DAV1D_PIXEL_LAYOUT_I420;
        let shift = usize::from(half_width);
        let chroma_width = w.div_ceil(1 << shift);

        let mut out = RgbImage::new(w as u32, h as u32);
        for (y, to) in out.chunks_exact_mut(w * 3).enumerate() {
            let chroma_y = y >> usize::from(half_height);
            let luma = self.row::<T>(0, y, w);
            let u = self.row::<T>(1, chroma_y, chroma_width);
            let v = self.row::<T>(2, chroma_y, chroma_width);
            for (x, to) in to.as_chunks_mut::<3>().0.iter_mut().enumerate() {
                let y = luma[x].into();
                let (u, v) = (u[x >> shift].into(), v[x >> shift].into());
                let rgb = matrix.rgb(&scale, y, u, v);
                *to = rgb.map(to_byte);
            }
        }
        out
    }
}

trait Sample: Copy + Into<f32> {}
impl Sample for u8 {}
impl Sample for u16 {}

fn to_byte(value: f32) -> u8 {
    // A float cast saturates, so this also clamps.
    (value * 255.0 + 0.5) as u8
}

/// Maps samples of a bit depth and range to 0..1, or -0.5..0.5 for chroma.
struct Scale {
    luma_offset: f32,
    luma_scale: f32,
    chroma_offset: f32,
    chroma_scale: f32,
}

impl Scale {
    fn new(bit_depth: i32, full_range: bool) -> Self {
        let step = (1u32 << (bit_depth - 8)) as f32;
        let (offset, luma, chroma) = if full_range {
            let max = 256.0 * step - 1.0;
            (0.0, max, max)
        } else {
            (16.0 * step, 219.0 * step, 224.0 * step)
        };
        Self {
            luma_offset: offset,
            luma_scale: 1.0 / luma,
            chroma_offset: 128.0 * step,
            chroma_scale: 1.0 / chroma,
        }
    }

    fn luma(&self, sample: f32) -> f32 {
        (sample - self.luma_offset) * self.luma_scale
    }

    fn chroma(&self, sample: f32) -> f32 {
        (sample - self.chroma_offset) * self.chroma_scale
    }
}

#[derive(Clone, Copy)]
enum Matrix {
    /// The planes are green, blue and red.
    Identity,
    YCgCo,
    /// How much red and blue add to the luma.
    Weights(f32, f32),
}

impl Matrix {
    /// Also what other decoders assume when the file doesn't say.
    const BT601: Self = Self::Weights(0.299, 0.114);

    fn rgb(self, scale: &Scale, y: f32, u: f32, v: f32) -> [f32; 3] {
        let luma = scale.luma(y);
        match self {
            Self::Identity => [scale.luma(v), luma, scale.luma(u)],
            Self::YCgCo => {
                let (cg, co) = (scale.chroma(u), scale.chroma(v));
                [luma - cg + co, luma + cg, luma - cg - co]
            }
            Self::Weights(kr, kb) => {
                let r = luma + 2.0 * (1.0 - kr) * scale.chroma(v);
                let b = luma + 2.0 * (1.0 - kb) * scale.chroma(u);
                [r, (luma - kr * r - kb * b) / (1.0 - kr - kb), b]
            }
        }
    }
}

// ---------------------------------------------------------------------
// Orientation, which `avif-parse` doesn't report
// ---------------------------------------------------------------------

/// The boxes in `data`: type and content.
fn boxes(mut data: &[u8]) -> impl Iterator<Item = (&[u8], &[u8])> {
    std::iter::from_fn(move || {
        let size = u32::from_be_bytes(*data.first_chunk()?) as usize;
        let kind = data.get(4..8)?;
        // A box that runs to the end of the file, or a 64-bit size, is
        // only of use for the image data.
        let content = data.get(8..size)?;
        data = &data[size..];
        Some((kind, content))
    })
}

fn find<'a>(data: &'a [u8], kind: &[u8; 4]) -> Option<&'a [u8]> {
    boxes(data)
        .find(|(k, _)| k == kind)
        .map(|(_, content)| content)
}

/// Takes a big-endian number of `N` bytes off the front of `data`.
fn take<const N: usize>(data: &mut &[u8]) -> Option<usize> {
    let (number, rest) = data.split_first_chunk::<N>()?;
    *data = rest;
    Some(number.iter().fold(0, |n, &b| n << 8 | usize::from(b)))
}

/// How to turn and mirror the primary image, in this order. `None` if
/// the file can't be made sense of.
fn orientations(file: &[u8]) -> Option<Vec<Orientation>> {
    let meta = find(file, b"meta")?.get(4..)?;

    let mut pitm = find(meta, b"pitm")?;
    let primary = match take::<4>(&mut pitm)? >> 24 {
        0 => take::<2>(&mut pitm)?,
        _ => take::<4>(&mut pitm)?,
    };

    let iprp = find(meta, b"iprp")?;
    let properties: Vec<_> = boxes(find(iprp, b"ipco")?).collect();

    let mut ipma = find(iprp, b"ipma")?;
    let version_and_flags = take::<4>(&mut ipma)?;
    let wide_index = version_and_flags & 1 != 0;
    for _ in 0..take::<4>(&mut ipma)? {
        let item = match version_and_flags >> 24 {
            0 => take::<2>(&mut ipma)?,
            _ => take::<4>(&mut ipma)?,
        };
        let mut found = Vec::new();
        for _ in 0..take::<1>(&mut ipma)? {
            // The top bit says "essential". Indices start at 1.
            let index = if wide_index {
                take::<2>(&mut ipma)? & 0x7fff
            } else {
                take::<1>(&mut ipma)? & 0x7f
            };
            let property = index.checked_sub(1).and_then(|i| properties.get(i));
            let orientation = match property {
                // Anticlockwise quarter turns.
                Some((b"irot", [turns, ..])) => match turns & 3 {
                    0 => continue,
                    1 => Orientation::Rotate270,
                    2 => Orientation::Rotate180,
                    _ => Orientation::Rotate90,
                },
                Some((b"imir", [axis, ..])) => match axis & 1 {
                    0 => Orientation::FlipVertical,
                    _ => Orientation::FlipHorizontal,
                },
                _ => continue,
            };
            found.push(orientation);
        }
        if item == primary {
            return Some(found);
        }
    }
    Some(Vec::new())
}

#[cfg(test)]
mod tests {
    use super::super::tests::assert_quarters;
    use super::*;

    #[test]
    fn colors_come_out_right_in_every_layout() {
        for bytes in [
            &include_bytes!("../../tests/fixtures/quarters.avif")[..],
            include_bytes!("../../tests/fixtures/quarters-444.avif"),
            include_bytes!("../../tests/fixtures/quarters-10-bit.avif"),
        ] {
            let image = decode(bytes).expect("decode");
            assert_eq!((image.width(), image.height()), (64, 48));
            assert_quarters(&image);
        }
    }

    #[test]
    fn gray_stays_gray() {
        let bytes = include_bytes!("../../tests/fixtures/quarters-gray.avif");
        let DynamicImage::ImageLuma8(image) = decode(bytes).expect("decode") else {
            panic!("not a gray image");
        };
        // The luma of the red and the white quarter.
        assert!(image.get_pixel(8, 8)[0].abs_diff(87) < 4);
        assert!(image.get_pixel(56, 40)[0].abs_diff(240) < 4);
    }

    #[test]
    fn alpha_is_kept() {
        let bytes = include_bytes!("../../tests/fixtures/quarters-alpha.avif");
        let image = decode(bytes).expect("decode").into_rgba8();
        assert!(image.get_pixel(8, 8)[3] < 4);
        assert!(image.get_pixel(56, 8)[3] > 251);
    }

    #[test]
    fn rotation_and_mirroring_are_applied() {
        // Both were saved from the same pixels, with Exif orientation 6
        // (turn clockwise) and 5 (transpose).
        let rotated = include_bytes!("../../tests/fixtures/quarters-rotated.avif");
        let mut image = decode(rotated).expect("decode");
        assert_eq!((image.width(), image.height()), (48, 64));
        image.apply_orientation(Orientation::Rotate270);
        assert_quarters(&image);

        let transposed = include_bytes!("../../tests/fixtures/quarters-transposed.avif");
        let mut image = decode(transposed).expect("decode");
        assert_eq!((image.width(), image.height()), (48, 64));
        image.apply_orientation(Orientation::Rotate90FlipH);
        assert_quarters(&image);
    }

    #[test]
    fn damaged_files_are_errors() {
        let bytes = include_bytes!("../../tests/fixtures/quarters-alpha.avif");
        for length in 0..bytes.len() {
            assert!(decode(&bytes[..length]).is_err(), "cut at {length}");
        }
        // Nothing to check but that it returns.
        for i in 0..bytes.len() {
            let mut bytes = bytes.to_vec();
            bytes[i] ^= 0xff;
            let _ = decode(&bytes);
        }
    }

    #[test]
    fn a_huge_picture_is_too_large() {
        // An AV1 sequence header: still picture, 16 bits for each side,
        // all of them set.
        let header = [
            0x0a, 9, 0x18, 0x3f, 0xff, 0xff, 0xff, 0xff, 0xc0, 0x00, 0x80,
        ];
        let e = check_size(&header).expect_err("over the limit");
        assert_eq!(Failure::of(&*e), Failure::TooLarge);
    }
}
