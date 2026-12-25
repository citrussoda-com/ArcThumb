//! RAR backend — spools the stream to a temp file because the unrar C
//! library only accepts file paths.

use std::error::Error;
use std::ffi::c_void;
use std::fs::File;
use std::io::{Read, Write};
use std::ops::ControlFlow;
use std::path::{Path, PathBuf};
use std::sync::Once;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime};

use unrar::Archive;
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::UI::Shell::{FOLDERID_LocalAppDataLow, KF_FLAG_DEFAULT, SHGetKnownFolderPath};

use super::{Deliver, Offer, small_enough};
use crate::failure::Failure;
use crate::limits;
use crate::settings::Settings;

/// A RAR archive copied to a temporary file. Deleted on drop.
pub struct Spool(PathBuf);

impl Drop for Spool {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

impl Spool {
    pub(super) fn new<R: Read>(mut reader: R) -> std::io::Result<Self> {
        // Opportunistic cleanup of orphaned temp files from previous runs
        // where Explorer may have crashed mid-extraction.
        // Once per process is enough, and `%TEMP%` can hold thousands of files.
        static CLEANUP: Once = Once::new();
        CLEANUP.call_once(|| {
            let max_age = Duration::from_secs(limits::TEMP_FILE_MAX_AGE_SECS);
            for dir in temp_dirs() {
                sweep_temp_files(&dir, Some(max_age));
            }
        });

        let (path, mut f) = create_in_first(&temp_dirs())?;
        let spool = Self(path);
        std::io::copy(&mut reader, &mut f)?;
        f.flush()?;
        Ok(spool)
    }
}

pub(super) fn rar_offer_images<R: Read>(
    reader: R,
    settings: &Settings,
    offer: Offer,
) -> Result<(), Box<dyn Error>> {
    let spool = Spool::new(reader)?;
    let candidates = list_images(&spool, settings)?;
    // Open again with read access and extract, normally just the first
    // candidate.
    for (index, name) in settings.rank_images(candidates) {
        if offer(&name, read_entry(&spool, index)).is_break() {
            break;
        }
    }
    Ok(())
}

/// List the image entries within the size cap, each with its position in
/// the archive.
pub(super) fn list_images(
    spool: &Spool,
    settings: &Settings,
) -> Result<Vec<(usize, String)>, Box<dyn Error>> {
    let mut candidates: Vec<(usize, String, u64)> = Vec::new();
    for (index, entry) in Archive::new(&spool.0).open_for_listing()?.enumerate() {
        if index >= limits::MAX_ARCHIVE_ENTRIES {
            return Err(Failure::TooLarge.because(format!(
                "archive has too many entries (> {} limit)",
                limits::MAX_ARCHIVE_ENTRIES
            )));
        }
        let e = match entry {
            Ok(e) => e,
            // The listing ends here. Keep what came before.
            Err(e) if candidates.is_empty() => return Err(e.into()),
            Err(_) => break,
        };
        if e.is_directory() {
            continue;
        }
        let name = e.filename.to_string_lossy().into_owned();
        if settings.accepts_image_ext(&name) {
            candidates.push((index, name, e.unpacked_size));
        }
    }
    small_enough(candidates)
}

/// Extract the entry at position `target` of the listing. Matching on
/// position instead of on the name means a second entry with the same
/// name can't stand in for the one that was picked.
fn read_entry(spool: &Spool, target: usize) -> Result<Vec<u8>, Box<dyn Error>> {
    let mut captured = None;
    read_entries(spool, &|index| index == target, &mut |_, bytes| {
        captured = Some(bytes);
        ControlFlow::Break(())
    })?;
    captured.unwrap_or_else(|| Err("RAR target not found on second pass".into()))
}

/// Extract the entries whose position is `wanted`, in archive order,
/// until `deliver` breaks. An entry that can't be extracted ends the
/// pass, because unrar can't be continued after an error.
pub(super) fn read_entries(
    spool: &Spool,
    wanted: &dyn Fn(usize) -> bool,
    deliver: Deliver,
) -> Result<(), Box<dyn Error>> {
    let mut archive = Archive::new(&spool.0).open_for_processing()?;
    let mut position = 0;
    while let Some(header) = archive.read_header()? {
        // The listing leaves out the tail of a file that started in an
        // earlier volume, so it has no position to count.
        if !header.entry().is_split_before() {
            let index = position;
            position += 1;
            if wanted(index) {
                // Checked again because unrar buffers whatever size the
                // header declares.
                if header.entry().unpacked_size > limits::MAX_ENTRY_SIZE {
                    if deliver(index, Err(Failure::TooLarge.because("RAR entry too large")))
                        .is_break()
                    {
                        return Ok(());
                    }
                } else {
                    match header.read() {
                        Ok((bytes, rest)) => {
                            if deliver(index, Ok(bytes)).is_break() {
                                return Ok(());
                            }
                            archive = rest;
                            continue;
                        }
                        Err(e) => {
                            let _ = deliver(index, Err(e.into()));
                            return Ok(());
                        }
                    }
                }
            }
        }
        archive = header.skip()?;
    }
    Ok(())
}

/// Where a spooled archive can go, best first.
///
/// Explorer runs the preview handler at low integrity, where `%TEMP%` is
/// read-only. `LocalLow` is the folder Windows sets aside for that.
fn temp_dirs() -> Vec<PathBuf> {
    let mut dirs = vec![std::env::temp_dir()];
    dirs.extend(local_low());
    dirs
}

fn local_low() -> Option<PathBuf> {
    unsafe {
        let path = SHGetKnownFolderPath(&FOLDERID_LocalAppDataLow, KF_FLAG_DEFAULT, None).ok()?;
        let dir = path.to_string();
        CoTaskMemFree(Some(path.0 as *const c_void));
        dir.ok().map(PathBuf::from)
    }
}

/// Create a new file in the first of `dirs` that allows it.
fn create_in_first(dirs: &[PathBuf]) -> std::io::Result<(PathBuf, File)> {
    let mut result = Err(std::io::ErrorKind::NotFound.into());
    for dir in dirs {
        let path = make_temp_path(dir, "rar");
        result = File::create(&path).map(|file| (path, file));
        if result.is_ok() {
            break;
        }
    }
    result
}

/// Build a unique-ish temp file path in `dir` for spooling an archive.
/// We don't need cryptographic uniqueness, just collision avoidance
/// between concurrent Explorer threads.
///
/// `pid` keeps separate processes apart and `nanos` keeps separate
/// runs apart, but neither is enough on its own: Explorer extracts
/// thumbnails on a pool of threads that share one pid, and the system
/// clock is coarse enough (especially on Windows) that two threads can
/// read the same nanosecond. Without a tiebreaker they'd land on the
/// same path and `File::create` would truncate one thread's archive
/// out from under the other. The atomic counter is that tiebreaker: it
/// hands every call within the process a distinct value, so two
/// in-flight extractions can never collide.
fn make_temp_path(dir: &Path, ext: &str) -> PathBuf {
    static COUNTER: AtomicU64 = AtomicU64::new(0);

    let pid = std::process::id();
    let nanos = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
    let name = format!("arcthumb_{pid}_{nanos}_{seq}.{ext}");
    dir.join(name)
}

/// Delete every spooled archive of this user, whatever its age. For the uninstaller: after it runs there is no next thumbnail
/// request to sweep up orphans. Best effort.
pub fn remove_temp_files() {
    for dir in temp_dirs() {
        sweep_temp_files(&dir, None);
    }
}

/// Delete the `arcthumb_*` temp files in `temp_dir` that are older than
/// `max_age`, or all of them when it is `None`.
///
/// Normally the `TempGuard` RAII in `rar_offer_images` cleans up
/// after itself. But if Explorer is killed (task manager, crash)
/// mid-extraction, the temp file leaks. This function sweeps those
/// up on a process's first RAR thumbnail request and on uninstall —
/// best-effort, all errors are silently ignored.
fn sweep_temp_files(temp_dir: &Path, max_age: Option<Duration>) {
    let Ok(entries) = std::fs::read_dir(temp_dir) else {
        return;
    };
    for entry in entries.flatten() {
        let file_name = entry.file_name();
        let Some(name_str) = file_name.to_str() else {
            continue;
        };
        if !name_str.starts_with("arcthumb_") {
            continue;
        }
        if let Some(max_age) = max_age
            && !is_older_than(&entry, max_age)
        {
            continue;
        }
        let _ = std::fs::remove_file(entry.path());
    }
}

/// False when the age can't be read, so the file is left alone.
fn is_older_than(entry: &std::fs::DirEntry, max_age: Duration) -> bool {
    entry
        .metadata()
        .and_then(|m| m.modified())
        .is_ok_and(|modified| modified.elapsed().is_ok_and(|age| age > max_age))
}

#[cfg(test)]
pub(super) mod tests {
    use super::super::{read_first_image, tests::make_tiny_png};
    use crate::settings::Settings;
    use std::io::Cursor;
    use std::path::Path;
    use std::time::{Duration, SystemTime};

