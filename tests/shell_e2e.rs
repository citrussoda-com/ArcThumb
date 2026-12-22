//! End-to-end tests through the real Windows shell.
//!
//! `com_integration.rs` loads `arcthumb.dll` and calls it directly. Here
//! the DLL is registered with `regsvr32` and Windows finds, hosts and
//! calls it by itself, so registration, threading model and
//! cross-process marshalling are covered too.
//!
//! All tests are `#[ignore]`d because they **change the registration of
//! the machine they run on** (an installed ArcThumb ends up
//! unregistered). `.github/workflows/e2e.yml` runs them on a throwaway
//! runner. To run them by hand:
//!
//! ```text
//! cargo build --lib
//! cargo test --test shell_e2e -- --ignored --test-threads=1
//! ```

#![cfg(windows)]

use std::ffi::c_void;
use std::io::{Cursor, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{HWND, RECT, SIZE};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, DIB_RGB_COLORS, DeleteObject, GetDC, GetDIBits, GetPixel,
    HBITMAP, HGDIOBJ, ReleaseDC,
};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, CLSCTX_LOCAL_SERVER, COINIT, COINIT_APARTMENTTHREADED,
    COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize, IStream,
};
use windows::Win32::System::Ole::IOleWindow;
use windows::Win32::UI::Shell::PropertiesSystem::IInitializeWithStream;
use windows::Win32::UI::Shell::{
    IPreviewHandler, IShellItemImageFactory, IThumbnailProvider, SHCreateItemFromParsingName,
    SHCreateMemStream, SIIGBF_THUMBNAILONLY, WTS_ALPHATYPE,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DestroyWindow, DispatchMessageW, GetWindowThreadProcessId, IsWindow, MSG,
    PM_REMOVE, PeekMessageW, TranslateMessage, WS_CLIPCHILDREN, WS_EX_TOPMOST, WS_POPUP,
    WS_VISIBLE,
};
use windows::core::{HSTRING, IUnknown, Interface, Result, w};

use arcthumb::{CLSID_ARCTHUMB_PREVIEW, CLSID_ARCTHUMB_PROVIDER};

/// Cover colour used in every fixture.
const COVER_RGB: [u8; 3] = [220, 30, 40];

// =============================================================================
// Helpers
// =============================================================================

/// Enters a COM apartment and leaves it on drop.
struct Apartment;

impl Apartment {
    fn enter(model: COINIT) -> Self {
        unsafe { CoInitializeEx(None, model) }
            .ok()
            .expect("CoInitializeEx");
        Self
    }
}

impl Drop for Apartment {
    fn drop(&mut self) {
        unsafe { CoUninitialize() };
    }
}

fn dll_path() -> PathBuf {
    let target = std::env::var_os("CARGO_TARGET_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")).join("target"));
    let dll = target.join("debug").join("arcthumb.dll");
    assert!(
        dll.exists(),
        "{} not found; run `cargo build --lib` first",
        dll.display()
    );
    dll
}

fn regsvr32(args: &[&str]) -> bool {
    Command::new("regsvr32")
        .arg("/s")
        .args(args)
        .arg(dll_path())
        .status()
        .expect("spawn regsvr32")
        .success()
}

/// Keeps `arcthumb.dll` registered until dropped.
struct Registered;

impl Registered {
    fn new() -> Self {
        assert!(regsvr32(&[]), "regsvr32 failed");
        Self
    }
}

impl Drop for Registered {
    fn drop(&mut self) {
        if !regsvr32(&["/u"]) {
            eprintln!("regsvr32 /u failed; arcthumb.dll is still registered");
        }
    }
}

fn cover_png() -> Vec<u8> {
    let [r, g, b] = COVER_RGB;
    let img = image::RgbaImage::from_pixel(300, 300, image::Rgba([r, g, b, 255]));
    let mut out = Vec::new();
    img.write_to(&mut Cursor::new(&mut out), image::ImageFormat::Png)
        .expect("encode PNG");
    out
}

fn zip_of(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let opts = zip::write::SimpleFileOptions::default();
    let mut w = zip::ZipWriter::new(Cursor::new(Vec::new()));
    for (name, bytes) in entries {
        w.start_file(*name, opts).expect("start_file");
        w.write_all(bytes).expect("write entry");
    }
    w.finish().expect("finish zip").into_inner()
}

fn make_cbz() -> Vec<u8> {
    zip_of(&[("01.png", &cover_png())])
}

