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
//! cargo test --test shell_e2e -- --ignored --test-threads=1 --skip installer
//! ```
//!
//! The `installer` test needs `target\installer\ArcThumb-Setup.exe` (see
//! the top of `installer/arcthumb.iss`), and it replaces, then removes, an
//! installed ArcThumb. `.github/workflows/ci.yml` runs it.

#![cfg(windows)]

use std::ffi::c_void;
use std::io::{Cursor, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{FreeLibrary, HMODULE, HWND, LPARAM, RECT, SIZE};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, DIB_RGB_COLORS, DeleteObject, GetDC, GetDIBits, GetPixel,
    HBITMAP, HGDIOBJ, ReleaseDC,
};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, CLSCTX_LOCAL_SERVER, COINIT, COINIT_APARTMENTTHREADED,
    COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize, IStream, STGM_READ,
};
use windows::Win32::System::LibraryLoader::LoadLibraryW;
use windows::Win32::System::Ole::IOleWindow;
use windows::Win32::UI::Shell::PropertiesSystem::IInitializeWithStream;
use windows::Win32::UI::Shell::{
    IPreviewHandler, IShellItemImageFactory, IThumbnailProvider, SHCreateItemFromParsingName,
    SHCreateMemStream, SHCreateStreamOnFileEx, SIIGBF_THUMBNAILONLY, WTS_ALPHATYPE,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DestroyWindow, DispatchMessageW, EnumWindows, GetClassNameW, GetWindowTextW,
    GetWindowThreadProcessId, IsWindow, IsWindowVisible, MSG, PM_REMOVE, PeekMessageW,
    TranslateMessage, WS_CLIPCHILDREN, WS_EX_TOPMOST, WS_POPUP, WS_VISIBLE,
};
use windows::core::{BOOL, HSTRING, IUnknown, Interface, Result, w};
use winreg::RegKey;
use winreg::enums::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE};

use arcthumb::association::{HandlerType, active_handler, handler_name};
use arcthumb::registry::{self, Scope};
use arcthumb::settings::{CoverMode, Settings};

use arcthumb::{CLSID_ARCTHUMB_PREVIEW, CLSID_ARCTHUMB_PROVIDER};

/// Cover colour used in every fixture.
const COVER_RGB: [u8; 3] = [220, 30, 40];

/// Colour of a page that is not the cover.
const PAGE_RGB: [u8; 3] = [20, 60, 200];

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

/// Puts the user's settings back when dropped.
struct RestoreSettings(Settings);

impl Drop for RestoreSettings {
    fn drop(&mut self) {
        if let Err(e) = self.0.save_to_registry() {
            eprintln!("could not restore the ArcThumb settings: {e}");
        }
    }
}

fn cover_png() -> Vec<u8> {
    png_of(COVER_RGB)
}