    #[test]
    fn detect_rar4() {
        assert_eq!(
            super::super::detect_format(b"Rar!\x1A\x07\x00rest"),
            super::super::Format::Rar
        );
    }

    #[test]
    fn detect_rar5() {
        assert_eq!(
            super::super::detect_format(b"Rar!\x1A\x07\x01\x00rest"),
            super::super::Format::Rar
        );
    }

    /// CRC-32 of `data`, returning only the low 16 bits — RAR4 stores
    /// header CRCs as a u16 truncation of the standard CRC-32.
    fn rar_crc16(data: &[u8]) -> u16 {
        let mut h = crc32fast::Hasher::new();
        h.update(data);
        (h.finalize() & 0xFFFF) as u16
    }

    fn rar_crc32(data: &[u8]) -> u32 {
        let mut h = crc32fast::Hasher::new();
        h.update(data);
        h.finalize()
    }

    /// Build an in-memory RAR4 archive containing a single file
    /// `name` with `data` stored uncompressed (METHOD=0x30).
    fn build_minimal_rar4(name: &str, data: &[u8]) -> Vec<u8> {
        build_rar4(&[(name, data)])
    }

    /// Like `build_minimal_rar4`, for any number of files.
    pub(crate) fn build_rar4(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let mut out = Vec::new();

        // ---- Marker (7 bytes, identifies RAR4) ----
        out.extend_from_slice(b"Rar!\x1A\x07\x00");

        // ---- Main archive header ----
        let mut main = Vec::with_capacity(11);
        main.push(0x73); // HEAD_TYPE = main archive header
        main.extend_from_slice(&0u16.to_le_bytes()); // HEAD_FLAGS
        main.extend_from_slice(&13u16.to_le_bytes()); // HEAD_SIZE
        main.extend_from_slice(&0u16.to_le_bytes()); // HIGH_POS_AV
        main.extend_from_slice(&0u32.to_le_bytes()); // POS_AV
        out.extend_from_slice(&rar_crc16(&main).to_le_bytes());
        out.extend_from_slice(&main);

        for (name, data) in entries {
            // ---- File header ----
            let name_bytes = name.as_bytes();
            let header_size = (32 + name_bytes.len()) as u16;
            let pack_size = data.len() as u32;
            let unp_size = pack_size; // stored: packed == unpacked
            let file_crc = rar_crc32(data);

            let mut file_hdr = Vec::with_capacity(30 + name_bytes.len());
            file_hdr.push(0x74); // HEAD_TYPE = file header
            // HEAD_FLAGS = LHD_LONG_BLOCK (0x8000)
            file_hdr.extend_from_slice(&0x8000u16.to_le_bytes());
            file_hdr.extend_from_slice(&header_size.to_le_bytes());
            file_hdr.extend_from_slice(&pack_size.to_le_bytes());
            file_hdr.extend_from_slice(&unp_size.to_le_bytes());
            file_hdr.push(0x02); // HOST_OS = Win32
            file_hdr.extend_from_slice(&file_crc.to_le_bytes());
            file_hdr.extend_from_slice(&0u32.to_le_bytes()); // FTIME
            file_hdr.push(0x14); // UNP_VER = 20 (RAR 2.0)
            file_hdr.push(0x30); // METHOD = 0x30 (stored)
            file_hdr.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
            file_hdr.extend_from_slice(&0x20u32.to_le_bytes()); // ATTR (archive)
            file_hdr.extend_from_slice(name_bytes);
            out.extend_from_slice(&rar_crc16(&file_hdr).to_le_bytes());
            out.extend_from_slice(&file_hdr);

            // ---- File data (stored, no transformation) ----
            out.extend_from_slice(data);
        }

        // ---- End of archive block ----
        let mut end = Vec::with_capacity(5);
        end.push(0x7B); // HEAD_TYPE = end-of-archive
        end.extend_from_slice(&0u16.to_le_bytes()); // HEAD_FLAGS
        end.extend_from_slice(&7u16.to_le_bytes()); // HEAD_SIZE
        out.extend_from_slice(&rar_crc16(&end).to_le_bytes());
        out.extend_from_slice(&end);

        out
    }

