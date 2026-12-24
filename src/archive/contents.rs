//! Every image of an archive, for the preview pane's list.
//!
//! The thumbnail only needs the best image and goes through
//! [`super::decode_first_image`]. The preview pane lists all of them, so
//! it needs to know how many there are before any is read, and then has
//! to read them without starting over for each one.

use std::collections::HashMap;
use std::error::Error;
use std::io::{BufReader, Read, Seek};
use std::ops::ControlFlow;

use super::detect::Format;
use super::{checked_format, rar, sevenz, tar, zip};
use crate::settings::Settings;

/// Receives images as they are read: the position in
/// [`Contents::names`] order, the entry name, and the bytes or the error
/// that reading them gave. `Break` stops the reading.
pub type Visit<'a> =
    &'a mut dyn FnMut(usize, &str, Result<Vec<u8>, Box<dyn Error>>) -> ControlFlow<()>;

/// The images of one archive, best first (see [`Settings::rank_images`]).
pub struct Contents<R: Read + Seek> {
    source: Source<R>,
    /// Backend-specific entry index and name.
    entries: Vec<(usize, String)>,
}

enum Source<R: Read + Seek> {
    Zip(Box<::zip::ZipArchive<BufReader<R>>>),
    SevenZ(R, Box<sevenz_rust2::Archive>),
    Tar(R),
    Rar(rar::Spool),
}

impl<R: Read + Seek> Contents<R> {
    /// List the images in `reader`. `None` for an ebook: what matters
    /// there is the cover, not the illustrations.
    pub fn open(mut reader: R, settings: &Settings) -> Result<Option<Self>, Box<dyn Error>> {
        let format = checked_format(&mut reader)?;
        let (source, entries) = match format {
            Format::Zip => {
                let mut archive = zip::open(reader)?;
                if zip::is_ebook(&mut archive) {
                    return Ok(None);
                }
                let entries = zip::list_images(&archive, settings);
                (Source::Zip(Box::new(archive)), entries)
            }
            Format::SevenZ => {
                let archive = sevenz::open(&mut reader)?;
                let entries = sevenz::list_images(&archive, settings);
                (Source::SevenZ(reader, Box::new(archive)), entries)
            }
            Format::Tar => {
                let entries = tar::list_images(&mut reader, settings)?;
                (Source::Tar(reader), entries)
            }
            Format::Rar => return Self::from_spool(rar::Spool::new(reader)?, settings).map(Some),
            Format::Fb2 | Format::Mobi => return Ok(None),
            Format::Unknown => return Err("unrecognised archive format".into()),
        };
        Ok(Some(Self {
            source,
            entries: settings.rank_images(entries),
        }))
    }

    /// List the images of a RAR archive that is already on disk.
    pub fn from_spool(spool: rar::Spool, settings: &Settings) -> Result<Self, Box<dyn Error>> {
        let entries = settings.rank_images(rar::list_images(&spool, settings)?);
        Ok(Self {
            source: Source::Rar(spool),
            entries,
        })
    }