fn png_of([r, g, b]: [u8; 3]) -> Vec<u8> {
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

fn make_tar() -> Vec<u8> {
    let png = cover_png();
    let mut header = tar::Header::new_ustar();
    header.set_size(png.len() as u64);
    header.set_mode(0o644);
    let mut w = tar::Builder::new(Vec::new());
    w.append_data(&mut header, "01.png", png.as_slice())
        .expect("write entry");
    w.into_inner().expect("finish tar")
}

/// A RAR4 archive with one uncompressed image. No crate can write RAR,
/// so the blocks are put together by hand.
fn make_cbr() -> Vec<u8> {
    const NAME: &[u8] = b"01.png";
    let png = cover_png();
    let size = (png.len() as u32).to_le_bytes();

    let mut file = vec![0x74]; // file header
    file.extend(0x8000u16.to_le_bytes()); // flags: data follows
    file.extend((32 + NAME.len() as u16).to_le_bytes()); // header size
    file.extend(size); // packed
    file.extend(size); // unpacked
    file.push(2); // made on Windows
    file.extend(crc32fast::hash(&png).to_le_bytes());
    file.extend([0; 4]); // modification time
    file.extend([20, 0x30]); // needs RAR 2.0; stored
    file.extend((NAME.len() as u16).to_le_bytes());
    file.extend(0x20u32.to_le_bytes()); // attributes: archive
    file.extend(NAME);

    let main = [0x73, 0, 0, 13, 0, 0, 0, 0, 0, 0, 0];
    let end = [0x7B, 0, 0, 7, 0];
    // Every header starts with the low half of its CRC-32.
    let block = |header: &[u8]| {
        let crc = crc32fast::hash(header) as u16;
        [&crc.to_le_bytes(), header].concat()
    };
    [
        b"Rar!\x1A\x07\x00".to_vec(),
        block(&main),
        block(&file),
        png,
        block(&end),
    ]
    .concat()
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

/// A directory with the given files, deleted on drop. Unique per run for
/// the same reason as [`TempFile`].
struct TempDir(PathBuf);

impl TempDir {
    fn new(name: &str, files: &[(&str, &[u8])]) -> Self {
        let path =
            std::env::temp_dir().join(format!("arcthumb-e2e-{}-dir-{name}", std::process::id()));
        std::fs::create_dir_all(&path).expect("create directory");
        for (file, bytes) in files {
            std::fs::write(path.join(file), bytes).expect("write fixture");
        }
        Self(path)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Run the real `arcthumb-config.exe`, as the installer does.
fn arcthumb_config(args: &[&str]) {
    run(Path::new(env!("CARGO_BIN_EXE_arcthumb-config")), args);
}

/// Run a program to its end and expect it to succeed.
fn run(exe: &Path, args: &[&str]) {
    let status = Command::new(exe)
        .args(args)
        .status()
        .unwrap_or_else(|e| panic!("{}: {e}", exe.display()));
    assert!(
        status.success(),
        "{} {args:?} failed: {status}",
        exe.display()
    );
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
    let rgb = centre_of(hbmp, what);
    assert!(is_cover(rgb), "{what}: centre pixel is {rgb:?}");
}

/// Read the colour at the centre of `hbmp`, then free it.
fn centre_of(hbmp: HBITMAP, what: &str) -> [u8; 3] {
    colour_at(hbmp, what, 0.5, 0.5)
}

/// Read the colour at a point of `hbmp`, given as fractions from the top
/// left, then free it.
fn colour_at(hbmp: HBITMAP, what: &str, x: f32, y: f32) -> [u8; 3] {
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
    // The rows come bottom-up.
    let row = height - 1 - (height as f32 * y) as usize;
    let at = (row * width + (width as f32 * x) as usize) * 4;
    [pixels[at + 2], pixels[at + 1], pixels[at]]
}

fn is_cover(rgb: [u8; 3]) -> bool {
    is_close(rgb, COVER_RGB)
}

fn is_close(rgb: [u8; 3], expected: [u8; 3]) -> bool {
    rgb.iter().zip(expected).all(|(&a, b)| a.abs_diff(b) <= 8)
}

/// Create the registered thumbnail provider in this process and run it
/// on `bytes`.
fn provider_thumbnail(bytes: &[u8]) -> HBITMAP {
    let provider: IThumbnailProvider =
        unsafe { CoCreateInstance(&CLSID_ARCTHUMB_PROVIDER, None, CLSCTX_INPROC_SERVER) }
            .expect("CoCreateInstance");
    let init: IInitializeWithStream = provider.cast().expect("IInitializeWithStream");
    let stream: IStream = unsafe { SHCreateMemStream(Some(bytes)) }.expect("stream");

    let mut hbmp = HBITMAP::default();
    let mut alpha = WTS_ALPHATYPE(0);
    unsafe {
        init.Initialize(&stream, 0).expect("Initialize");
        provider
            .GetThumbnail(256, &mut hbmp, &mut alpha)
            .expect("GetThumbnail");
    }
    hbmp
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
// Installer helpers
// =============================================================================

/// Install silently, for all users or for the current one. Returns the
/// folder the registration points at.
fn run_setup(scope: Scope) -> PathBuf {
    let setup = Path::new(env!("CARGO_MANIFEST_DIR")).join("target/installer/ArcThumb-Setup.exe");
    let mode = match scope {
        Scope::PerMachine => "/ALLUSERS",
        Scope::PerUser => "/CURRENTUSER",
    };
    run(
        &setup,
        &["/VERYSILENT", "/SUPPRESSMSGBOXES", "/NORESTART", mode],
    );

    // Setup exits with 0 even when registering failed.
    let dll = registry::read_registered_dll_path(&[scope])
        .unwrap_or_else(|| panic!("setup {mode} did not register the DLL"));
    assert!(dll.is_file(), "{} is not there", dll.display());
    dll.parent().expect("install folder").to_path_buf()
}

/// A DLL loaded into this process until dropped.
struct Loaded(HMODULE);

impl Loaded {
    fn new(dll: &Path) -> Self {
        let name = HSTRING::from(dll.as_os_str());
        Self(unsafe { LoadLibraryW(&name) }.expect("load the installed DLL"))
    }
}

impl Drop for Loaded {
    fn drop(&mut self) {
        let _ = unsafe { FreeLibrary(self.0) };
    }
}

fn hive_of(scope: Scope) -> RegKey {
    RegKey::predef(match scope {
        Scope::PerMachine => HKEY_LOCAL_MACHINE,
        Scope::PerUser => HKEY_CURRENT_USER,
    })
}

/// The version shown under Settings > Apps.
fn installed_version(scope: Scope) -> String {
    // AppId from installer/arcthumb.iss.
    hive_of(scope)
        .open_subkey(
            r"Software\Microsoft\Windows\CurrentVersion\Uninstall\{DFE16BE0-6554-4F21-BB11-51601FD3FEC8}_is1",
        )
        .and_then(|key| key.get_value("DisplayVersion"))
        .expect("read DisplayVersion")
}

fn run_uninstaller(dir: &Path) {
    run(
        &dir.join("unins000.exe"),
        &["/VERYSILENT", "/SUPPRESSMSGBOXES", "/NORESTART"],
    );
    // It hands over to a copy of itself, so the folder goes away late.
    assert!(
        wait_until(|| !dir.exists()),
        "{} is still there after uninstalling",
        dir.display()
    );
}

fn wait_until(mut done: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + Duration::from_secs(60);
    while !done() {
        if Instant::now() > deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    true
}

/// Kills the process on drop.
struct Running(Child);

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Start the settings GUI and wait for its window.
fn open_settings(exe: &Path) -> Running {
    let mut gui = Running(Command::new(exe).spawn().expect("spawn arcthumb-config"));
    let opened = wait_until(|| {
        if let Some(status) = gui.0.try_wait().expect("try_wait") {
            panic!("arcthumb-config exited at start: {status}");
        }
        windows_of(gui.0.id())
            .iter()
            // "#32770" is a message box, which is how it reports that the
            // GUI could not start.
            .any(|(class, title)| class != "#32770" && title.starts_with("ArcThumb"))
    });
    assert!(
        opened,
        "no settings window; found {:?}",
        windows_of(gui.0.id())
    );
    gui
}

/// Class and title of every visible top-level window of a process.
fn windows_of(pid: u32) -> Vec<(String, String)> {
    unsafe extern "system" fn collect(hwnd: HWND, found: LPARAM) -> BOOL {
        let (pid, windows) = unsafe { &mut *(found.0 as *mut (u32, Vec<(String, String)>)) };
        let mut owner = 0;
        unsafe { GetWindowThreadProcessId(hwnd, Some(&mut owner)) };
        if owner == *pid && unsafe { IsWindowVisible(hwnd) }.as_bool() {
            let (mut class, mut title) = ([0; 256], [0; 256]);
            let class_len = unsafe { GetClassNameW(hwnd, &mut class) } as usize;
            let title_len = unsafe { GetWindowTextW(hwnd, &mut title) } as usize;
            windows.push((
                String::from_utf16_lossy(&class[..class_len]),
                String::from_utf16_lossy(&title[..title_len]),
            ));
        }
        true.into()
    }
    let mut found = (pid, Vec::new());
    unsafe { EnumWindows(Some(collect), LPARAM(&raw mut found as isize)) }.expect("EnumWindows");
    found.1
}

// =============================================================================
// Tests
// =============================================================================

/// The settings window asks Windows which handler it uses for a type.
/// Checks the answers with ArcThumb in place and with another program's
/// handler, bound to the extension or to the file type's ProgID.
#[test]
#[ignore = "changes the machine's shell registration"]
fn windows_reports_the_handler_in_use() {
    const OTHER: &str = "{A7C0DE00-1111-4222-8333-44445555AAAA}";
    const PROGID: &str = "ArcThumbE2E.Other";
    const IID: &str = "{E357FCCD-A995-4576-B01F-234630154E96}";
    let classes = RegKey::predef(HKEY_LOCAL_MACHINE)
        .open_subkey_with_flags(r"Software\Classes", winreg::enums::KEY_ALL_ACCESS)
        .expect("open HKLM classes");

    let _registered = Registered::new();
    for ext in registry::EXTENSIONS {
        for (handler, clsid) in [
            (HandlerType::Thumbnail, registry::CLSID_STR),
            (HandlerType::Preview, registry::PREVIEW_CLSID_STR),
        ] {
            let active = active_handler(ext, handler).unwrap_or_default();
            assert!(
                active.eq_ignore_ascii_case(clsid),
                "{ext} {handler:?}: {active:?}"
            );
        }
    }

    let (class, _) = classes.create_subkey(format!("CLSID\\{OTHER}")).unwrap();
    class.set_value("", &"Other Viewer").unwrap();
    assert_eq!(handler_name(OTHER).as_deref(), Some("Other Viewer"));

    // Another program takes the slot of the extension.
    let slot = format!(r".cb7\ShellEx\{IID}");
    let (key, _) = classes.create_subkey(&slot).unwrap();
    key.set_value("", &OTHER).unwrap();
    let by_extension = active_handler(".cb7", HandlerType::Thumbnail);
    key.set_value("", &registry::CLSID_STR).unwrap();

    // Another program binds the ProgID instead. ArcThumb's slot stays.
    let (progid, _) = classes
        .create_subkey(format!(r"{PROGID}\ShellEx\{IID}"))
        .unwrap();
    progid.set_value("", &OTHER).unwrap();
    let (ext, _) = classes.create_subkey(".cbt").unwrap();
    let previous = ext.get_value::<String, _>("").ok();
    ext.set_value("", &PROGID).unwrap();
    let by_progid = active_handler(".cbt", HandlerType::Thumbnail);

    match previous {
        Some(previous) => ext.set_value("", &previous).unwrap(),
        None => ext.delete_value("").unwrap(),
    }
    classes.delete_subkey_all(PROGID).unwrap();
    classes
        .delete_subkey_all(format!("CLSID\\{OTHER}"))
        .unwrap();

    assert_eq!(by_extension.as_deref(), Some(OTHER));
    assert_eq!(by_progid.as_deref(), Some(OTHER));
}

/// The release build, packed and installed the way users get it.
#[test]
#[ignore = "installs and uninstalls ArcThumb"]
fn installer_installs_upgrades_and_uninstalls() {
    let _com = Apartment::enter(COINIT_APARTMENTTHREADED);

    for scope in [Scope::PerUser, Scope::PerMachine] {
        let dir = run_setup(scope);
        let config = dir.join("arcthumb-config.exe");
        assert_eq!(installed_version(scope), env!("CARGO_PKG_VERSION"));
        for other in Scope::ALL.iter().filter(|&&s| s != scope) {
            assert!(
                !registry::is_clsid_registered(*other),
                "{scope:?} setup also registered {other:?}"
            );
        }
        assert!(registry::is_preview_handler_listed(scope), "{scope:?}");
        drop(open_settings(&config));

        // Upgrading keeps what the user switched off.
        let scope_arg = match scope {
            Scope::PerUser => "user",
            Scope::PerMachine => "machine",
        };
        assert!(registry::is_folders_enabled(scope), "{scope:?}");
        run(&config, &["--apply-shell", scope_arg, "-.cbz", "-folders"]);
        // Explorer has the DLL loaded for as long as it runs. That must
        // stop neither the upgrade nor the uninstaller below.
        let _in_use = Loaded::new(&dir.join("arcthumb.dll"));
        // Nor must an open settings window. Setup has to leave it alone:
        // looking for it with Windows' Restart Manager could freeze the
        // machine (see CloseApplications in arcthumb.iss).
        let mut settings = open_settings(&config);
        run_setup(scope);
        assert!(
            settings.0.try_wait().expect("try_wait").is_none(),
            "{scope:?}: the upgrade closed the settings window"
        );
        assert!(config.is_file(), "{scope:?}: no settings program");
        assert!(
            dir.join("arcthumb-config.old1.exe").is_file(),
            "{scope:?}: the program in use was not moved aside"
        );
        drop(settings);
        assert!(
            !registry::is_folders_enabled(scope),
            "{scope:?}: the upgrade switched folders back on"
        );
        assert!(
            !registry::is_extension_registered(scope, ".cbz"),
            "{scope:?}: the upgrade switched .cbz back on"
        );
        assert!(registry::is_extension_registered(scope, ".epub"));

        // An elevated process ignores a per-user COM registration, so
        // only the per-machine one can be tried here.
        if scope == Scope::PerMachine {
            let file = TempFile::new("installed.epub", &make_epub());
            let hbmp = shell_thumbnail(&file.0).expect("thumbnail from the installed DLL");
            assert_shows_cover(hbmp, "installed");
            // The host process lets go of the DLL when it has been idle.
            let dll = dir.join("arcthumb.dll");
            assert!(
                wait_until(|| std::fs::File::options().write(true).open(&dll).is_ok()),
                "arcthumb.dll stays in use"
            );
        }

        run(&config, &["--apply-shell", scope_arg, "+folders"]);
        // "Register again" in the Diagnosis tab, after the DLL has moved.
        let folder_dll = hive_of(scope)
            .open_subkey_with_flags(
                format!(
                    r"Software\Classes\CLSID\{}\InprocServer32",
                    registry::FOLDER_CLSID_STR
                ),
                winreg::enums::KEY_READ | winreg::enums::KEY_WRITE,
            )
            .expect("open the folder handler");
        folder_dll.set_value("", &r"C:\moved\arcthumb.dll").unwrap();
        run(&config, &["--apply-shell", scope_arg, "+provider"]);
        let repaired: String = folder_dll.get_value("").unwrap();
        assert_eq!(Path::new(&repaired), dir.join("arcthumb.dll"), "{scope:?}");
        drop(folder_dll);

        run_uninstaller(&dir);
        assert!(!registry::is_folders_enabled(scope), "{scope:?}");
        assert!(
            !registry::is_clsid_registered(scope),
            "{scope:?}: CLSID left"
        );
        assert!(!registry::is_preview_handler_listed(scope), "{scope:?}");
        for ext in registry::EXTENSIONS {
            assert!(
                !registry::is_extension_registered(scope, ext),
                "{scope:?}: {ext} left"
            );
        }
    }
}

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
    for (name, bytes) in [
        ("book.cbz", make_cbz()),
        ("book.cbr", make_cbr()),
        ("photos.tar", make_tar()),
        ("book.epub", make_epub()),
    ] {
        let file = TempFile::new(name, &bytes);
        let hbmp = shell_thumbnail(&file.0).unwrap_or_else(|e| panic!("{name}: {e}"));
        assert_shows_cover(hbmp, name);
    }
}

/// Windows puts pictures on folder icons, but not from archives it opens
/// as folders. ArcThumb adds those and must not disturb the others.
#[test]
#[ignore = "changes the machine's shell registration"]
fn folders_show_an_image_from_their_archives() {
    let _com = Apartment::enter(COINIT_APARTMENTTHREADED);
    // A point inside the picture and above the folder's front flap.
    let picture = |dir: &Path, what: &str| {
        let hbmp = shell_thumbnail(dir).unwrap_or_else(|e| panic!("{what}: {e}"));
        colour_at(hbmp, what, 0.5, 0.35)
    };
    let zip = make_cbz();
    let no_images = zip_of(&[("readme.txt", b"hello")]);
    let page = png_of(PAGE_RGB);

    // Control: Windows alone shows no picture here.
    let control = TempDir::new("control", &[("a.zip", &zip)]);
    let plain = picture(&control.0, "control");
    assert!(!is_cover(plain), "got a picture without ArcThumb");

    let _registered = Registered::new();
    for (name, archive) in [
        ("a.zip", &zip),
        ("a.rar", &make_cbr()),
        ("a.tar", &make_tar()),
    ] {
        let dir = TempDir::new(name, &[(name, archive), ("notes.txt", b"hello")]);
        let rgb = picture(&dir.0, name);
        assert!(is_cover(rgb), "{name}: {rgb:?}");
    }

    let dir = TempDir::new("second", &[("1.zip", &no_images), ("2.zip", &zip)]);
    let rgb = picture(&dir.0, "second");
    assert!(is_cover(rgb), "first archive without images: {rgb:?}");

    // Everything else looks the way Windows draws it.
    let dir = TempDir::new("mixed", &[("a.zip", &zip), ("b.png", &page)]);
    let rgb = picture(&dir.0, "mixed");
    assert!(is_close(rgb, PAGE_RGB), "picture next to the ZIP: {rgb:?}");
    let dir = TempDir::new("empty-zip", &[("a.zip", &no_images)]);
    let rgb = picture(&dir.0, "empty-zip");
    assert!(is_close(rgb, plain), "no images: {rgb:?}, not {plain:?}");
}

/// The provider is registered as apartment-threaded. When a
/// multithreaded host creates it, COM must place it in an STA and
/// marshal the calls.
#[test]
#[ignore = "changes the machine's shell registration"]
fn thumbnail_provider_works_from_mta() {
    let _registered = Registered::new();
    let _com = Apartment::enter(COINIT_MULTITHREADED);
    assert_shows_cover(provider_thumbnail(&make_cbz()), "MTA");
}

/// The shell keeps the process that hosts the provider alive between
/// files. A setting changed in the GUI has to reach it anyway.
#[test]
#[ignore = "changes the machine's shell registration"]
fn changed_settings_apply_to_the_next_thumbnail() {
    let _registered = Registered::new();
    let _com = Apartment::enter(COINIT_APARTMENTTHREADED);
    let before = Settings::load_from_registry();
    let _restore = RestoreSettings(before);
    let book = zip_of(&[("01.png", &png_of(PAGE_RGB)), ("cover.png", &cover_png())]);

    for (cover_mode, expected) in [
        (CoverMode::Prefer, COVER_RGB),
        (CoverMode::Ignore, PAGE_RGB),
    ] {
        Settings {
            cover_mode,
            ..Settings::default()
        }
        .save_to_registry()
        .expect("save settings");
        let rgb = centre_of(provider_thumbnail(&book), "settings");
        assert!(
            is_close(rgb, expected),
            "{cover_mode:?}: centre pixel is {rgb:?}"
        );
    }
}

/// Drive the preview handler the way Explorer's preview pane does: COM
/// starts it in the `prevhost.exe` surrogate and it draws into a window
/// that belongs to us.
#[test]
#[ignore = "changes the machine's shell registration"]
fn preview_pane_shows_cover() {
    check_preview_pane("one.cbz", &make_cbz(), &[(200, 200, COVER_RGB)]);
}

/// RAR is the one format that goes through a temp file, and
/// `prevhost.exe` has fewer rights than Explorer.
#[test]
#[ignore = "changes the machine's shell registration"]
fn preview_pane_shows_cover_of_rar() {
    check_preview_pane("one.cbr", &make_cbr(), &[(200, 200, COVER_RGB)]);
}

/// All but the first image are read on another thread, through a stream
/// that lives in this process. Only a real `prevhost.exe` shows whether
/// that works.
#[test]
#[ignore = "changes the machine's shell registration"]
fn preview_pane_lists_images() {
    let _restore = RestoreSettings(Settings::load_from_registry());
    Settings::default()
        .save_to_registry()
        .expect("save settings");
    let (first, second) = (cover_png(), png_of(PAGE_RGB));
    let zip = zip_of(&[("01.png", &first), ("02.png", &second), ("03.png", &first)]);
    // Three columns, each about 120 pixels wide.
    let tiles = [
        (65, 65, COVER_RGB),
        (190, 65, PAGE_RGB),
        (315, 65, COVER_RGB),
    ];
    check_preview_pane("list.zip", &zip, &tiles);
}

/// Preview the file and wait until every point (x, y) of the pane has the
/// expected colour.
fn check_preview_pane(name: &str, bytes: &[u8], expected: &[(i32, i32, [u8; 3])]) {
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
    let file = TempFile::new(name, bytes);
    let path = HSTRING::from(file.0.as_os_str());
    let stream: IStream =
        unsafe { SHCreateStreamOnFileEx(&path, STGM_READ.0, 0, false, None) }.expect("stream");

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
    for &(x, y, colour) in expected {
        let rgb = loop {
            pump_messages(Duration::from_millis(100));
            let rgb = pixel_at(child, x, y);
            if is_close(rgb, colour) || Instant::now() > deadline {
                break rgb;
            }
        };
        assert!(is_close(rgb, colour), "{name}: pixel {x},{y} is {rgb:?}");
    }

    unsafe { preview.Unload().expect("Unload") };
    assert!(
        !unsafe { IsWindow(Some(child)) }.as_bool(),
        "Unload left the preview window behind"
    );
    unsafe {
        let _ = DestroyWindow(parent);
    }
}

/// The commands the installer and uninstaller run, on the real registry
/// and the real `%TEMP%`.
#[test]
#[ignore = "changes the machine's shell registration"]
fn uninstall_removes_registration_and_temp_files_but_keeps_settings() {
    let pid = std::process::id();
    let marker = format!("E2eMarker{pid}");
    let (settings, _) = RegKey::predef(HKEY_CURRENT_USER)
        .create_subkey(r"Software\ArcThumb")
        .expect("open settings key");
    settings.set_value(&marker, &1u32).expect("write marker");

    arcthumb_config(&["--install", "--scope", "user"]);
    assert!(
        registry::is_clsid_registered(Scope::PerUser),
        "not registered"
    );

    // Named like a spooled RAR that a killed process left behind.
    let orphan = TempFile(std::env::temp_dir().join(format!("arcthumb_{pid}_0_0.rar")));
    std::fs::write(&orphan.0, b"x").expect("write orphan");
    let unrelated = TempFile::new("unrelated.rar", b"x");

    arcthumb_config(&["--uninstall"]);

    let kept: std::io::Result<u32> = settings.get_value(&marker);
    let _ = settings.delete_value(&marker);
    assert!(
        !registry::is_clsid_registered(Scope::PerUser),
        "still registered"
    );
    assert!(!orphan.0.exists(), "the leftover temp file is still there");
    assert!(unrelated.0.exists(), "an unrelated temp file was deleted");
    assert!(kept.is_ok(), "the user's settings were deleted");
}