    #[test]
    fn rar_fixture_starts_with_rar4_marker() {
        let bytes = build_minimal_rar4("01.png", b"hello");
        assert_eq!(&bytes[..7], b"Rar!\x1A\x07\x00");
        assert_eq!(
            super::super::detect_format(&bytes),
            super::super::Format::Rar
        );
    }

    #[test]
    fn rar_reads_single_image_entry() {
        let png = make_tiny_png();
        let rar = build_minimal_rar4("01.png", &png);
        let (name, bytes) =
            read_first_image(Cursor::new(rar), &Settings::default()).expect("RAR read_first_image");
        assert_eq!(name, "01.png");
        let img = crate::decode::decode_with_limits(&name, &bytes).expect("decode RAR entry");
        assert_eq!(img.width(), 2);
        assert_eq!(img.height(), 2);
    }

    #[test]
    fn rar_falls_back_to_the_next_image_when_one_does_not_decode() {
        use super::super::{decode_first_image, tests::reject_bad};
        let rar = build_rar4(&[("2.png", b"good"), ("a.txt", b"text"), ("1.png", b"bad")]);
        let e = decode_first_image(Cursor::new(rar), &Settings::default(), reject_bad)
            .expect("RAR read");
        assert_eq!(
            (e.name.as_str(), e.image.as_slice()),
            ("2.png", b"good".as_slice())
        );
    }

