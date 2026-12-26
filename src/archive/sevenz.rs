//! 7z backend — via `sevenz-rust2`, direct Read+Seek.
//!
//! `sevenz-rust2` is the maintained fork of the original `sevenz-rust`
//! crate (same Apache-2.0 license). We only pull the decoder:
//! `default-features = false` drops the encoder, AES and the
//! path-based convenience helpers, none of which the DLL needs.

use std::collections::BTreeMap;
use std::error::Error;
use std::io::{Read, Seek, SeekFrom};
use std::ops::ControlFlow;

use sevenz_rust2::{Archive, BlockDecoder, Password};

use super::{Deliver, Offer, small_enough};
use crate::failure::Failure;
use crate::limits;
use crate::settings::Settings;

/// Read the metadata of the 7z archive in `reader`.
pub(super) fn open<R: Read + Seek>(reader: &mut R) -> Result<Archive, Box<dyn Error>> {
    let size = reader.seek(SeekFrom::End(0))?;
    reader.seek(SeekFrom::Start(0))?;
    check_start_header(reader, size)?;
    reader.seek(SeekFrom::Start(0))?;

    // Encrypted archives are unsupported (README), so the password is
    // always empty. `Archive::read` seeks to the end itself to learn
    // the file size, so there is no size argument any more.
    let mut archive = Archive::read(reader, &Password::empty())?;

    let entry_count = archive.files.len();
    if entry_count > limits::MAX_ARCHIVE_ENTRIES {
        return Err(Failure::TooLarge.because(format!(
            "archive has too many entries ({entry_count} > {} limit)",
            limits::MAX_ARCHIVE_ENTRIES
        )));
    }
    move_empty_entries_to_the_end(&mut archive);
    Ok(archive)
}

/// Put the entries without data (folders, empty files) behind all others.
///
/// `BlockDecoder` takes the files of a block to be consecutive. Some
/// programs, such as py7zr, list folders between them. Each folder would
/// then cost the block its last file.
fn move_empty_entries_to_the_end(archive: &mut Archive) {
    let files = std::mem::take(&mut archive.files);
    let map = &mut archive.stream_map;
    for first in &mut map.block_first_file_index {
        *first = files[..*first].iter().filter(|f| f.has_stream()).count();
    }
    let blocks = std::mem::take(&mut map.file_block_index);
    let (with_data, empty): (Vec<_>, Vec<_>) = files
        .into_iter()
        .zip(blocks)
        .partition(|(file, _)| file.has_stream());
    for (file, block) in with_data {
        archive.files.push(file);
        map.file_block_index.push(block);
    }
    for (file, _) in empty {
        archive.files.push(file);
        map.file_block_index.push(None);
    }
}

/// Index and name of every image entry within the size cap.
///
/// The 7z metadata lives in the footer, which `Archive::read` has already
/// parsed, so this reads no compressed data. Images are extracted by
/// index and not by name, because names need not be unique.
pub(super) fn list_images(
    archive: &Archive,
    settings: &Settings,
) -> Result<Vec<(usize, String)>, Box<dyn Error>> {
    let images = archive
        .files
        .iter()
        .enumerate()
        .filter(|(_, f)| !f.is_directory() && settings.accepts_image_ext(f.name()))
        .map(|(i, f)| (i, f.name().to_string(), f.size()))
        .collect();
    small_enough(images)
}

pub(super) fn sevenz_offer_images<R: Read + Seek>(
    mut reader: R,
    settings: &Settings,
    offer: Offer,
) -> Result<(), Box<dyn Error>> {
    let archive = open(&mut reader)?;
    let candidates = list_images(&archive, settings)?;
    for (index, name) in settings.rank_images(candidates) {
        if offer(&name, read_entry(&mut reader, &archive, index)).is_break() {
            break;
        }
    }
    Ok(())
}

/// Extract the entry at `target_index`.
fn read_entry<R: Read + Seek>(
    reader: &mut R,
    archive: &Archive,
    target_index: usize,
) -> Result<Vec<u8>, Box<dyn Error>> {
    let mut captured = None;
    read_entries(
        reader,
        archive,
        &|index| index == target_index,
        &mut |_, bytes| {
            captured = Some(bytes);
            ControlFlow::Break(())
        },
    )?;
    captured.unwrap_or_else(|| Err("7z entry found in metadata but not in stream".into()))
}

