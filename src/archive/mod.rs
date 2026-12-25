//! Archive reading: dispatch by detected magic bytes to a format-specific
//! backend, find the first image file and decode it.
//!
//! Supported formats:
//! - **ZIP** (`PK\x03\x04`) — via `zip` crate, direct Read+Seek
//! - **7z**  (`7z\xBC\xAF\x27\x1C`) — via `sevenz-rust2`, direct Read+Seek
//! - **RAR** (`Rar!\x1A\x07\x00` / `Rar!\x1A\x07\x01\x00`) — via `unrar`,
//!   which insists on a file path, so we spool the stream to `%TEMP%`.
//! - **TAR/CBT** (`ustar` at offset 257) — via `tar` crate, Read only
//!   (we use Seek to rewind between listing and extraction passes)
//!
//! "First image" is defined as the alphabetically smallest file whose
//! extension is in `settings::SUPPORTED_IMAGE_EXTS` AND whose bit is
//! set in the user's `enabled_image_exts_mask`.

mod contents;
mod detect;
mod fb2;
mod mobi;
mod rar;
mod sevenz;
mod tar;
mod zip;

pub use contents::Contents;
pub use rar::{Spool, remove_temp_files};

use std::error::Error;
use std::io::{Read, Seek, SeekFrom};
use std::ops::ControlFlow;

use crate::failure::Failure;
#[cfg(test)]
use crate::settings::SUPPORTED_IMAGE_EXTS;
use crate::settings::Settings;
use crate::{alog, limits};

use detect::{Format, detect_format};

/// What kind of archive the cover image was pulled from. Derived from
/// the detected magic bytes, refined by content inspection for ZIP
/// containers (a plain ZIP, an EPUB, and an FB2-in-ZIP all share the
/// `PK` signature but are told apart by their contents).
///
/// Drives the identification overlay: the colour family of the border
/// and the fallback label text. It deliberately does *not* try to
/// recover the on-disk extension (`.cbz` vs `.zip`) — the thumbnail
/// provider only sees a stream, so that distinction is the overlay
/// renderer's job using the file name when it can get one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContentKind {
    Zip,
    SevenZ,
    Rar,
    Tar,
    Epub,
    Fb2,
    Mobi,
}

/// Receives entries by their index in the archive, in the order a single
/// pass reaches them: the bytes, or the error that reading them gave.
/// `Break` ends the pass.
type Deliver<'a> = &'a mut dyn FnMut(usize, Result<Vec<u8>, Box<dyn Error>>) -> ControlFlow<()>;

/// The best image in an archive that could be decoded.
pub struct Decoded<T> {
    pub name: String,
    pub image: T,
    pub kind: ContentKind,
}

/// How a backend hands over its candidates, best first: the entry name
/// and its bytes, or the error that reading them gave. `Break` means
/// no further candidate is wanted.
type Offer<'a> = &'a mut dyn FnMut(&str, Result<Vec<u8>, Box<dyn Error>>) -> ControlFlow<()>;

/// Open an archive stream, pick the first image and decode it.
///
/// If the best candidate can't be read or decoded, the next best one is
/// tried, up to [`limits::MAX_DECODE_ATTEMPTS`] images: one damaged page
/// is no reason to leave the whole archive without a thumbnail. `decode`
/// is a parameter because the thumbnail provider and the preview handler
/// decode at different resolutions.
///
/// The caller supplies the [`Settings`] snapshot that governs
/// image-extension filtering and sort order. This keeps the
/// archive module free of global state — the shell extension
/// obtains settings via [`crate::settings::current()`] and passes them in.
///
/// The [`ContentKind`] lets the thumbnail pipeline draw a format-aware
/// identification overlay. Only the ZIP backend inspects contents to
/// distinguish EPUB / FB2 / plain ZIP; every other format maps 1:1 from
/// its magic.
pub fn decode_first_image<R: Read + Seek, T>(
    reader: R,
    settings: &Settings,
    mut decode: impl FnMut(&str, &[u8]) -> Result<T, Box<dyn Error>>,
) -> Result<Decoded<T>, Box<dyn Error>> {
    let mut found: Option<(String, T)> = None;
    let mut last_error: Option<Box<dyn Error>> = None;
    let mut attempts = 0;

    let outcome = offer_images(reader, settings, &mut |name, bytes| {
        attempts += 1;
        match bytes.and_then(|bytes| decode(name, &bytes)) {
            Ok(image) => {
                found = Some((name.to_string(), image));
                ControlFlow::Break(())
            }
            Err(e) => {
                alog!("  skipping {name}: {e}");
                last_error = Some(e);
                if attempts < limits::MAX_DECODE_ATTEMPTS {
                    ControlFlow::Continue(())
                } else {
                    ControlFlow::Break(())
                }
            }
        }
    });

    let kind = outcome?;
    match found {
        Some((name, image)) => Ok(Decoded { name, image, kind }),
        None => Err(last_error.unwrap_or_else(|| {
            Failure::NoImages.because("archive contains no (small enough) image files")
        })),
    }
}