    #[test]
    fn rar_entries_sharing_a_name_are_told_apart() {
        use super::super::{decode_first_image, tests::reject_bad};
        let rar = build_rar4(&[("1.png", b"bad"), ("1.png", b"good")]);
        let e = decode_first_image(Cursor::new(rar), &Settings::default(), reject_bad)
            .expect("RAR read");
        assert_eq!(e.image, b"good");
    }

    // ---------------------------------------------------------------
    // end-to-end: image-extension mask gating
    //
    // RAR test fixture only supports single-entry archives, so the
    // "exclude one of two" variant is covered by zip/tar/7z. Here we
    // verify the simpler invariants: zero-mask rejects a real image,
    // and every solo-enabled mask accepts its own extension through
    // the real RAR-listing path.
    // ---------------------------------------------------------------

    #[test]
    fn rar_mask_of_zero_rejects_all_images() {
        use crate::settings::Settings;

        let png = make_tiny_png();
        let rar = build_minimal_rar4("only.png", &png);
        let settings = Settings {
            enabled_image_exts_mask: 0,
            ..Settings::default()
        };
        assert!(read_first_image(Cursor::new(rar), &settings).is_err());
    }

    #[test]
    fn rar_every_supported_extension_round_trips_when_enabled_alone() {
        use crate::settings::{SUPPORTED_IMAGE_EXTS, Settings};

        let png = make_tiny_png();
        for (i, ext) in SUPPORTED_IMAGE_EXTS.iter().enumerate() {
            let entry = format!("file{ext}");
            let rar = build_minimal_rar4(&entry, &png);
            let settings = Settings {
                enabled_image_exts_mask: 1u32 << i,
                cover_mode: crate::settings::CoverMode::Ignore,
                ..Settings::default()
            };
            let (name, _) = read_first_image(Cursor::new(rar), &settings)
                .unwrap_or_else(|e| panic!("rar ext {ext} solo-enabled failed: {e}"));
            assert_eq!(name, entry);
        }
    }

