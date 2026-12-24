//! Reads and decodes the images of the list on a background thread.
//!
//! The window must stay responsive while hundreds of images are read,
//! and Explorer waits for `Unload` when another file is selected. So the
//! work happens on a thread that is told to stop and never waited for.
//! That is safe because the DLL is never unloaded (`DllCanUnloadNow`
//! always says no).
//!
//! Results are queued here and announced to the window with
//! [`WM_LOADED`].

use std::collections::VecDeque;
use std::error::Error;
use std::io::{self, Read, Seek, SeekFrom};
use std::mem::ManuallyDrop;
use std::ops::ControlFlow;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};

use image::{DynamicImage, RgbaImage};
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::System::Com::Marshal::CoMarshalInterThreadInterfaceInStream;
use windows::Win32::System::Com::StructuredStorage::CoGetInterfaceAndReleaseStream;
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize, IStream};
use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_APP};
use windows::core::Interface;

use crate::archive::{Contents, Spool};
use crate::settings::Settings;
use crate::stream::ComStreamReader;
use crate::{alog, decode, resize};

/// Posted to the window when [`Loader::take`] has something new.
pub(super) const WM_LOADED: u32 = WM_APP + 1;

/// Short side of the bitmap kept for each tile. About twice the usual
/// tile, for displays scaled to 200 %.
const TILE_SHORT_SIDE: u32 = 224;
/// Long side of the same, so that a panorama doesn't need megabytes.
const TILE_LONG_SIDE: u32 = 448;

/// Where the archive is read from.
pub(super) enum Input {
    /// The stream Explorer gave us, on its way to the loader thread.
    Stream(MarshalledStream),
    /// The copy of a RAR archive made while opening it.
    Spool(Spool),
}

/// An `IStream` packed for use on another thread. COM objects belong to
/// the thread they were made for, so ours can't simply be sent there.
pub(super) struct MarshalledStream(IStream);

// SAFETY: this is not the packed stream itself but the memory stream that
// COM packed it into, which is made to be handed to another thread.
unsafe impl Send for MarshalledStream {}

impl MarshalledStream {
    pub fn new(stream: &IStream) -> windows::core::Result<Self> {
        unsafe { CoMarshalInterThreadInterfaceInStream(&IStream::IID, stream) }.map(Self)
    }

    /// Unpack the stream on the thread that is going to read it.
    fn unpack(self) -> windows::core::Result<IStream> {
        // `ManuallyDrop` because the function releases the packing.
        let packed = ManuallyDrop::new(self.0);
        unsafe { CoGetInterfaceAndReleaseStream(&*packed) }
    }
}

/// Something that finished loading: the position of the image, and the
/// image unless it can't be read.
pub(super) enum Loaded {
    /// Small version for the list.
    Tile(usize, Option<RgbaImage>),
    /// Large version, asked for with [`Loader::request`].
    Large(usize, Option<DynamicImage>),
    /// The loader is finished and nothing further will come.
    Ended,
}

#[derive(Default)]
struct State {
    /// The window to notify, as an address because `HWND` isn't `Send`.
    window: Option<isize>,
    results: VecDeque<Loaded>,
    /// Image to load next in a large version, and its size on screen.
    request: Option<(usize, u32)>,
    /// First image in view. Loading continues from here when the format
    /// allows it.
    first_visible: usize,
}

#[derive(Default)]
struct Shared {
    state: Mutex<State>,
    changed: Condvar,
    cancelled: AtomicBool,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Relaxed)
    }

    fn send(&self, loaded: Loaded) {
        let mut state = self.lock();
        // Holding the lock keeps the window alive: `Loader::drop` clears
        // `window` before the window is destroyed.
        if let Some(window) = state.window {
            state.results.push_back(loaded);
            let window = HWND(window as *mut _);
            let _ = unsafe { PostMessageW(Some(window), WM_LOADED, WPARAM(0), LPARAM(0)) };
        }
    }
}

/// Handle to the thread. Dropping it stops the loading.
pub(super) struct Loader(Arc<Shared>);

impl Loader {
    /// Load tiles for the images `todo`, in the order given, and report
    /// to `window`. `settings` must be the ones the caller listed the
    /// archive with, so that positions mean the same.
    pub fn start(window: HWND, input: Input, settings: Settings, todo: Vec<usize>) -> Self {
        let shared = Arc::new(Shared::default());
        shared.lock().window = Some(window.0 as isize);
        let worker = shared.clone();
        let spawned = std::thread::Builder::new()
            .name("arcthumb-preview".into())
            .spawn(move || {
                let run = catch_unwind(AssertUnwindSafe(|| run(&worker, input, &settings, todo)));
                match run {
                    Ok(Ok(())) => {}
                    Ok(Err(e)) => alog!("Preview: loading stopped: {e}"),
                    Err(_) => alog!("PANIC caught in preview loader"),
                }
                worker.send(Loaded::Ended);
            });
        if let Err(e) = spawned {
            alog!("Preview: no loader thread: {e}");
            shared.send(Loaded::Ended);
        }
        Self(shared)
    }

