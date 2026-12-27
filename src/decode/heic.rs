//! HEIC through the Windows Imaging Component.
//!
//! Windows brings the container code, but the codecs are extensions
//! from Microsoft Store that many PCs have and some lack. ArcThumb
//! doesn't include a decoder of its own because HEVC is patented and
//! the usable decoders are C or copyleft.

use std::error::Error;
use std::sync::OnceLock;

use image::{DynamicImage, RgbaImage};
use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, GUID_WICPixelFormat32bppRGBA, IWICImagingFactory,
    WICBitmapDitherTypeNone, WICBitmapPaletteTypeCustom, WICDecodeMetadataCacheOnDemand,
};
use windows::Win32::Storage::Packaging::Appx::GetPackagesByPackageFamily;
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize,
};
use windows::core::w;

use crate::failure::Failure;
use crate::limits;

/// A 16 x 16 HEIC image, to find out whether this PC can decode one.
const PROBE: &[u8] = include_bytes!("../../assets/probe.heic");

/// The extensions from Microsoft Store that this PC lacks for HEIC.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Missing {
    /// "HEIF Image Extensions", for the container.
    pub heif: bool,
    /// "HEVC Video Extensions", for the image data.
    pub hevc: bool,
}

impl Missing {
    pub const NOTHING: Self = Self {
        heif: false,
        hevc: false,
    };
}

/// What this PC needs before it can decode HEIC images.
pub fn missing() -> Missing {
    match decode_pixels(PROBE) {
        Ok(_) => Missing::NOTHING,
        // Without the first extension, decoding never gets to the second.
        Err(Step::Open(_)) => Missing {
            heif: true,
            hevc: !is_hevc_installed(),
        },
        Err(_) => Missing {
            heif: false,
            hevc: true,
        },
    }
}

/// Does the current user have HEVC Video Extensions? The paid package
/// and the one from PC manufacturers may differ in the last letter.
fn is_hevc_installed() -> bool {
    [
        w!("Microsoft.HEVCVideoExtension_8wekyb3d8bbwe"),
        w!("Microsoft.HEVCVideoExtensions_8wekyb3d8bbwe"),
    ]
    .into_iter()
    .any(|family| {
        let (mut count, mut length) = (0, 0);
        // Without buffers it fails, but still reports the count.
        let _ = unsafe { GetPackagesByPackageFamily(family, &mut count, None, &mut length, None) };
        count > 0
    })
}

/// Could this PC decode HEIC images when this process first asked?
pub fn is_supported() -> bool {
    static SUPPORTED: OnceLock<bool> = OnceLock::new();
    *SUPPORTED.get_or_init(|| decode_pixels(PROBE).is_ok())
}

/// Is this the name of an image that only [`decode`] can handle?
pub fn is_heic_name(name: &str) -> bool {
    let ext = name.rsplit_once('.').map_or("", |(_, ext)| ext);
    ext.eq_ignore_ascii_case("heic") || ext.eq_ignore_ascii_case("heif")
}

pub fn decode(bytes: &[u8]) -> Result<DynamicImage, Box<dyn Error>> {
    match decode_pixels(bytes) {
        Ok(image) => Ok(image.into()),
        Err(Step::Size(w, h)) => {
            Err(Failure::TooLarge.because(format!("HEIC dimensions too large: {w}x{h}")))
        }
        Err(Step::Open(e) | Step::Pixels(e)) if is_supported() => Err(e.into()),
        Err(Step::Open(e) | Step::Pixels(e)) => {
            Err(Failure::NeedsExtension.because(format!("no HEIC codec: {e}")))
        }
    }
}

/// What went wrong, by the step that failed. Without the container
/// extension that is opening the file, and without the codec it is
/// getting the pixels.
enum Step {
    Open(windows::core::Error),
    Size(u32, u32),
    Pixels(windows::core::Error),
}

fn decode_pixels(bytes: &[u8]) -> Result<RgbaImage, Step> {
    let _com = Com::enter();
    unsafe {
        let factory: IWICImagingFactory =
            CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)
                .map_err(Step::Open)?;
        let stream = factory.CreateStream().map_err(Step::Open)?;
        // The stream reads from `bytes`, which outlives it.
        stream.InitializeFromMemory(bytes).map_err(Step::Open)?;
        let frame = factory
            .CreateDecoderFromStream(&stream, std::ptr::null(), WICDecodeMetadataCacheOnDemand)
            .map_err(Step::Open)?
            .GetFrame(0)
            .map_err(Step::Pixels)?;

        let (mut w, mut h) = (0, 0);
        frame.GetSize(&mut w, &mut h).map_err(Step::Pixels)?;
        let size = u64::from(w) * u64::from(h) * 4;
        if w > limits::MAX_IMAGE_DIMENSION
            || h > limits::MAX_IMAGE_DIMENSION
            || size > limits::MAX_IMAGE_ALLOC
        {
            return Err(Step::Size(w, h));
        }

        let converter = factory.CreateFormatConverter().map_err(Step::Pixels)?;
        converter
            .Initialize(
                &frame,
                &GUID_WICPixelFormat32bppRGBA,
                WICBitmapDitherTypeNone,
                None,
                0.0,
                WICBitmapPaletteTypeCustom,
            )
            .map_err(Step::Pixels)?;
        let mut image = RgbaImage::new(w, h);
        converter
            .CopyPixels(std::ptr::null(), w * 4, &mut image)
            .map_err(Step::Pixels)?;
        Ok(image)
    }
}

/// COM for the current thread. Explorer's threads have it already, in
/// whichever mode, and WIC works in both.
struct Com(bool);

impl Com {
    fn enter() -> Self {
        Self(unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_ok())
    }
}

impl Drop for Com {
    fn drop(&mut self) {
        if self.0 {
            unsafe { CoUninitialize() };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::assert_quarters;
    use super::*;

    const QUARTERS: &[u8] = include_bytes!("../../tests/fixtures/quarters.heic");

    /// Whether the codecs are there depends on the PC. Set
    /// `ARCTHUMB_EXPECT_HEIC` where they have to be.
    #[test]
    fn decodes_or_asks_for_the_extension() {
        if std::env::var_os("ARCTHUMB_EXPECT_HEIC").is_some() {
            assert_eq!(missing(), Missing::NOTHING);
            assert!(is_hevc_installed());
        }
        match decode(QUARTERS) {
            Ok(image) => {
                assert_eq!(missing(), Missing::NOTHING);
                assert_eq!((image.width(), image.height()), (64, 48));
                assert_quarters(&image);
            }
            Err(e) => {
                assert_ne!(missing(), Missing::NOTHING);
                assert_eq!(Failure::of(&*e), Failure::NeedsExtension);
            }
        }
    }

    #[test]
    fn damaged_files_are_errors() {
        assert!(decode(&QUARTERS[..QUARTERS.len() / 2]).is_err());
        assert!(decode(b"").is_err());
    }

    #[test]
    fn names_are_matched_by_extension() {
        assert!(is_heic_name("DCIM/IMG_0001.HEIC"));
        assert!(is_heic_name("a.heif"));
        assert!(!is_heic_name("heic"));
        assert!(!is_heic_name("a.heic.jpg"));
    }
}