fn make_epub() -> Vec<u8> {
    let container = br#"<?xml version="1.0"?>
<container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container">
  <rootfiles>
    <rootfile full-path="OEBPS/content.opf" media-type="application/oebps-package+xml"/>
  </rootfiles>
</container>"#;
    let opf = br#"<?xml version="1.0"?>
<package version="3.0" xmlns="http://www.idpf.org/2007/opf">
  <manifest>
    <item id="cover" href="cover.png" media-type="image/png" properties="cover-image"/>
  </manifest>
</package>"#;
    zip_of(&[
        ("mimetype", b"application/epub+zip"),
        ("META-INF/container.xml", container),
        ("OEBPS/content.opf", opf),
        ("OEBPS/cover.png", &cover_png()),
    ])
}

/// A file in the temp directory, deleted on drop. The name is unique per
/// run so the shell's thumbnail cache can't answer for us.
struct TempFile(PathBuf);

impl TempFile {
    fn new(name: &str, bytes: &[u8]) -> Self {
        let path = std::env::temp_dir().join(format!("arcthumb-e2e-{}-{name}", std::process::id()));
        std::fs::write(&path, bytes).expect("write fixture");
        Self(path)
    }
}

impl Drop for TempFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// Ask the shell for a file's thumbnail, as Explorer does. With
/// `SIIGBF_THUMBNAILONLY` it fails instead of falling back to an icon.
fn shell_thumbnail(path: &Path) -> Result<HBITMAP> {
    let name = HSTRING::from(path.as_os_str());
    unsafe {
        let factory: IShellItemImageFactory = SHCreateItemFromParsingName(&name, None)?;
        factory.GetImage(SIZE { cx: 256, cy: 256 }, SIIGBF_THUMBNAILONLY)
    }
}

/// Assert that the centre of `hbmp` has the cover colour, then free it.
fn assert_shows_cover(hbmp: HBITMAP, what: &str) {
    const SIDE: usize = 256;
    let mut info = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut pixels = vec![0u8; SIDE * SIDE * 4];
    let (width, height) = unsafe {
        let dc = GetDC(None);
        // First call: only read the dimensions.
        GetDIBits(dc, hbmp, 0, 0, None, &mut info, DIB_RGB_COLORS);
        let (width, height) = (
            info.bmiHeader.biWidth as usize,
            info.bmiHeader.biHeight.unsigned_abs() as usize,
        );
        assert!(
            (1..=SIDE).contains(&width) && (1..=SIDE).contains(&height),
            "{what}: unexpected size {width}x{height}"
        );
        info.bmiHeader.biBitCount = 32;
        info.bmiHeader.biCompression = BI_RGB.0;
        let lines = GetDIBits(
            dc,
            hbmp,
            0,
            height as u32,
            Some(pixels.as_mut_ptr() as *mut c_void),
            &mut info,
            DIB_RGB_COLORS,
        );
        ReleaseDC(None, dc);
        let _ = DeleteObject(HGDIOBJ(hbmp.0));
        assert_eq!(lines as usize, height, "{what}: GetDIBits failed");
        (width, height)
    };
    let at = (height / 2 * width + width / 2) * 4;
    let rgb = [pixels[at + 2], pixels[at + 1], pixels[at]];
    assert!(is_cover(rgb), "{what}: centre pixel is {rgb:?}");
}

fn is_cover(rgb: [u8; 3]) -> bool {
    rgb.iter().zip(COVER_RGB).all(|(&a, b)| a.abs_diff(b) <= 8)
}