    /// Everything that finished since the last call.
    pub fn take(&self) -> VecDeque<Loaded> {
        std::mem::take(&mut self.0.lock().results)
    }

    /// Load a version of image `index` for `size` pixels on its longer
    /// side, ahead of the tiles. Replaces an earlier request that
    /// wasn't started yet.
    pub fn request(&self, index: usize, size: u32) {
        self.0.lock().request = Some((index, size));
        self.0.changed.notify_one();
    }

    pub fn set_first_visible(&self, index: usize) {
        self.0.lock().first_visible = index;
    }
}

impl Drop for Loader {
    fn drop(&mut self) {
        // Set before taking the lock, so that a loader about to wait
        // either sees it or gets the notification below.
        self.0.cancelled.store(true, Ordering::Relaxed);
        let mut state = self.0.lock();
        state.window = None;
        state.results.clear();
        drop(state);
        self.0.changed.notify_one();
    }
}

/// Fails every read once the loader is cancelled, so that a long
/// decompression ends soon and the file is released.
struct Cancellable<'a, R> {
    inner: R,
    shared: &'a Shared,
}

impl<R> Cancellable<'_, R> {
    fn check(&self) -> io::Result<()> {
        if self.shared.is_cancelled() {
            return Err(io::Error::other("cancelled"));
        }
        Ok(())
    }
}

impl<R: Read> Read for Cancellable<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.check()?;
        self.inner.read(buf)
    }
}

impl<R: Seek> Seek for Cancellable<'_, R> {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        self.check()?;
        self.inner.seek(pos)
    }
}

/// Balances `CoInitializeEx`.
struct ComApartment;

impl ComApartment {
    fn enter() -> windows::core::Result<Self> {
        unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).ok()? };
        Ok(Self)
    }
}

impl Drop for ComApartment {
    fn drop(&mut self) {
        unsafe { CoUninitialize() };
    }
}

fn run(
    shared: &Shared,
    input: Input,
    settings: &Settings,
    todo: Vec<usize>,
) -> Result<(), Box<dyn Error>> {
    let _com = ComApartment::enter()?;
    let contents = match input {
        Input::Spool(spool) => Contents::from_spool(spool, settings)?,
        Input::Stream(stream) => {
            let reader = Cancellable {
                inner: ComStreamReader::new(stream.unpack()?),
                shared,
            };
            Contents::open(reader, settings)?.ok_or("the archive changed")?
        }
    };
    serve(shared, contents, todo);
    Ok(())
}

/// Load tiles, and large images as they are asked for, until cancelled.
fn serve<R: Read + Seek>(shared: &Shared, mut contents: Contents<R>, mut todo: Vec<usize>) {
    todo.retain(|&i| i < contents.len());
    while !shared.is_cancelled() {
        let request = shared.lock().request.take();
        if let Some((index, size)) = request {
            let image = contents
                .read(index)
                .and_then(|(name, bytes)| decode_guarded(&name, &bytes, size));
            if let Err(e) = &image {
                alog!("Preview: image {index}: {e}");
            }
            shared.send(Loaded::Large(index, image.ok()));
        } else if !todo.is_empty() {
            load_tiles(shared, &mut contents, &mut todo);
        } else {
            // Wait for a request or the end.
            let state = shared.lock();
            let idle = |s: &mut State| s.request.is_none() && !shared.is_cancelled();
            let _state = shared
                .changed
                .wait_while(state, idle)
                .unwrap_or_else(PoisonError::into_inner);
        }
    }
}

/// Load images from `todo`, removing them, until something more urgent
/// comes up.
fn load_tiles<R: Read + Seek>(shared: &Shared, contents: &mut Contents<R>, todo: &mut Vec<usize>) {
    let random_access = contents.is_random_access();
    let first_visible = shared.lock().first_visible;
    let mut wanted = todo.clone();
    if random_access {
        // What is in view first, then on to the end, then the rest.
        wanted.sort_by_key(|&i| (i < first_visible, i));
    }

    let before = todo.len();
    let outcome = contents.visit(&wanted, &mut |index, name, bytes| {
        todo.retain(|&i| i != index);
        if shared.is_cancelled() {
            return ControlFlow::Break(());
        }
        let tile = bytes
            .and_then(|bytes| decode_guarded(name, &bytes, TILE_SHORT_SIDE))
            .and_then(|image| shrink(&image));
        if let Err(e) = &tile {
            alog!("Preview: skipping {name}: {e}");
        }
        shared.send(Loaded::Tile(index, tile.ok()));

        let state = shared.lock();
        let scrolled = random_access && state.first_visible != first_visible;
        if state.request.is_some() || scrolled {
            ControlFlow::Break(())
        } else {
            ControlFlow::Continue(())
        }
    });
    if let Err(e) = outcome {
        alog!("Preview: reading images: {e}");
    }
    // Images behind a damaged part are never delivered. Try again as
    // long as that gets any further, then give up on them.
    if todo.len() == before {
        for index in todo.drain(..) {
            shared.send(Loaded::Tile(index, None));
        }
    }
}