/// Extract the entries whose index is `wanted`, in archive order, until
/// `deliver` breaks.
///
/// Opens only the blocks that hold a wanted entry. Entries sharing a
/// block come out of one decompression stream in order, and sevenz-rust2
/// does not skip the ones the callback leaves unread, so everything in
/// front of a wanted one has to be drained or its reader starts at the
/// wrong offset.
///
/// A block that can't be decoded doesn't keep the others from being
/// tried; the first such error is returned at the end.
pub(super) fn read_entries<R: Read + Seek>(
    reader: &mut R,
    archive: &Archive,
    wanted: &dyn Fn(usize) -> bool,
    deliver: Deliver,
) -> Result<(), Box<dyn Error>> {
    // One decoder thread. Multi-threading only kicks in for LZMA2
    // streams encoded with MT support, and inside Explorer a thread
    // pool per thumbnail is not worth it for a single entry.
    const DECODE_THREADS: u32 = 1;

    // How many wanted entries each block holds. Entries without data
    // (empty files) belong to no block.
    let mut blocks: BTreeMap<usize, usize> = BTreeMap::new();
    for (index, block) in archive.stream_map.file_block_index.iter().enumerate() {
        if let Some(block) = block
            && wanted(index)
        {
            *blocks.entry(*block).or_default() += 1;
        }
    }

    let mut first_error: Option<Box<dyn Error>> = None;
    let mut stopped = false;
    for (block_index, mut left) in blocks {
        let mut file_index = archive.stream_map.block_first_file_index[block_index];
        let mut skipped: u64 = 0;
        let outcome = BlockDecoder::new(
            DECODE_THREADS,
            block_index,
            archive,
            &Password::empty(),
            reader,
        )
        .for_each_entries(&mut |entry, r| {
            let current = file_index;
            file_index += 1;
            if wanted(current) {
                let bytes = limits::read_capped(r, entry.size(), limits::MAX_ENTRY_SIZE)?;
                left -= 1;
                stopped = deliver(current, Ok(bytes)).is_break();
                return Ok(!stopped && left > 0);
            }
            skipped = skipped.saturating_add(entry.size());
            if skipped > limits::MAX_SOLID_SKIP {
                let e = Failure::TooLarge
                    .because("too much data ahead of the image in a solid 7z block");
                return Err(std::io::Error::other(e).into());
            }
            std::io::copy(r, &mut std::io::sink())?;
            Ok(true)
        });
        if stopped {
            return Ok(());
        }
        if let Err(e) = outcome {
            first_error.get_or_insert(e.into());
        }
    }
    first_error.map_or(Ok(()), Err)
}

