# ArcThumb

![ArcThumb](assets/thumbnail.jpg)

[![License: MIT OR Apache-2.0](https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-blue.svg)](#license)
[![Version](https://img.shields.io/github/v/release/citrussoda-com/ArcThumb?label=version&color=green)](https://github.com/citrussoda-com/ArcThumb/releases)
[![Platform: Windows 10/11](https://img.shields.io/badge/platform-Windows%2010%2F11-lightgrey.svg)](#)

A Windows Explorer shell extension that shows cover thumbnails and preview-pane previews for archive files (ZIP, RAR, 7Z, TAR, CBZ, CBR, CB7, CBT) and ebooks (EPUB, FB2, MOBI, AZW, AZW3).

ArcThumb is inspired by [CBXShell](https://github.com/T800G/CBXShell) and [DarkThumbs](https://github.com/fire-eggs/DarkThumbs), rewritten in Rust with WebP support and Windows 10/11 as the baseline.

![Explorer showing ArcThumb-generated thumbnails for archives and EPUB files](assets/explorer.png)

## Support

ArcThumb is free and maintained in my spare time. If it saved you some clicking around, a small tip helps me keep at it:

- [GitHub Sponsors](https://github.com/sponsors/citrussoda-com) for one-off or monthly support
- [Buy Me a Coffee](https://buymeacoffee.com/citrus.soda) for a quick one-time tip

No pressure. Starring the repo or sending a clear bug report is worth just as much.

## What it does

- Shows the first image (or the cover, if one is identifiable) from an archive as the file's thumbnail in Explorer.
- For ebooks, parses the format-specific metadata so the right cover is picked instead of an arbitrary embedded image. EPUB uses the OPF manifest, FB2 uses the `<coverpage>` reference, and MOBI/AZW/AZW3 use the EXTH 201 CoverOffset record.
- Shows an image on folders that hold ZIP, RAR, 7Z or TAR files, the way Windows does for folders of pictures.
- Lists the images inside an archive in Explorer's preview pane (`Alt+P`), so you can see what it holds without opening it. Click one to enlarge it. Ebooks show their cover. If there is nothing to show, the pane says why, for example that the archive is protected by a password.
- Can bake an identification overlay into archive thumbnails — a format-coloured border and a corner label (`CBZ`, `EPUB`, …) — so archives stand out from plain images. Off by default.
- Provides a small configuration GUI (`arcthumb-config.exe`) for toggling extensions, sort order, cover-name preference, folder images, the preview pane, the identification overlay, and the UI language.
- Installs per-user under `%LOCALAPPDATA%\Programs\ArcThumb` by default with no admin rights. Run the installer elevated to install machine-wide under `%ProgramFiles%\ArcThumb` instead — required when Explorer runs at high integrity, such as Windows Sandbox.
- Wraps every COM entry point in `catch_unwind`, so a panic in the decoder cannot crash Explorer or `prevhost.exe`.

## Supported formats

### Containers

| Extension | Type | Notes |
|---|---|---|
| `.zip`, `.cbz` | ZIP / Comic Book ZIP | |
| `.rar`, `.cbr` | RAR / Comic Book RAR | |
| `.7z`, `.cb7`  | 7-Zip / Comic Book 7z | |
| `.tar`, `.cbt` | TAR / Comic Book TAR | uncompressed only, not `.tar.gz` |
| `.epub`        | EPUB 2 / EPUB 3 | OPF manifest |
| `.fb2`         | FictionBook 2 | inline base64 binaries |
| `.mobi`, `.azw`, `.azw3` | Amazon Kindle | EXTH 201 CoverOffset |

### Image formats inside archives

JPEG, PNG, GIF, BMP, TIFF, ICO, WebP, JPEG XL, AVIF, and HEIC. Each format can be individually enabled or disabled in the configuration GUI. SVG is not supported.

JPEG XL decoding uses [jxl-rs](https://github.com/libjxl/jxl-rs), the pure-Rust decoder from the JPEG XL project that Chrome and Firefox also ship. It is compiled in by default and costs about 2.3 MB of DLL.

AVIF decoding uses [rav1d](https://github.com/memorysafety/rav1d), the Rust port of the dav1d decoder, also compiled in by default. `cargo build --release --no-default-features` leaves out both.

HEIC images are decoded by Windows, which needs two extensions from Microsoft Store: [HEIF Image Extensions](https://apps.microsoft.com/detail/9PMMSR1CGPWG) (free) and [HEVC Video Extensions](https://apps.microsoft.com/detail/9NMZLZ57R3T7) (paid). Many PCs already have them. If any are missing, the configuration GUI lists them with links to their Store pages, and ArcThumb prefers the other images in the archive.

## Installing

Download `ArcThumb-Setup.exe` from [Releases](https://github.com/citrussoda-com/ArcThumb/releases) and run it. It installs the x64 or the ARM64 build, whichever fits your PC. By default the installer is per-user, so Windows will not prompt for admin rights. Right-click the installer and choose **Run as administrator** (or accept the UAC dialog) to install machine-wide instead — required when Explorer runs at high integrity, such as Windows Sandbox or some enterprise lockdowns. New files get thumbnails immediately. The preview pane is enabled by default; press `Alt+P` in Explorer to open it.

To uninstall, use **Settings → Apps → Installed apps**, find `ArcThumb`, and remove it. The program files, the shell extension's registry entries, and any temporary files left by an interrupted RAR thumbnail are removed. Your settings stay in `HKCU\Software\ArcThumb`, so reinstalling picks them up again. To remove them as well, run this in PowerShell after uninstalling:

```powershell
Remove-Item -Path 'HKCU:\Software\ArcThumb' -Recurse
```

## Configuration

Open **ArcThumb Configuration** from the Start menu.

![ArcThumb Configuration dialog with extension toggles, sort order, cover preference and the Regenerate thumbnails button](assets/screenshot.png)

- **Enabled extensions** turns ArcThumb on or off per file extension, for both the thumbnail and the preview pane. If another program's handler was registered for an extension, ArcThumb puts it back when you turn that extension off or uninstall.
- **Image formats used for thumbnails** chooses which image formats (JPEG, PNG, GIF, BMP, TIFF, WebP, ICO, JPEG XL, AVIF, HEIC) are eligible when picking a thumbnail from inside an archive. Disabling a format causes ArcThumb to skip files with that extension. This setting does not affect ebooks (EPUB, FB2, MOBI), which use their own metadata to locate the cover.
- **Sort order** decides which image counts as "the first one" inside an archive. Natural sort treats `page2.jpg` as smaller than `page10.jpg`. Alphabetical does the opposite. Natural is the default and is usually what you want for numbered images.
- **Cover image** controls how ArcThumb treats files named `cover.*`, `folder.*`, `thumb.*`, `thumbnail.*`, or `front.*` (matched without regard to case). *Use cover if present, else first page* is the default: it picks one of those names when the archive has one and otherwise falls back to sort order. *Cover only* uses one of those names and shows no thumbnail at all when none exists, so an unrelated ZIP that happens to contain a stray image keeps the plain archive icon instead of borrowing it as a cover. *Always use first page* ignores the names and takes the first image by sort order.
- **Show an image from the archives inside on folders** puts an archive's thumbnail on the icon of the folder it is in. The first archive by name that has a thumbnail is used, among the enabled extensions. Folders that also hold pictures, videos or other files Windows can show keep the image Windows picks, and folders with their own icon keep that. Folders of CBZ or EPUB files get their image from Windows even with this off.
- **Enable preview pane** is a single switch that registers or unregisters the `IPreviewHandler` for every enabled extension at once.
- The dropdown below it chooses what the pane shows for an archive with several images. *List of images* is the default. *Cover and a small list of images* puts the cover on top. *Cover only* shows the same image as the thumbnail. The list holds the first 300 images. In a RAR or a solid 7z the images have to be unpacked in order, so the later ones take longer to appear. Ebooks always show just their cover.
- **Mark archives with a coloured border** draws a frame around the thumbnail, coloured by format family (one colour for compressed archives, another for ebooks). It makes an archive cover easy to tell apart from a plain image.
- **Mark archives with a format label** bakes a small `CBZ` / `EPUB` / … tag into the bottom-right corner. The label uses the file's extension when ArcThumb can read it and otherwise falls back to the detected format, so a `.cbz` reads "CBZ" but a renamed archive still gets a sensible tag. The label is dropped on very small icons where it would be unreadable; the border stays.
- **Show the overlay on these file types** picks which extensions get the border and label. Every extension is ticked by default. Untick one to leave its thumbnails bare, for example `.mobi` and `.azw` when another app already puts its own badge on them. The list only narrows the two options above and is greyed out while both are off.
- **Language** lists Automatic plus every language ArcThumb ships with (English and Japanese so far; see [Translating](#translating) to add one). Automatic follows the Windows display language. Picking one stores its tag (for example `ja`) in `HKCU\Software\ArcThumb\Language`, and the change shows up the next time the window is opened.

Both overlay options are off by default. The plain cover thumbnails shown at the top of this page are what you get out of the box; turning the overlay on changes how every archive thumbnail looks:

![The same Explorer folder with the identification overlay enabled: each archive has a format-coloured border and a corner label such as ZIP, RAR, or EPUB](assets/explorer_with_overlay.png)

Because Explorer caches the rendered bitmap, a new overlay setting only takes effect once the cached thumbnails are rebuilt. Use **Regenerate thumbnails** after changing any of them.

Apply takes effect immediately. There is no service to restart.

## Building from source

You need a stable Rust toolchain (2024 edition) and the *Desktop development with C++* workload from Visual Studio Build Tools. To build the installer you also need [Inno Setup 6](https://jrsoftware.org/isinfo.php).

```sh
git clone https://github.com/citrussoda-com/ArcThumb.git
cd ArcThumb

cargo build --release                          # DLL + config GUI

target\release\arcthumb-config.exe --install   # register (HKLM if elevated, otherwise HKCU)
target\release\arcthumb-config.exe --uninstall # undo (cleans both hives best-effort)

iscc installer\arcthumb.iss                    # build the installer
# output: target\installer\ArcThumb-Setup.exe
```

The published installer also carries an ARM64 build, because Explorer on Windows on ARM can only load ARM64 shell extensions. To build that one, add the ARM64 MSVC build tools in the Visual Studio Installer, then:

```sh
rustup target add aarch64-pc-windows-msvc
cargo build --release --target aarch64-pc-windows-msvc
iscc /DArm64 installer\arcthumb.iss            # needs the x64 build from above too
```

### Reinstalling after a DLL change

`arcthumb.dll` runs inside `explorer.exe`, the `dllhost.exe` COM
Surrogate, and (when the preview pane is open) `prevhost.exe`. While
any of those have it loaded, Windows refuses to overwrite the file
and the installer falls back to "queue for next reboot". The COM
Surrogate is the easiest one to forget — it can stay resident for
several minutes after the last thumbnail request.

The reliable way to refresh both binaries during local development:

```powershell
# 1. Build the new DLL + config GUI, then re-bundle the installer.
#    Skip step (b) and you'll be running an installer that contains
#    the previous build's exe.
cargo build --release                                        # (a)
iscc installer\arcthumb.iss                                  # (b)

# 2. Release every host process that holds the old DLL.
Stop-Process -Name explorer -Force -ErrorAction SilentlyContinue
Stop-Process -Name dllhost  -Force -ErrorAction SilentlyContinue
Stop-Process -Name prevhost -Force -ErrorAction SilentlyContinue

# 3. Run the freshly built installer. Same AppId, so it upgrades
#    the existing install in place. Tick "Launch ArcThumb
#    Configuration" on the Finish page.
.\target\installer\ArcThumb-Setup.exe

# 4. Bring Explorer back if the installer didn't already.
Start-Process explorer
```

If steps 1-4 still leave you with the old GUI or "file in use" errors,
the install state is wedged. To recover:

```powershell
# Kill the host processes again, then nuke the install dir by hand.
Stop-Process -Name explorer -Force -ErrorAction SilentlyContinue
Stop-Process -Name dllhost  -Force -ErrorAction SilentlyContinue
Stop-Process -Name prevhost -Force -ErrorAction SilentlyContinue
Remove-Item -Path "$env:LOCALAPPDATA\Programs\ArcThumb" -Recurse -Force -ErrorAction SilentlyContinue

# Belt-and-braces registry cleanup (the uninstaller normally handles
# this, but if it errored mid-run there can be leftovers).
Remove-Item -Path "HKCU:\Software\Classes\CLSID\{0F4F5659-D383-4945-A534-01E1EED1D23F}" -Recurse -Force -ErrorAction SilentlyContinue
Remove-Item -Path "HKCU:\Software\Classes\CLSID\{8C7C1E5F-3D4A-4E2B-9F1A-7B5D6E8F9A0C}" -Recurse -Force -ErrorAction SilentlyContinue
Remove-Item -Path "HKCU:\Software\Classes\CLSID\{62484A13-92B3-495B-9D22-C4DF373E55B7}" -Recurse -Force -ErrorAction SilentlyContinue
Remove-Item -Path "HKCU:\Software\Classes\Directory\ShellEx\{E357FCCD-A995-4576-B01F-234630154E96}" -Recurse -Force -ErrorAction SilentlyContinue
Remove-ItemProperty -Path "HKCU:\Software\Microsoft\Windows\CurrentVersion\PreviewHandlers" -Name "{8C7C1E5F-3D4A-4E2B-9F1A-7B5D6E8F9A0C}" -ErrorAction SilentlyContinue

Start-Process explorer
.\target\installer\ArcThumb-Setup.exe
```

If even that fails, **sign out and back in** — that guarantees every
per-user `dllhost.exe` (and any other stragglers) is torn down.

### Tests

```sh
cargo test
cargo llvm-cov --summary-only
```

### Testing the update / donation dialogs

The config GUI checks for updates on startup and shows a donation prompt after a version upgrade. The environment variable `ARCTHUMB_FAKE_VERSION` overrides the compiled-in version at runtime, so you can test both dialogs without rebuilding.

```powershell
# --- Update notification dialog ---
# Pretend the running build is v0.0.1 so the latest GitHub release
# (v0.2.0) looks like a new version.
$env:ARCTHUMB_FAKE_VERSION = "0.0.1"
Remove-ItemProperty -Path 'HKCU:\Software\ArcThumb' -Name 'LastUpdateCheck' -ErrorAction SilentlyContinue
Remove-ItemProperty -Path 'HKCU:\Software\ArcThumb' -Name 'SkippedVersion' -ErrorAction SilentlyContinue
target\release\arcthumb-config.exe

# --- Donation prompt dialog ---
# Set LastSeenVersion older than the current build so the app thinks
# the user just upgraded.
Remove-Item Env:\ARCTHUMB_FAKE_VERSION -ErrorAction SilentlyContinue
Set-ItemProperty -Path 'HKCU:\Software\ArcThumb' -Name 'LastSeenVersion' -Value '0.1.0' -Type String
Set-ItemProperty -Path 'HKCU:\Software\ArcThumb' -Name 'DonationDismissed' -Value 0 -Type DWord
Set-ItemProperty -Path 'HKCU:\Software\ArcThumb' -Name 'DonationSkipCount' -Value 0 -Type DWord
target\release\arcthumb-config.exe
```

To disable the update check entirely:

```powershell
Set-ItemProperty -Path 'HKCU:\Software\ArcThumb' -Name 'UpdateCheckEnabled' -Value 0 -Type DWord
```

### Translating

The config GUI's strings are plain English `@tr("...")` literals in `ui/main.slint`. Translations are gettext `.po` files under `lang/`, compiled into `arcthumb-config.exe` at build time by `build.rs`, so a translation needs no code and no extra tools to build. Slint's own gettext backend does not work on Windows, which is why the catalogs are bundled instead of loaded at runtime.

```
lang/
  arcthumb.pot                 template with every string
  ja/LC_MESSAGES/arcthumb.po   Japanese
```

To add a language:

1. Copy `lang/arcthumb.pot` to `lang/<tag>/LC_MESSAGES/arcthumb.po`, where `<tag>` is the language part of a BCP 47 tag (`fr`, `de`, `zh`). Fill in the header's `Language:` line and the `msgstr` entries. Any editor works; [Poedit](https://poedit.net/) is a comfortable one. Keep `{}` placeholders as they are.
2. Add the language's name in its own language to `NATIVE_NAMES` in `src/bin/arcthumb-config/locale.rs`. That is what the dropdown shows. `cargo test` fails with a pointer to this table if it is missing.
3. `cargo build` and open `arcthumb-config.exe`. The new language appears in the dropdown and is picked automatically when it matches the Windows display language.

An entry left with an empty `msgstr` shows the English text, so a partial translation is fine to ship. Entries marked `fuzzy` are treated as untranslated.

After changing strings in `main.slint`, regenerate the template and merge it into the existing catalogs (`msgmerge` is part of gettext; on Windows, `winget install gettext` or Poedit's "Update from POT"):

```powershell
cargo install slint-tr-extractor --locked
slint-tr-extractor -d arcthumb --package-name ArcThumb --no-default-translation-context -o lang/arcthumb.pot ui/main.slint
msgmerge --update lang/ja/LC_MESSAGES/arcthumb.po lang/arcthumb.pot
```

`--no-default-translation-context` matches the `DefaultTranslationContext::None` setting in `build.rs`; without it the catalogs would need a `msgctxt` on every entry.

### Regenerating the icon

If you change `assets/icon.png`, run `cargo run --example make_icon` to rebuild the multi-resolution `assets/icon.ico` that gets embedded into the DLL and the config exe.

## Troubleshooting

Start with the **Diagnosis** tab of the configuration GUI (Start menu → ArcThumb Configuration). It checks ArcThumb's registration, file types another program has taken over, the preview pane and Windows' own thumbnail setting, and offers a repair where there is one. If only some files are affected, choose one there: ArcThumb makes its thumbnail on the spot and tells you if Windows blocks its preview because it was downloaded from the internet. **Copy result** gives you a summary to paste into a bug report.

### Thumbnails don't update after installing

Windows caches thumbnails in `thumbcache_*.db`, including the "this file has no thumbnail" answer. If you opened a folder of archives before installing ArcThumb, the cached negative result will keep showing instead of the new thumbnail. The easiest fix is the **Regenerate thumbnails** button in the configuration GUI (Start menu → ArcThumb Configuration). It does the equivalent of:

```powershell
Stop-Process -Name explorer -Force
Stop-Process -Name dllhost  -Force -ErrorAction SilentlyContinue
Remove-Item "$env:LOCALAPPDATA\Microsoft\Windows\Explorer\thumbcache_*.db" -Force -ErrorAction SilentlyContinue
Remove-Item "$env:LOCALAPPDATA\Microsoft\Windows\Explorer\iconcache_*.db" -Force -ErrorAction SilentlyContinue
Start-Process explorer
```

You only need to do this once after the first install. New files are not affected.

### The preview pane is empty

Check that **Enable preview pane** is on in the config GUI, and that Explorer's preview pane is actually visible (`Alt+P` or **View → Preview pane**). If both are on and the pane is still empty, kill `prevhost.exe` from Task Manager and reselect the file. The surrogate process sometimes holds onto a stale handler.

### Debug logging

Set `ARCTHUMB_LOG=1` in your user environment and ArcThumb writes a trace to `%TEMP%\arcthumb.log`:

```powershell
[System.Environment]::SetEnvironmentVariable("ARCTHUMB_LOG", "1", "User")
# Restart Explorer, then:
Get-Content "$env:TEMP\arcthumb.log"
```

## How it's put together

ArcThumb ships three COM classes inside one DLL:

| Class | CLSID | Purpose |
|---|---|---|
| `ArcThumbProvider` | `{0F4F5659-...}` | `IThumbnailProvider`, hosted in the `dllhost.exe` COM Surrogate |
| `ArcThumbPreviewHandler` | `{8C7C1E5F-...}` | `IPreviewHandler`, hosted in `prevhost.exe` |
| `ArcThumbFolderProvider` | `{62484A13-...}` | `IThumbnailProvider` for folders, hosted in Explorer itself |

The folder provider has to run inside Explorer, because Windows' separate thumbnail process only accepts handlers that read a file. It never opens an archive there. It asks the shell for the archive's thumbnail and draws that into the folder icon.

By default both register under `HKCU`, so installing and removing ArcThumb never touches the machine-wide registry. Running the installer elevated registers under `HKLM` instead, which is required when Explorer runs at high integrity (Windows Sandbox, some enterprise lockdowns) because that Explorer ignores HKCU CLSIDs by Microsoft's COM-hijacking defence. Uninstall best-effort cleans both hives.

The Inno Setup installer does not write any CLSID keys directly. It runs `arcthumb-config.exe --install` after copying the files, and `--uninstall` before removing them. This keeps the installer ignorant of the COM details and lets developers re-register a fresh build with one CLI command.

## Known limitations

- SVG and DjVu are not supported. HEIC needs extensions from Microsoft Store (see above).
- Animated GIF and animated WebP show only the first frame.
- Encrypted archives are not supported.
- Very large archives are skipped by safety limits: ZIP and 7z handle files of any practical size, TAR and RAR are capped at 2 GiB, and image decoding stops at 512 MiB to defend against decompression bombs.

## License

Dual-licensed under your choice of [MIT](LICENSE-MIT) or [Apache 2.0](LICENSE-APACHE).

Third-party components redistributed with `arcthumb-config.exe` are listed in [THIRD_PARTY_LICENSES.md](THIRD_PARTY_LICENSES.md). In particular, the configuration GUI uses [Slint](https://slint.dev/) under the Slint Royalty-Free License 2.0; attribution is shown via the **About** button inside the settings window.

## Credits

The idea comes from [CBXShell](https://github.com/T800G/CBXShell) by T800 Productions and [DarkThumbs](https://github.com/fire-eggs/DarkThumbs) (originally by kaioa, now maintained by fire-eggs). The implementation uses [windows-rs](https://github.com/microsoft/windows-rs) for COM, [image](https://github.com/image-rs/image) for decoding, [zip](https://github.com/zip-rs/zip2) / [unrar](https://github.com/muja/unrar.rs) / [sevenz-rust2](https://github.com/hasenbanck/sevenz-rust2) / [tar](https://github.com/alexcrichton/tar-rs) for archives, and [Slint](https://slint.dev/) for the configuration dialog.

Bug reports and feature requests go to [GitHub Issues](https://github.com/citrussoda-com/ArcThumb/issues).