    /// The on-disk copy of a RAR archive, so that listing it again
    /// elsewhere doesn't have to copy it again. `None` for the formats
    /// that are read straight from the stream.
    pub fn into_spool(self) -> Option<rar::Spool> {
        match self.source {
            Source::Rar(spool) => Some(spool),
            _ => None,
        }
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Can any image be read without going through the ones before it?
    /// If not, [`Self::visit`] is best left to run to its end.
    pub fn is_random_access(&self) -> bool {
        matches!(self.source, Source::Zip(_))
    }

    /// Read the images at the positions `wanted`. A ZIP delivers them in
    /// the order asked for, the other formats in whatever order takes a
    /// single pass over the archive.
    ///
    /// Returns early when `visit` breaks. A damaged archive can also end
    /// the pass before every image was delivered.
    pub fn visit(&mut self, wanted: &[usize], visit: Visit) -> Result<(), Box<dyn Error>> {
        let entries = &self.entries;
        if let Source::Zip(archive) = &mut self.source {
            for &position in wanted {
                let (index, name) = &entries[position];
                if visit(position, name, zip::read_entry(archive, *index)).is_break() {
                    break;
                }
            }
            return Ok(());
        }

        let positions: HashMap<usize, usize> = wanted
            .iter()
            .map(|&position| (entries[position].0, position))
            .collect();
        let is_wanted = |index: usize| positions.contains_key(&index);
        let mut left = positions.len();
        if left == 0 {
            return Ok(());
        }
        let mut deliver = |index: usize, bytes: Result<Vec<u8>, Box<dyn Error>>| {
            let position = positions[&index];
            left -= 1;
            if visit(position, &entries[position].1, bytes).is_break() || left == 0 {
                ControlFlow::Break(())
            } else {
                ControlFlow::Continue(())
            }
        };
        match &mut self.source {
            Source::Zip(_) => Ok(()), // handled above
            Source::SevenZ(reader, archive) => {
                sevenz::read_entries(reader, archive, &is_wanted, &mut deliver)
            }
            Source::Tar(reader) => tar::read_entries(reader, &is_wanted, &mut deliver),
            Source::Rar(spool) => rar::read_entries(spool, &is_wanted, &mut deliver),
        }
    }

    /// Read the image at `position`, with its name.
    pub fn read(&mut self, position: usize) -> Result<(String, Vec<u8>), Box<dyn Error>> {
        let mut found = None;
        self.visit(&[position], &mut |_, name, bytes| {
            found = Some(bytes.map(|bytes| (name.to_string(), bytes)));
            ControlFlow::Break(())
        })?;
        found.unwrap_or_else(|| Err("image not found in the archive".into()))
    }
}

#[cfg(test)]
mod tests {
    use super::super::rar::tests::build_rar4;
    use super::super::tests::build_fb2;
    use super::*;
    use std::io::{Cursor, Write};

    type Entry<'a> = (&'a str, &'a [u8]);

    fn zip_of(entries: &[Entry]) -> Vec<u8> {
        let mut writer = ::zip::ZipWriter::new(Cursor::new(Vec::new()));
        let options = ::zip::write::SimpleFileOptions::default();
        for (name, data) in entries {
            writer.start_file(*name, options).unwrap();
            writer.write_all(data).unwrap();
        }
        writer.finish().unwrap().into_inner()
    }

    fn tar_of(entries: &[Entry]) -> Vec<u8> {
        let mut builder = ::tar::Builder::new(Vec::new());
        for (name, data) in entries {
            let mut header = ::tar::Header::new_gnu();
            header.set_size(data.len() as u64);
            header.set_mode(0o644);
            header.set_cksum();
            builder.append_data(&mut header, name, *data).unwrap();
        }
        builder.into_inner().unwrap()
    }

    fn sevenz_of(entries: &[Entry], solid: bool) -> Vec<u8> {
        use sevenz_rust2::{ArchiveEntry, ArchiveWriter, SourceReader};
        let mut writer = ArchiveWriter::new(Cursor::new(Vec::new())).unwrap();
        let files = entries.iter().map(|(name, _)| ArchiveEntry::new_file(name));
        if solid {
            let data = entries
                .iter()
                .map(|(_, data)| SourceReader::from(*data))
                .collect();
            writer.push_archive_entries(files.collect(), data).unwrap();
        } else {
            for (file, (_, data)) in files.zip(entries) {
                writer.push_archive_entry(file, Some(*data)).unwrap();
            }
        }
        writer.finish().unwrap().into_inner()
    }