    /// Fill a fresh directory with an old orphan, a recent one and an
    /// unrelated file, sweep it, and return the names left behind.
    fn names_after_sweep(tag: &str, max_age: Option<Duration>) -> Vec<String> {
        let dir = std::env::temp_dir().join(format!("arcthumb-sweep-{}-{tag}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for name in ["arcthumb_old.rar", "arcthumb_new.rar", "other.rar"] {
            std::fs::write(dir.join(name), b"x").unwrap();
        }
        std::fs::File::options()
            .write(true)
            .open(dir.join("arcthumb_old.rar"))
            .unwrap()
            .set_modified(SystemTime::now() - Duration::from_secs(7200))
            .unwrap();

        super::sweep_temp_files(&dir, max_age);

        let mut left: Vec<String> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        left.sort();
        let _ = std::fs::remove_dir_all(&dir);
        left
    }

    #[test]
    fn sweep_with_max_age_keeps_recent_files() {
        let left = names_after_sweep("aged", Some(Duration::from_secs(3600)));
        assert_eq!(left, ["arcthumb_new.rar", "other.rar"]);
    }

    #[test]
    fn sweep_without_max_age_removes_every_spooled_archive() {
        assert_eq!(names_after_sweep("all", None), ["other.rar"]);
    }

    #[test]
    fn spooling_falls_back_to_the_next_folder() {
        let temp = std::env::temp_dir();
        let missing = temp.join("arcthumb-no-such-folder");
        let (path, file) = super::create_in_first(&[missing.clone(), temp.clone()]).unwrap();
        drop(file);
        std::fs::remove_file(&path).unwrap();
        assert_eq!(path.parent(), Some(temp.as_path()));
        assert!(super::create_in_first(&[missing]).is_err());
    }

    #[test]
    fn make_temp_path_is_unique_across_concurrent_calls() {
        use std::collections::HashSet;
        use std::sync::{Arc, Mutex};
        use std::thread;

        // Explorer spools RAR archives on a pool of threads that share
        // one pid. Uniqueness used to rest on the wall clock alone, so
        // two threads reading the same coarse nanosecond got the same
        // path and `File::create` truncated one archive out from under
        // the other — the race behind the flaky `rar_*` failures. Hammer
        // the generator from several threads and confirm every path is
        // distinct.
        let paths = Arc::new(Mutex::new(HashSet::new()));
        let mut handles = Vec::new();
        for _ in 0..8 {
            let paths = Arc::clone(&paths);
            handles.push(thread::spawn(move || {
                for _ in 0..1000 {
                    let p = super::make_temp_path(Path::new("dir"), "rar");
                    paths.lock().unwrap().insert(p);
                }
            }));
        }
        for h in handles {
            h.join().unwrap();
        }
        assert_eq!(paths.lock().unwrap().len(), 8 * 1000);
    }

    #[test]
    fn rar_mask_disabling_target_extension_rejects_entry() {
        // Complement to the solo-enabled test: for every supported
        // extension, disable ONLY its bit and confirm the RAR entry
        // is rejected. Covers the "exclude by mask" direction that
        // the single-file fixture couldn't express above.
        use crate::settings::{SUPPORTED_IMAGE_EXTS, Settings, default_enabled_image_exts_mask};

        let png = make_tiny_png();
        let all = default_enabled_image_exts_mask();
        for (i, ext) in SUPPORTED_IMAGE_EXTS.iter().enumerate() {
            // Skip asymmetric suffix overlaps where a sibling bit
            // still matches this extension via ends_with (e.g.
            // disabling `.tif` bit still lets the `.tiff` bit catch
            // `.tif`).
            let another_matches = SUPPORTED_IMAGE_EXTS.iter().enumerate().any(|(j, e)| {
                j != i && (all & !(1u32 << i) & (1u32 << j)) != 0 && ext.ends_with(e)
            });
            if another_matches {
                continue;
            }
            let entry = format!("file{ext}");
            let rar = build_minimal_rar4(&entry, &png);
            let settings = Settings {
                enabled_image_exts_mask: all & !(1u32 << i),
                ..Settings::default()
            };
            assert!(
                read_first_image(Cursor::new(rar), &settings).is_err(),
                "rar ext {ext} should be rejected when its bit is cleared"
            );
        }
    }
}