/// Decode for display at `size` pixels. A panic in a decoder costs that
/// one image, not the rest of the list.
fn decode_guarded(name: &str, bytes: &[u8], size: u32) -> Result<DynamicImage, Box<dyn Error>> {
    catch_unwind(AssertUnwindSafe(|| {
        decode::decode_for_thumbnail(name, bytes, size)
    }))
    .unwrap_or_else(|_| Err("the decoder panicked".into()))
}

/// Scale an image down to the size kept for tiles.
pub(super) fn shrink(image: &DynamicImage) -> Result<RgbaImage, Box<dyn Error>> {
    let (w, h) = (f64::from(image.width()), f64::from(image.height()));
    let scale = (f64::from(TILE_SHORT_SIDE) / w.min(h))
        .min(f64::from(TILE_LONG_SIDE) / w.max(h))
        .min(1.0);
    let side = |length: f64| ((length * scale).round() as u32).max(1);
    resize::exact(image, side(w), side(h))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Cursor, Write};

    fn png(w: u32, h: u32) -> Vec<u8> {
        let mut out = Cursor::new(Vec::new());
        DynamicImage::new_rgb8(w, h)
            .write_to(&mut out, image::ImageFormat::Png)
            .unwrap();
        out.into_inner()
    }

    fn archive_of(entries: &[&[u8]]) -> Contents<Cursor<Vec<u8>>> {
        let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
        for (i, data) in entries.iter().enumerate() {
            let options = zip::write::SimpleFileOptions::default();
            writer.start_file(format!("{i}.png"), options).unwrap();
            writer.write_all(data).unwrap();
        }
        let bytes = writer.finish().unwrap();
        Contents::open(bytes, &Settings::default())
            .unwrap()
            .unwrap()
    }

    /// A `Shared` that queues results. The window handle is invalid, so
    /// the messages go nowhere.
    fn shared() -> Shared {
        let shared = Shared::default();
        shared.lock().window = Some(-2);
        shared
    }

    #[test]
    fn a_broken_image_is_reported_and_skipped() {
        let mut contents = archive_of(&[&png(4, 4), b"broken", &png(4, 4)]);
        let shared = shared();
        let mut todo = vec![0, 1, 2];
        load_tiles(&shared, &mut contents, &mut todo);
        assert!(todo.is_empty());
        let loaded: Vec<_> = shared
            .lock()
            .results
            .drain(..)
            .map(|l| match l {
                Loaded::Tile(i, image) => (i, image.is_some()),
                _ => panic!("only tiles expected"),
            })
            .collect();
        assert_eq!(loaded, [(0, true), (1, false), (2, true)]);
    }

    #[test]
    fn loading_starts_with_what_is_in_view() {
        let image = png(4, 4);
        let mut contents = archive_of(&[&image[..]; 5]);
        let shared = shared();
        shared.lock().first_visible = 3;
        load_tiles(&shared, &mut contents, &mut vec![0, 1, 2, 3, 4]);
        let order: Vec<_> = shared
            .lock()
            .results
            .iter()
            .map(|l| match l {
                Loaded::Tile(i, _) => *i,
                _ => panic!("only tiles expected"),
            })
            .collect();
        assert_eq!(order, [3, 4, 0, 1, 2]);
    }

    #[test]
    fn a_request_interrupts_the_tiles() {
        let image = png(4, 4);
        let mut contents = archive_of(&[&image[..]; 5]);
        let shared = shared();
        shared.lock().request = Some((4, 100));
        let mut todo = vec![0, 1, 2, 3, 4];
        load_tiles(&shared, &mut contents, &mut todo);
        assert_eq!(todo, [1, 2, 3, 4]);
    }

    #[test]
    fn a_cancelled_loader_stops_serving() {
        let contents = archive_of(&[&png(4, 4)]);
        let shared = shared();
        shared.cancelled.store(true, Ordering::Relaxed);
        serve(&shared, contents, vec![0]);
        assert!(shared.lock().results.is_empty());
    }

    #[test]
    fn tiles_are_bounded_and_never_enlarged() {
        for (source, expected) in [
            ((1000, 500), (448, 224)),
            ((500, 1000), (224, 448)),
            ((10_000, 100), (448, 4)),
            ((30, 20), (30, 20)),
        ] {
            let image = DynamicImage::new_rgb8(source.0, source.1);
            assert_eq!(shrink(&image).unwrap().dimensions(), expected);
        }
    }
}