/// Reject a signature header whose "next header" lies outside the file
/// or is implausibly large. `Archive::read` allocates the declared size
/// before reading it, so this has to happen first.
fn check_start_header<R: Read>(reader: &mut R, file_size: u64) -> Result<(), Box<dyn Error>> {
    const SIGNATURE_HEADER_SIZE: u64 = 32;

    let mut head = [0u8; SIGNATURE_HEADER_SIZE as usize];
    reader.read_exact(&mut head)?;
    let offset = u64::from_le_bytes(head[12..20].try_into().unwrap());
    let header_size = u64::from_le_bytes(head[20..28].try_into().unwrap());

    if header_size > limits::MAX_SEVENZ_HEADER_SIZE {
        return Err(Failure::TooLarge.because(format!("7z header too large ({header_size} bytes)")));
    }
    let end = SIGNATURE_HEADER_SIZE
        .checked_add(offset)
        .and_then(|n| n.checked_add(header_size));
    if end.is_none_or(|end| end > file_size) {
        return Err("7z header lies outside the file".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::super::read_first_image;
    use super::super::tests::make_tiny_png;
    use crate::settings::Settings;
    use std::io::Cursor;

    #[test]
    fn detect_sevenz() {
        assert_eq!(
            super::super::detect_format(b"7z\xBC\xAF\x27\x1Crest"),
            super::super::Format::SevenZ
        );
    }

    fn build_7z(entries: &[(&str, &[u8])]) -> Cursor<Vec<u8>> {
        use sevenz_rust2::{ArchiveEntry, ArchiveWriter};
        let mut buf = Vec::new();
        {
            let mut sz = ArchiveWriter::new(Cursor::new(&mut buf)).unwrap();
            for (name, body) in entries {
                sz.push_archive_entry(ArchiveEntry::new_file(name), Some(Cursor::new(*body)))
                    .unwrap();
            }
            sz.finish().unwrap();
        }
        Cursor::new(buf)
    }

    #[test]
    fn sevenz_picks_first_image_natural_order() {
        let png = make_tiny_png();
        let sz = build_7z(&[
            ("page10.png", &png),
            ("page2.png", &png),
            ("page1.png", &png),
            ("notes.txt", b"text"),
        ]);
        let (name, bytes) =
            read_first_image(sz, &Settings::default()).expect("7z read_first_image");
        assert_eq!(name, "page1.png");
        // Round-trip the bytes through the decoder to prove they
        // survived the 7z compression cycle intact.
        let img = crate::decode::decode_with_limits(&name, &bytes).expect("decode 7z entry");
        assert_eq!(img.width(), 2);
        assert_eq!(img.height(), 2);
    }

    #[test]
    fn sevenz_picks_cover_over_sort() {
        let png = make_tiny_png();
        let sz = build_7z(&[("aaa.jpg", &png), ("cover.jpg", &png), ("zzz.jpg", &png)]);
        let (name, _) = read_first_image(sz, &Settings::default()).expect("7z read_first_image");
        assert_eq!(name, "cover.jpg");
    }

    /// Like `build_7z`, but packs every entry into one solid block, the
    /// way 7-Zip does by default.
    fn build_solid_7z(entries: &[(&str, &[u8])]) -> Cursor<Vec<u8>> {
        use sevenz_rust2::{ArchiveEntry, ArchiveWriter, SourceReader};
        let mut buf = Vec::new();
        {
            let mut sz = ArchiveWriter::new(Cursor::new(&mut buf)).unwrap();
            let headers = entries
                .iter()
                .map(|(name, _)| ArchiveEntry::new_file(name))
                .collect();
            let bodies: Vec<SourceReader<Cursor<&[u8]>>> = entries
                .iter()
                .map(|(_, body)| SourceReader::new(Cursor::new(*body)))
                .collect();
            sz.push_archive_entries(headers, bodies).unwrap();
            sz.finish().unwrap();
        }
        Cursor::new(buf)
    }

    #[test]
    fn sevenz_solid_block_returns_the_target_not_the_first_entry() {
        let sz = build_solid_7z(&[
            ("notes.txt", b"not an image, sits first in the block"),
            ("page2.png", b"bytes of page two"),
            ("page1.png", b"bytes of page one"),
            ("cover.png", b"bytes of the cover"),
        ]);
        let (name, bytes) =
            read_first_image(sz, &Settings::default()).expect("solid 7z read_first_image");
        assert_eq!(name, "cover.png");
        assert_eq!(bytes, b"bytes of the cover");
    }

    #[test]
    fn sevenz_reads_every_image_when_folders_are_listed_in_between() {
        let mut reader =
            Cursor::new(&include_bytes!("../../tests/fixtures/folders-between.7z")[..]);
        let archive = super::open(&mut reader).expect("open");
        let mut images = super::list_images(&archive, &Settings::default()).expect("list");
        images.sort_by(|a, b| a.1.cmp(&b.1));
        let names: Vec<&str> = images.iter().map(|(_, name)| name.as_str()).collect();
        assert_eq!(
            names,
            [
                "book/ch1/1.png",
                "book/ch1/2.png",
                "book/ch2/1.png",
                "book/ch2/2.png",
                "book/ch3/1.png",
                "book/ch3/2.png",
            ]
        );
        for (index, name) in images {
            // Every page has its own colour: the chapter in red, the page
            // in green.
            let digit = |at: usize| name.as_bytes()[at] - b'0';
            let expected = [digit(7) * 80, digit(9) * 100, 0, 255];
            let bytes = super::read_entry(&mut reader, &archive, index).expect(&name);
            let image = crate::decode::decode_with_limits(&name, &bytes).expect(&name);
            assert_eq!(image.to_rgba8().get_pixel(0, 0).0, expected, "{name}");
        }
    }

    #[test]
    fn sevenz_duplicate_names_extract_the_picked_entry() {
        // The first `a.png` is over the per-entry cap only in spirit: we
        // can't afford a 500 MiB fixture, so check the index match by
        // content instead. Natural sort is stable, so the first one wins.
        let sz = build_solid_7z(&[("a.png", b"first"), ("a.png", b"second")]);
        let (_, bytes) = read_first_image(sz, &Settings::default()).expect("7z read_first_image");
        assert_eq!(bytes, b"first");
    }

    #[test]
    fn sevenz_falls_back_to_the_next_image_when_one_does_not_decode() {
        use super::super::{decode_first_image, tests::reject_bad};
        // The next best image sits in front of the bad one, so the block
        // has to be opened from its start again.
        let sz = build_solid_7z(&[("2.png", b"good"), ("1.png", b"bad")]);
        let e = decode_first_image(sz, &Settings::default(), reject_bad).expect("7z read");
        assert_eq!(
            (e.name.as_str(), e.image.as_slice()),
            ("2.png", b"good".as_slice())
        );
    }

    #[test]
    fn sevenz_oversized_header_claim_is_rejected() {
        // Signature header only, declaring a 100 GiB metadata header.
        let mut head = Vec::new();
        head.extend_from_slice(b"7z\xBC\xAF\x27\x1C\x00\x04");
        head.extend_from_slice(&[0u8; 4]); // start header CRC
        head.extend_from_slice(&0u64.to_le_bytes()); // next header offset
        head.extend_from_slice(&(100u64 << 30).to_le_bytes()); // next header size
        head.extend_from_slice(&[0u8; 4]); // next header CRC
        assert_eq!(head.len(), 32);
        assert!(read_first_image(Cursor::new(head), &Settings::default()).is_err());
    }

    #[test]
    fn sevenz_header_past_end_of_file_is_rejected() {
        let mut head = Vec::new();
        head.extend_from_slice(b"7z\xBC\xAF\x27\x1C\x00\x04");
        head.extend_from_slice(&[0u8; 4]);
        head.extend_from_slice(&0u64.to_le_bytes());
        head.extend_from_slice(&(1u64 << 20).to_le_bytes()); // 1 MiB, file has 32 bytes
        head.extend_from_slice(&[0u8; 4]);
        assert!(read_first_image(Cursor::new(head), &Settings::default()).is_err());
    }

    #[test]
    fn sevenz_with_no_images_errors() {
        let sz = build_7z(&[("readme.txt", b"hello"), ("notes.md", b"# md")]);
        assert!(read_first_image(sz, &Settings::default()).is_err());
    }

    // ---------------------------------------------------------------
    // end-to-end: image-extension mask gating
    // ---------------------------------------------------------------

    #[test]
    fn sevenz_mask_excludes_disabled_image_extension() {
        use crate::settings::{SUPPORTED_IMAGE_EXTS, Settings, default_enabled_image_exts_mask};

        let png = make_tiny_png();
        let jpg_idx = SUPPORTED_IMAGE_EXTS
            .iter()
            .position(|&e| e == ".jpg")
            .unwrap();
        let sz = build_7z(&[("a.jpg", &png), ("b.png", &png)]);
        let settings = Settings {
            enabled_image_exts_mask: !(1u32 << jpg_idx) & default_enabled_image_exts_mask(),
            cover_mode: crate::settings::CoverMode::Ignore,
            ..Settings::default()
        };
        let (name, _) = read_first_image(sz, &settings).expect("mask excludes jpg");
        assert_eq!(name, "b.png");
    }

    #[test]
    fn sevenz_mask_of_zero_rejects_all_images() {
        use crate::settings::Settings;

        let png = make_tiny_png();
        let sz = build_7z(&[("only.png", &png)]);
        let settings = Settings {
            enabled_image_exts_mask: 0,
            ..Settings::default()
        };
        assert!(read_first_image(sz, &settings).is_err());
    }

    #[test]
    fn sevenz_every_supported_extension_round_trips_when_enabled_alone() {
        use crate::settings::{SUPPORTED_IMAGE_EXTS, Settings};

        let png = make_tiny_png();
        for (i, ext) in SUPPORTED_IMAGE_EXTS.iter().enumerate() {
            let entry = format!("file{ext}");
            let sz = build_7z(&[(&entry, &png)]);
            let settings = Settings {
                enabled_image_exts_mask: 1u32 << i,
                cover_mode: crate::settings::CoverMode::Ignore,
                ..Settings::default()
            };
            let (name, _) = read_first_image(sz, &settings)
                .unwrap_or_else(|e| panic!("7z ext {ext} solo-enabled failed: {e}"));
            assert_eq!(name, entry);
        }
    }

    // ---------------------------------------------------------------
    // Entry-count cap.
    //
    // The actual production threshold (`MAX_ARCHIVE_ENTRIES = 100_000`)
    // would push 7z compression-per-entry past a reasonable unit-test
    // budget. We assert here only that a normal-sized archive still
    // works — the cap check itself is verified end-to-end in zip.rs,
    // and the check site in sevenz.rs is one straight-line comparison.
    // ---------------------------------------------------------------

    #[test]
    fn sevenz_under_entry_cap_still_works() {
        let png = make_tiny_png();
        let sz = build_7z(&[("a.png", &png), ("b.png", &png), ("c.png", &png)]);
        let (name, _) = read_first_image(sz, &Settings::default()).expect("small 7z should pass");
        assert!(name.ends_with(".png"));
    }
}