/// Detect the format and let its backend offer the images it finds.
fn offer_images<R: Read + Seek>(
    mut reader: R,
    settings: &Settings,
    offer: Offer,
) -> Result<ContentKind, Box<dyn Error>> {
    match checked_format(&mut reader)? {
        Format::Zip => zip::zip_offer_images(reader, settings, offer),
        Format::SevenZ => {
            sevenz::sevenz_offer_images(reader, settings, offer).map(|()| ContentKind::SevenZ)
        }
        Format::Rar => rar::rar_offer_images(reader, settings, offer).map(|()| ContentKind::Rar),
        Format::Tar => tar::tar_offer_images(reader, settings, offer).map(|()| ContentKind::Tar),
        Format::Fb2 => fb2::fb2_offer_cover(reader, offer).map(|()| ContentKind::Fb2),
        Format::Mobi => mobi::mobi_offer_cover(reader, offer).map(|()| ContentKind::Mobi),
        Format::Unknown => Err(unrecognised()),
    }
}

/// Drop the images over the per-entry size cap from a list of index, name
/// and size. An error if that leaves none, because "no images" would be
/// the wrong thing to tell the user.
fn small_enough(images: Vec<(usize, String, u64)>) -> Result<Vec<(usize, String)>, Box<dyn Error>> {
    let had_images = !images.is_empty();
    let kept: Vec<_> = images
        .into_iter()
        .filter(|&(_, _, size)| size <= limits::MAX_ENTRY_SIZE)
        .map(|(index, name, _)| (index, name))
        .collect();
    if had_images && kept.is_empty() {
        return Err(Failure::TooLarge.because("every image is over the size limit"));
    }
    Ok(kept)
}

fn unrecognised() -> Box<dyn Error> {
    Failure::Unsupported.because("unrecognised archive format")
}

/// Detect the format of `reader` and check the archive against the size
/// cap for it. Leaves the stream at its start.
fn checked_format<R: Read + Seek>(reader: &mut R) -> Result<Format, Box<dyn Error>> {
    // Detect format first so the size cap can be format-aware: ZIP and 7z
    // are random-access via their footer index, so file size is a poor
    // proxy for memory cost. The other formats keep the tighter 2 GiB cap.
    reader.seek(SeekFrom::Start(0))?;
    let mut magic: Vec<u8> = Vec::with_capacity(512);
    reader.by_ref().take(512).read_to_end(&mut magic)?;
    let format = detect_format(&magic);

    let total = reader.seek(SeekFrom::End(0))?;
    let max_size = max_archive_size_for(format);
    if total > max_size {
        return Err(Failure::TooLarge.because(format!(
            "archive too large ({total} bytes > {max_size} limit)"
        )));
    }
    reader.seek(SeekFrom::Start(0))?;
    Ok(format)
}

/// Size cap that applies to a given detected format. Random-access
/// containers (ZIP, 7z) get the loose `MAX_ARCHIVE_SIZE_INDEXED`
/// because their footer-index design means total file size doesn't
/// drive our memory use; everything else gets `MAX_ARCHIVE_SIZE_SEQUENTIAL`.
fn max_archive_size_for(format: Format) -> u64 {
    match format {
        Format::Zip | Format::SevenZ => limits::MAX_ARCHIVE_SIZE_INDEXED,
        Format::Tar | Format::Rar | Format::Fb2 | Format::Mobi | Format::Unknown => {
            limits::MAX_ARCHIVE_SIZE_SEQUENTIAL
        }
    }
}