    /// The same entries in every container.
    fn every_format(entries: &[Entry]) -> [(&'static str, Vec<u8>); 5] {
        [
            ("zip", zip_of(entries)),
            ("tar", tar_of(entries)),
            ("solid 7z", sevenz_of(entries, true)),
            ("7z", sevenz_of(entries, false)),
            ("rar", build_rar4(entries)),
        ]
    }

    fn open(bytes: Vec<u8>) -> Contents<Cursor<Vec<u8>>> {
        Contents::open(Cursor::new(bytes), &Settings::default())
            .expect("open")
            .expect("not an ebook")
    }

    const ENTRIES: &[Entry] = &[
        ("p10.png", b"ten"),
        ("notes.txt", b"text"),
        ("p2.png", b"two"),
        ("cover.png", b"cover"),
        ("p1.png", b"one"),
    ];

    #[test]
    fn lists_images_in_display_order() {
        for (format, bytes) in every_format(ENTRIES) {
            let contents = open(bytes);
            let names: Vec<_> = contents.entries.iter().map(|(_, n)| n.as_str()).collect();
            assert_eq!(
                names,
                ["cover.png", "p1.png", "p2.png", "p10.png"],
                "{format}"
            );
        }
    }

    #[test]
    fn visit_delivers_each_wanted_image_once() {
        for (format, bytes) in every_format(ENTRIES) {
            let mut contents = open(bytes);
            let mut seen = Vec::new();
            contents
                .visit(&[3, 0, 1], &mut |position, name, bytes| {
                    seen.push((position, name.to_string(), bytes.unwrap()));
                    ControlFlow::Continue(())
                })
                .unwrap();
            if contents.is_random_access() {
                let order: Vec<_> = seen.iter().map(|s| s.0).collect();
                assert_eq!(order, [3, 0, 1], "{format}: order asked for");
            }
            seen.sort();
            let expected = [
                (0, "cover.png".to_string(), b"cover".to_vec()),
                (1, "p1.png".to_string(), b"one".to_vec()),
                (3, "p10.png".to_string(), b"ten".to_vec()),
            ];
            assert_eq!(seen, expected, "{format}");
        }
    }

    #[test]
    fn visit_stops_on_break_and_can_be_resumed() {
        for (format, bytes) in every_format(ENTRIES) {
            let mut contents = open(bytes);
            let mut left = vec![0, 1, 2, 3];
            let mut calls = 0;
            while !left.is_empty() {
                calls += 1;
                assert!(calls <= 4, "{format}: no progress");
                let wanted = left.clone();
                contents
                    .visit(&wanted, &mut |position, _, bytes| {
                        assert!(bytes.is_ok(), "{format}");
                        left.retain(|&p| p != position);
                        ControlFlow::Break(())
                    })
                    .unwrap();
            }
            assert_eq!(calls, 4, "{format}: one image per call");
            // Going back to an earlier one works too.
            assert_eq!(contents.read(2).unwrap().1, b"two", "{format}");
            assert_eq!(contents.read(0).unwrap().1, b"cover", "{format}");
        }
    }

    #[test]
    fn a_rar_can_be_listed_again_from_its_copy() {
        let spool = open(build_rar4(ENTRIES)).into_spool().expect("spool");
        let mut contents = Contents::<Cursor<Vec<u8>>>::from_spool(spool, &Settings::default())
            .expect("from_spool");
        assert_eq!(contents.len(), 4);
        assert_eq!(contents.read(1).unwrap(), ("p1.png".into(), b"one".into()));
        assert!(open(zip_of(ENTRIES)).into_spool().is_none());
    }

    #[test]
    fn a_damaged_zip_entry_does_not_stop_the_others() {
        let mut bytes = zip_of(&[("1.png", b"first image"), ("2.png", b"second image")]);
        // Break the second entry's local header signature.
        let signature = b"PK\x03\x04";
        let second = bytes.windows(4).rposition(|w| w == signature).unwrap();
        bytes[second] = 0;
        let mut contents = open(bytes);
        let mut ok = Vec::new();
        contents
            .visit(&[1, 0], &mut |position, _, bytes| {
                ok.push((position, bytes.is_ok()));
                ControlFlow::Continue(())
            })
            .unwrap();
        assert_eq!(ok, [(1, false), (0, true)]);
    }

    #[test]
    fn ebooks_are_left_to_their_cover() {
        let png = super::super::tests::make_tiny_png();
        let epub = zip_of(&[("mimetype", b"application/epub+zip"), ("a.png", &png)]);
        let fb2 = build_fb2("c.png", &png);
        let fb2_zip = zip_of(&[("book.fb2", &fb2), ("a.png", &png)]);
        for (what, bytes) in [("epub", epub), ("fb2", fb2), ("fb2.zip", fb2_zip)] {
            let contents = Contents::open(Cursor::new(bytes), &Settings::default());
            assert!(contents.expect(what).is_none(), "{what}");
        }
    }

    #[test]
    fn unknown_formats_are_an_error() {
        let junk = Cursor::new(b"not an archive".to_vec());
        assert!(Contents::open(junk, &Settings::default()).is_err());
    }
}