/// Dispatch this thread's window messages for `duration`.
fn pump_messages(duration: Duration) {
    let end = Instant::now() + duration;
    while Instant::now() < end {
        let mut msg = MSG::default();
        while unsafe { PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE) }.as_bool() {
            unsafe {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn pixel_at(hwnd: HWND, x: i32, y: i32) -> [u8; 3] {
    let colour = unsafe {
        let dc = GetDC(Some(hwnd));
        let colour = GetPixel(dc, x, y);
        ReleaseDC(Some(hwnd), dc);
        colour.0
    };
    // COLORREF is 0x00BBGGRR.
    [colour as u8, (colour >> 8) as u8, (colour >> 16) as u8]
}

// =============================================================================
// Tests
// =============================================================================

#[test]
#[ignore = "changes the machine's shell registration"]
fn shell_shows_thumbnails() {
    let _com = Apartment::enter(COINIT_APARTMENTTHREADED);

    // Control: without ArcThumb, Windows has no thumbnail for a CBZ.
    // Otherwise the checks below would prove nothing. A separate file,
    // because the shell remembers failed extractions.
    let control = TempFile::new("control.cbz", &make_cbz());
    assert!(
        shell_thumbnail(&control.0).is_err(),
        "got a CBZ thumbnail before registering ArcThumb"
    );

    let _registered = Registered::new();
    for (name, bytes) in [("book.cbz", make_cbz()), ("book.epub", make_epub())] {
        let file = TempFile::new(name, &bytes);
        let hbmp = shell_thumbnail(&file.0).unwrap_or_else(|e| panic!("{name}: {e}"));
        assert_shows_cover(hbmp, name);
    }
}

/// The provider is registered as apartment-threaded. When a
/// multithreaded host creates it, COM must place it in an STA and
/// marshal the calls.
#[test]
#[ignore = "changes the machine's shell registration"]
fn thumbnail_provider_works_from_mta() {
    let _registered = Registered::new();
    let _com = Apartment::enter(COINIT_MULTITHREADED);

    let provider: IThumbnailProvider =
        unsafe { CoCreateInstance(&CLSID_ARCTHUMB_PROVIDER, None, CLSCTX_INPROC_SERVER) }
            .expect("CoCreateInstance");
    let init: IInitializeWithStream = provider.cast().expect("IInitializeWithStream");
    let stream: IStream = unsafe { SHCreateMemStream(Some(&make_cbz())) }.expect("stream");

    let mut hbmp = HBITMAP::default();
    let mut alpha = WTS_ALPHATYPE(0);
    unsafe {
        init.Initialize(&stream, 0).expect("Initialize");
        provider
            .GetThumbnail(256, &mut hbmp, &mut alpha)
            .expect("GetThumbnail");
    }
    assert_shows_cover(hbmp, "MTA");
}

/// Drive the preview handler the way Explorer's preview pane does: COM
/// starts it in the `prevhost.exe` surrogate and it draws into a window
/// that belongs to us.
#[test]
#[ignore = "changes the machine's shell registration"]
fn preview_pane_shows_cover() {
    const SIDE: i32 = 400;
    let _registered = Registered::new();
    let _com = Apartment::enter(COINIT_APARTMENTTHREADED);

    let handler: IUnknown =
        unsafe { CoCreateInstance(&CLSID_ARCTHUMB_PREVIEW, None, CLSCTX_LOCAL_SERVER) }
            .expect("CoCreateInstance in prevhost.exe");
    let preview: IPreviewHandler = handler.cast().expect("IPreviewHandler");
    let init: IInitializeWithStream = handler.cast().expect("IInitializeWithStream");
    let ole: IOleWindow = handler.cast().expect("IOleWindow");

    let parent = unsafe {
        CreateWindowExW(
            WS_EX_TOPMOST,
            w!("STATIC"),
            w!("ArcThumb E2E"),
            // Without WS_CLIPCHILDREN our own painting would cover the
            // preview.
            WS_POPUP | WS_VISIBLE | WS_CLIPCHILDREN,
            0,
            0,
            SIDE,
            SIDE,
            None,
            None,
            None,
            None,
        )
    }
    .expect("CreateWindowExW");
    pump_messages(Duration::from_millis(100));
    let rect = RECT {
        left: 0,
        top: 0,
        right: SIDE,
        bottom: SIDE,
    };
    let stream: IStream = unsafe { SHCreateMemStream(Some(&make_cbz())) }.expect("stream");

    let child = unsafe {
        init.Initialize(&stream, 0).expect("Initialize");
        preview.SetWindow(parent, &rect).expect("SetWindow");
        preview.DoPreview().expect("DoPreview");
        ole.GetWindow().expect("GetWindow")
    };

    let mut owner = 0u32;
    unsafe { GetWindowThreadProcessId(child, Some(&mut owner)) };
    assert_ne!(owner, 0, "preview window does not exist");
    assert_ne!(
        owner,
        std::process::id(),
        "the preview handler ran in-process, not in prevhost.exe"
    );

    // Painting happens in the other process, so give it time.
    let deadline = Instant::now() + Duration::from_secs(10);
    let rgb = loop {
        pump_messages(Duration::from_millis(100));
        let rgb = pixel_at(child, SIDE / 2, SIDE / 2);
        if is_cover(rgb) || Instant::now() > deadline {
            break rgb;
        }
    };
    // TEMPORARY diagnostics.
    unsafe {
        use windows::Win32::Foundation::{LPARAM, WPARAM};
        use windows::Win32::Graphics::Gdi::GetUpdateRect;
        use windows::Win32::UI::WindowsAndMessaging::{
            IsHungAppWindow, SMTO_NORMAL, SendMessageTimeoutW, WM_NULL,
        };
        let probe = |when: &str| {
            let t = Instant::now();
            let sent = SendMessageTimeoutW(
                child,
                WM_NULL,
                WPARAM(0),
                LPARAM(0),
                SMTO_NORMAL,
                2000,
                None,
            )
            .0;
            eprintln!(
                "DIAG {when}: px={:?} WM_NULL={sent} in {:?} hung={} pending={}",
                pixel_at(child, 200, 200),
                t.elapsed(),
                IsHungAppWindow(child).as_bool(),
                GetUpdateRect(child, None, false).as_bool(),
            );
        };
        probe("start");
        for cdb in [
            r"C:\Program Files (x86)\Windows Kits\10\Debuggers\x64\cdb.exe",
            r"C:\Program Files\Windows Kits\10\Debuggers\x64\cdb.exe",
        ] {
            eprintln!("DIAG cdb {cdb}: {}", Path::new(cdb).exists());
            if Path::new(cdb).exists() {
                let out = Command::new(cdb)
                    .args([
                        "-pv",
                        "-p",
                        &owner.to_string(),
                        "-y",
                        r"srv*C:\sym*https://msdl.microsoft.com/download/symbols",
                        "-c",
                        "~*k 40;qd",
                    ])
                    .output();
                if let Ok(out) = out {
                    eprintln!("{}", String::from_utf8_lossy(&out.stdout));
                }
                break;
            }
        }
        let t = Instant::now();
        let r = ole.GetWindow();
        eprintln!("DIAG COM call {r:?} in {:?}", t.elapsed());
        probe("end");
    }
    assert!(is_cover(rgb), "centre pixel of the preview is {rgb:?}");

    unsafe { preview.Unload().expect("Unload") };
    assert!(
        !unsafe { IsWindow(Some(child)) }.as_bool(),
        "Unload left the preview window behind"
    );
    unsafe {
        let _ = DestroyWindow(parent);
    }
}

/// TEMPORARY control: the same harness with Windows' own text previewer.
#[test]
#[ignore = "diagnostics"]
fn diag_control_txt() {
    use windows::Win32::Graphics::Gdi::GetUpdateRect;
    use windows::Win32::UI::Shell::PropertiesSystem::IInitializeWithFile;
    use windows::Win32::UI::WindowsAndMessaging::{GW_CHILD, GetWindow};
    let _com = Apartment::enter(COINIT_APARTMENTTHREADED);
    let txt = windows::core::GUID::from_u128(0x1531d583_8375_4d3f_b5fb_d23bbd169f22);
    let handler: IUnknown = match unsafe { CoCreateInstance(&txt, None, CLSCTX_LOCAL_SERVER) } {
        Ok(h) => h,
        Err(e) => {
            eprintln!("DIAG control create failed: {e}");
            return;
        }
    };
    let file = TempFile::new("control.txt", b"hello hello hello");
    let stream: IStream = unsafe { SHCreateMemStream(Some(b"hello hello hello")) }.unwrap();
    unsafe {
        let r = match handler.cast::<IInitializeWithStream>() {
            Ok(i) => i.Initialize(&stream, 0),
            Err(_) => handler
                .cast::<IInitializeWithFile>()
                .and_then(|i| i.Initialize(&HSTRING::from(file.0.as_os_str()), 0)),
        };
        eprintln!("DIAG control init {r:?}");
        let parent = CreateWindowExW(
            WS_EX_TOPMOST,
            w!("STATIC"),
            w!("control"),
            WS_POPUP | WS_VISIBLE | WS_CLIPCHILDREN,
            0,
            0,
            400,
            400,
            None,
            None,
            None,
            None,
        )
        .unwrap();
        pump_messages(Duration::from_millis(100));
        let rect = RECT {
            left: 0,
            top: 0,
            right: 400,
            bottom: 400,
        };
        let preview: IPreviewHandler = handler.cast().unwrap();
        eprintln!(
            "DIAG control SetWindow {:?}",
            preview.SetWindow(parent, &rect)
        );
        eprintln!("DIAG control DoPreview {:?}", preview.DoPreview());
        pump_messages(Duration::from_millis(3000));
        let child = GetWindow(parent, GW_CHILD);
        eprintln!("DIAG control child {child:?}");
        if let Ok(child) = child {
            eprintln!(
                "DIAG control px={:?} pending={}",
                pixel_at(child, 200, 200),
                GetUpdateRect(child, None, false).as_bool()
            );
        }
        eprintln!("DIAG control unload {:?}", preview.Unload());
        let _ = DestroyWindow(parent);
    }
}