/// The first image an archive offers, undecoded. The backend tests use
/// this to check which entry is picked and that its bytes are intact.
#[cfg(test)]
fn read_first_image<R: Read + Seek>(
    reader: R,
    settings: &Settings,
) -> Result<(String, Vec<u8>), Box<dyn Error>> {
    let first = decode_first_image(reader, settings, |_, bytes| Ok(bytes.to_vec()))?;
    Ok((first.name, first.image))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    // ---------------------------------------------------------------
    // detect_format (shared / unknown cases)
    // ---------------------------------------------------------------

    #[test]
    fn detect_unknown_for_random_bytes() {
        assert_eq!(detect_format(b"this is not an archive"), Format::Unknown);
    }

    #[test]
    fn detect_unknown_for_short_input() {
        assert_eq!(detect_format(b""), Format::Unknown);
        assert_eq!(detect_format(b"PK"), Format::Unknown);
    }

    // ---------------------------------------------------------------
    // Settings::accepts_image_ext
    // ---------------------------------------------------------------

    fn settings_with_mask(mask: u32) -> Settings {
        Settings {
            enabled_image_exts_mask: mask,
            ..Settings::default()
        }
    }

    #[test]
    fn image_ext_recognised_lowercase() {
        let s = Settings::default();
        for ext in &[
            "jpg", "jpeg", "png", "gif", "bmp", "tiff", "tif", "webp", "ico",
        ] {
            assert!(s.accepts_image_ext(&format!("foo.{ext}")), "ext={ext}");
        }
    }

    #[test]
    fn image_ext_case_insensitive() {
        let s = Settings::default();
        assert!(s.accepts_image_ext("foo.JPG"));
        assert!(s.accepts_image_ext("foo.PnG"));
        assert!(s.accepts_image_ext("comic/CHAPTER1/01.WEBP"));
    }

    #[test]
    fn image_ext_rejects_non_images() {
        let s = Settings::default();
        assert!(!s.accepts_image_ext("foo.txt"));
        assert!(!s.accepts_image_ext("foo.zip"));
        assert!(!s.accepts_image_ext("README"));
        assert!(!s.accepts_image_ext(""));
    }

    #[test]
    fn image_ext_does_not_match_substring() {
        let s = Settings::default();
        assert!(!s.accepts_image_ext("foopng"));
        assert!(!s.accepts_image_ext("imagejpg"));
    }

    #[test]
    fn mask_disables_specific_extensions() {
        assert!(settings_with_mask(0b1).accepts_image_ext("a.jpg"));
        assert!(!settings_with_mask(0b1).accepts_image_ext("a.png"));
        assert!(!settings_with_mask(0).accepts_image_ext("a.jpg"));
        let png_idx = SUPPORTED_IMAGE_EXTS
            .iter()
            .position(|&e| e == ".png")
            .unwrap();
        let s = settings_with_mask(1u32 << png_idx);
        assert!(s.accepts_image_ext("a.png"));
        assert!(!s.accepts_image_ext("a.jpg"));
    }

    #[test]
    fn every_supported_extension_can_be_solo_enabled() {
        for (i, target_ext) in SUPPORTED_IMAGE_EXTS.iter().enumerate() {
            let s = settings_with_mask(1u32 << i);
            let target_name = format!("foo{target_ext}");
            assert!(
                s.accepts_image_ext(&target_name),
                "{target_ext} should be recognised when its own bit (index {i}) is set"
            );
            for (j, other_ext) in SUPPORTED_IMAGE_EXTS.iter().enumerate() {
                if i == j {
                    continue;
                }
                if other_ext.ends_with(target_ext) || target_ext.ends_with(other_ext) {
                    continue;
                }
                let other_name = format!("bar{other_ext}");
                assert!(
                    !s.accepts_image_ext(&other_name),
                    "{other_ext} must NOT match when only {target_ext} (bit {i}) is set"
                );
            }
        }
    }

    #[test]
    fn every_supported_extension_can_be_solo_disabled() {
        let all = crate::settings::default_enabled_image_exts_mask();
        for (i, target_ext) in SUPPORTED_IMAGE_EXTS.iter().enumerate() {
            let mask = all & !(1u32 << i);
            let s = settings_with_mask(mask);
            let target_name = format!("foo{target_ext}");
            // Skip asymmetric suffix overlaps: disabling `.tif`
            // (index 6) doesn't reject `.tiff` because `.tiff` also
            // ends with `.tif`'s longer cousin — but in our slice
            // `.tiff` comes before `.tif`, so a plain `.tif` file
            // can still match the `.tiff` bit. Assert only when no
            // other bit could "catch" this extension via ends_with.
            let another_matches = SUPPORTED_IMAGE_EXTS
                .iter()
                .enumerate()
                .any(|(j, e)| j != i && (mask & (1u32 << j)) != 0 && target_ext.ends_with(e));
            if another_matches {
                continue;
            }
            assert!(
                !s.accepts_image_ext(&target_name),
                "{target_ext} should be rejected when only its bit (index {i}) is cleared"
            );
        }
        // Sanity: default mask accepts every supported extension.
        let default = Settings::default();
        for ext in SUPPORTED_IMAGE_EXTS {
            let name = format!("foo{ext}");
            assert!(
                default.accepts_image_ext(&name),
                "{ext} should match under the default (all-on) mask"
            );
        }
    }

    #[test]
    fn mask_matches_are_case_insensitive() {
        let s = Settings::default();
        for ext in SUPPORTED_IMAGE_EXTS {
            let upper = format!("FOO{}", ext.to_uppercase());
            assert!(
                s.accepts_image_ext(&upper),
                "uppercase {ext} should still match"
            );
        }
    }

    #[test]
    fn unknown_format_errors_cleanly() {
        let bytes = b"this is plain text, definitely not an archive".to_vec();
        let result = read_first_image(Cursor::new(bytes), &Settings::default());
        assert!(result.is_err());
    }

    // ---------------------------------------------------------------
    // max_archive_size_for: format-aware size cap dispatch.
    // ---------------------------------------------------------------

    #[test]
    fn indexed_formats_get_the_loose_cap() {
        assert_eq!(
            max_archive_size_for(Format::Zip),
            limits::MAX_ARCHIVE_SIZE_INDEXED
        );
        assert_eq!(
            max_archive_size_for(Format::SevenZ),
            limits::MAX_ARCHIVE_SIZE_INDEXED
        );
    }

    #[test]
    fn sequential_formats_get_the_tight_cap() {
        for f in [
            Format::Tar,
            Format::Rar,
            Format::Fb2,
            Format::Mobi,
            Format::Unknown,
        ] {
            assert_eq!(
                max_archive_size_for(f),
                limits::MAX_ARCHIVE_SIZE_SEQUENTIAL,
                "format {f:?} should use the sequential cap"
            );
        }
    }

    // ---------------------------------------------------------------
    // Shared test helpers (used by sub-module tests)
    // ---------------------------------------------------------------

    /// A decoder stand-in that rejects entries whose content is `bad`.
    pub(crate) fn reject_bad(_: &str, bytes: &[u8]) -> Result<Vec<u8>, Box<dyn Error>> {
        if bytes == b"bad" {
            return Err("bad image".into());
        }
        Ok(bytes.to_vec())
    }

    /// What a [`CountingReader`] was asked to do.
    #[derive(Default)]
    pub(crate) struct ReadStats {
        pub calls: std::cell::Cell<u64>,
        pub bytes: std::cell::Cell<u64>,
    }

    /// In-memory reader that counts its calls (reads and seeks) and the
    /// bytes read. Explorer's `IStream` can sit behind a cross-process
    /// call or a network share, so the backends must not be chatty.
    pub(crate) struct CountingReader {
        inner: Cursor<Vec<u8>>,
        stats: std::rc::Rc<ReadStats>,
    }

    impl CountingReader {
        pub(crate) fn new(inner: Cursor<Vec<u8>>) -> (Self, std::rc::Rc<ReadStats>) {
            let stats = std::rc::Rc::new(ReadStats::default());
            let reader = Self {
                inner,
                stats: stats.clone(),
            };
            (reader, stats)
        }
    }

    impl Read for CountingReader {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            let n = self.inner.read(buf)?;
            self.stats.calls.set(self.stats.calls.get() + 1);
            self.stats.bytes.set(self.stats.bytes.get() + n as u64);
            Ok(n)
        }
    }

    impl Seek for CountingReader {
        fn seek(&mut self, pos: SeekFrom) -> std::io::Result<u64> {
            self.stats.calls.set(self.stats.calls.get() + 1);
            self.inner.seek(pos)
        }
    }

    /// Build a tiny PNG via the `image` crate so the fixtures
    /// contain plausible image bytes.
    pub(crate) fn make_tiny_png() -> Vec<u8> {
        use image::{DynamicImage, ImageBuffer, ImageFormat, Rgba};
        let img: ImageBuffer<Rgba<u8>, Vec<u8>> =
            ImageBuffer::from_fn(2, 2, |_, _| Rgba([0, 128, 255, 255]));
        let mut out = Vec::new();
        DynamicImage::ImageRgba8(img)
            .write_to(&mut Cursor::new(&mut out), ImageFormat::Png)
            .unwrap();
        out
    }

    /// Build a minimal valid FB2 document containing a single
    /// base64-encoded image binary referenced by the coverpage.
    pub(crate) fn build_fb2(cover_id: &str, png_bytes: &[u8]) -> Vec<u8> {
        use base64::Engine;
        use base64::engine::general_purpose::STANDARD as B64;
        let b64 = B64.encode(png_bytes);
        format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
<FictionBook xmlns=\"http://www.gribuser.ru/xml/fictionbook/2.0\" \
xmlns:l=\"http://www.w3.org/1999/xlink\">\n\
  <description>\n\
    <title-info>\n\
      <coverpage>\n\
        <image l:href=\"#{cover_id}\"/>\n\
      </coverpage>\n\
    </title-info>\n\
  </description>\n\
  <body><section><p>book text</p></section></body>\n\
  <binary id=\"{cover_id}\" content-type=\"image/png\">{b64}</binary>\n\
</FictionBook>"
        )
        .into_bytes()
    }

    // ---------------------------------------------------------------
    // Failure: what the preview pane tells the user
    // ---------------------------------------------------------------

    /// What the cover search makes of `bytes`.
    fn failure_of(bytes: &[u8]) -> Failure {
        match decode_first_image(Cursor::new(bytes), &Settings::default(), reject_bad) {
            Ok(found) => panic!("found {}", found.name),
            Err(e) => Failure::of(&*e),
        }
    }

    #[test]
    fn encrypted_archives_are_recognised() {
        for (name, bytes) in [
            (
                "zip",
                &include_bytes!("../../tests/fixtures/locked.zip")[..],
            ),
            (
                "AES zip",
                include_bytes!("../../tests/fixtures/locked-aes.zip"),
            ),
            ("7z", include_bytes!("../../tests/fixtures/locked.7z")),
            (
                "7z with encrypted names",
                include_bytes!("../../tests/fixtures/locked-names.7z"),
            ),
            ("rar", include_bytes!("../../tests/fixtures/locked.rar")),
            (
                "rar with encrypted names",
                include_bytes!("../../tests/fixtures/locked-names.rar"),
            ),
        ] {
            assert_eq!(failure_of(bytes), Failure::Password, "{name}");
        }
    }

    #[test]
    fn unsupported_formats_are_recognised() {
        for (name, bytes) in [
            (
                "PPMd 7z",
                &include_bytes!("../../tests/fixtures/ppmd.7z")[..],
            ),
            ("LZMA zip", include_bytes!("../../tests/fixtures/lzma.zip")),
            ("not an archive", b"plain text"),
        ] {
            assert_eq!(failure_of(bytes), Failure::Unsupported, "{name}");
        }
    }

    #[test]
    fn archives_without_images_are_told_from_damaged_ones() {
        let rar = rar::tests::build_rar4(&[("notes.txt", b"text")]);
        assert_eq!(failure_of(&rar), Failure::NoImages);
        let rar = rar::tests::build_rar4(&[("1.png", b"bad")]);
        assert_eq!(failure_of(&rar), Failure::Unreadable);
        assert_eq!(failure_of(b"PK\x03\x04 cut off"), Failure::Unreadable);
        assert_eq!(failure_of(b"<FictionBook></FictionBook>"), Failure::NoCover);
    }

    #[test]
    fn archives_with_only_oversized_images_are_too_large() {
        let image = |size| (0, "1.png".to_string(), size);
        let too_large = small_enough(vec![image(limits::MAX_ENTRY_SIZE + 1)]).unwrap_err();
        assert_eq!(Failure::of(&*too_large), Failure::TooLarge);
        let mixed = small_enough(vec![image(limits::MAX_ENTRY_SIZE + 1), image(1)]);
        assert_eq!(mixed.unwrap().len(), 1);
        assert!(small_enough(Vec::new()).unwrap().is_empty());
    }
}
