//! `IPreviewHandler` for ArcThumb.
//!
//! Mirrors the architecture of `com::ArcThumbProvider`, but instead
//! of returning a single HBITMAP it owns a child window inside
//! Explorer's preview pane (`Alt+P`) and paints the cover image into
//! it. The decoder pipeline (archive → first image → decode) is
//! identical — only the rendering target changes.
//!
//! Lifecycle as Explorer / `prevhost.exe` calls it:
//!
//! 1. `IClassFactory::CreateInstance` → `ArcThumbPreviewHandler::default()`
//! 2. `IInitializeWithStream::Initialize(stream)` → stash the stream
//! 3. `IObjectWithSite::SetSite(site)` → stash (we never call back)
//! 4. `IPreviewHandler::SetWindow(parent, rect)` → remember parent + rect
//! 5. `IPreviewHandler::SetRect(rect)` → resize child window if any
//! 6. `IPreviewHandler::DoPreview()` → consume the stream, decode the
//!    cover, create the child window, schedule a paint
//! 7. (`SetRect` may fire many times during drag-resize. Each one
//!    moves the child window and invalidates it; the WM_PAINT handler
//!    re-resizes the cached image.)
//! 8. `IPreviewHandler::Unload()` → destroy the child window, drop
//!    cached state
//! 9. `Release()` → eventually drops the impl struct, which destroys
//!    any window we still own (safety net for hosts that skip Unload)
//!
//! Every COM entry point is wrapped in `catch_unwind` so a panic in
//! the decoder, GDI, or our own code can never escape into
//! `prevhost.exe` and crash it.

mod render;

use std::cell::{Cell, RefCell};
use std::ffi::c_void;
use std::panic::{AssertUnwindSafe, catch_unwind};

use windows::Win32::Foundation::{
    CLASS_E_NOAGGREGATION, E_FAIL, E_NOINTERFACE, E_POINTER, HINSTANCE, HWND, RECT, S_FALSE,
};
use windows::Win32::Graphics::Gdi::InvalidateRect;
use windows::Win32::System::Com::{IClassFactory, IClassFactory_Impl, IStream};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Ole::{
    IObjectWithSite, IObjectWithSite_Impl, IOleWindow, IOleWindow_Impl,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetFocus, SetFocus};
use windows::Win32::UI::Shell::PropertiesSystem::{
    IInitializeWithStream, IInitializeWithStream_Impl,
};
use windows::Win32::UI::Shell::{IPreviewHandler, IPreviewHandler_Impl};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DestroyWindow, GWLP_USERDATA, MSG, MoveWindow, SetParent, SetWindowLongPtrW,
    WINDOW_EX_STYLE, WS_CHILD, WS_VISIBLE,
};
use windows::core::{BOOL, GUID, IUnknown, Interface, PCWSTR, Ref, Result, implement, w};

use crate::{alog, archive, decode, settings, stream::ComStreamReader};

use render::CachedBitmap;

// =============================================================================
// CLSID + class factory
// =============================================================================

/// CLSID for the ArcThumb preview handler. **Never change** — baked
/// into users' registries on install. Distinct from
/// `CLSID_ARCTHUMB_PROVIDER` (the thumbnail provider) so the two
/// classes register as separate COM objects and can be toggled
/// independently.
pub const CLSID_ARCTHUMB_PREVIEW: GUID = GUID::from_u128(0x8C7C1E5F_3D4A_4E2B_9F1A_7B5D6E8F9A0C);

#[implement(IClassFactory)]
pub struct ArcThumbPreviewClassFactory;

impl IClassFactory_Impl for ArcThumbPreviewClassFactory_Impl {
    fn CreateInstance(
        &self,
        punkouter: Ref<'_, IUnknown>,
        riid: *const GUID,
        ppvobject: *mut *mut c_void,
    ) -> Result<()> {
        if !punkouter.is_null() {
            return Err(CLASS_E_NOAGGREGATION.into());
        }
        if ppvobject.is_null() || riid.is_null() {
            return Err(E_POINTER.into());
        }
        unsafe {
            *ppvobject = std::ptr::null_mut();
            let handler = ArcThumbPreviewHandler::default();
            let unknown: IUnknown = handler.into();
            unknown.query(&*riid, ppvobject).ok()
        }
    }

    fn LockServer(&self, _flock: BOOL) -> Result<()> {
        Ok(())
    }
}

// =============================================================================
// ArcThumbPreviewHandler
// =============================================================================

/// The COM object Explorer / prevhost.exe instantiates per file.
///
/// All mutable state lives behind interior-mutability primitives so
/// the COM trait methods can mutate it through `&self`.
///
/// `Agile = false` keeps COM from handing this object directly to other
/// apartments; see the `Send`/`Sync` impls below.
#[implement(
    IPreviewHandler,
    IInitializeWithStream,
    IObjectWithSite,
    IOleWindow,
    Agile = false
)]
#[derive(Default)]
pub struct ArcThumbPreviewHandler {
    /// IStream stashed by `Initialize`. Consumed by `DoPreview`.
    stream: RefCell<Option<IStream>>,
    /// Site interface set by `IObjectWithSite::SetSite`. We never
    /// call back into it but `GetSite` must round-trip it.
    site: RefCell<Option<IUnknown>>,
    /// Parent HWND set by `IPreviewHandler::SetWindow`.
    parent_hwnd: Cell<HWND>,
    /// Last rect set by `SetWindow` / `SetRect`, in parent coords.
    rect: Cell<RECT>,
    /// Our owned child window, created in `DoPreview`. Destroyed in
    /// `Unload` (or in `Drop` as a safety net).
    child_hwnd: Cell<HWND>,
    /// Decoded source image, retained across `SetRect` events so we
    /// don't re-parse the archive on every drag-resize tick.
    pub(crate) source: RefCell<Option<image::DynamicImage>>,
    /// Cached HBITMAP at the last drawn (width, height). Replaced on
    /// resize. Freed via `CachedBitmap::Drop`.
    pub(crate) cache: RefCell<Option<CachedBitmap>>,
}

// SAFETY: `#[implement]` requires `Send + Sync`, but the fields below are
// thread-affine. As with `com::ArcThumbProvider`, the class is registered
// with `ThreadingModel = "Apartment"` and is not agile, so COM marshals
// every call, including the final `Release`, to the STA that created it.
// The child window's WM_PAINT handler runs on that same thread.
unsafe impl Send for ArcThumbPreviewHandler {}
unsafe impl Sync for ArcThumbPreviewHandler {}

impl Drop for ArcThumbPreviewHandler {
    /// Safety net: if a host releases us without calling `Unload`,
    /// the child window would leak. We tear it down here too.
    fn drop(&mut self) {
        let hwnd = self.child_hwnd.get();
        if !hwnd.is_invalid() {
            unsafe {
                // Clear our pointer first so a stray WM_PAINT during
                // teardown can't dereference us.
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                let _ = DestroyWindow(hwnd);
            }
        }
    }
}

// =============================================================================
// Panic-guard helper
// =============================================================================

/// Run `f`, returning its `Result<()>` on success or `E_FAIL` on panic.
/// Used by every COM entry point — a panic crossing the C ABI is UB
/// and would take down `prevhost.exe`.
fn guard<F: FnOnce() -> Result<()>>(label: &str, f: F) -> Result<()> {
    match catch_unwind(AssertUnwindSafe(f)) {
        Ok(r) => r,
        Err(_) => {
            alog!("PANIC caught in {label}");
            Err(windows::core::Error::from_hresult(E_FAIL))
        }
    }
}

// =============================================================================
// IInitializeWithStream
// =============================================================================

impl IInitializeWithStream_Impl for ArcThumbPreviewHandler_Impl {
    fn Initialize(&self, pstream: Ref<'_, IStream>, _grfmode: u32) -> Result<()> {
        guard("Preview::Initialize", || {
            *self.stream.borrow_mut() = pstream.cloned();
            Ok(())
        })
    }
}

// =============================================================================
// IObjectWithSite
// =============================================================================

impl IObjectWithSite_Impl for ArcThumbPreviewHandler_Impl {
    fn SetSite(&self, punksite: Ref<'_, IUnknown>) -> Result<()> {
        guard("Preview::SetSite", || {
            *self.site.borrow_mut() = punksite.cloned();
            Ok(())
        })
    }

    fn GetSite(&self, riid: *const GUID, ppvsite: *mut *mut c_void) -> Result<()> {
        guard("Preview::GetSite", || {
            if riid.is_null() || ppvsite.is_null() {
                return Err(E_POINTER.into());
            }
            unsafe {
                *ppvsite = std::ptr::null_mut();
                let site = self.site.borrow();
                match site.as_ref() {
                    Some(unk) => unk.query(&*riid, ppvsite).ok(),
                    None => Err(E_NOINTERFACE.into()),
                }
            }
        })
    }
}

// =============================================================================
// IOleWindow
// =============================================================================

impl IOleWindow_Impl for ArcThumbPreviewHandler_Impl {
    fn GetWindow(&self) -> Result<HWND> {
        // No need for catch_unwind here — pure field load.
        Ok(self.child_hwnd.get())
    }

    fn ContextSensitiveHelp(&self, _fentermode: BOOL) -> Result<()> {
        // Explorer never calls this with TRUE; we have no help to show.
        Ok(())
    }
}

// =============================================================================
// IPreviewHandler
// =============================================================================

impl IPreviewHandler_Impl for ArcThumbPreviewHandler_Impl {
    fn SetWindow(&self, hwnd: HWND, prc: *const RECT) -> Result<()> {
        guard("Preview::SetWindow", || {
            self.parent_hwnd.set(hwnd);
            if !prc.is_null() {
                self.rect.set(unsafe { *prc });
            }
            // If the child window already exists (re-parenting case),
            // move it under the new parent and resize.
            let child = self.child_hwnd.get();
            if !child.is_invalid() && !hwnd.is_invalid() {
                let r = self.rect.get();
                unsafe {
                    let _ = SetParent(child, Some(hwnd));
                    let _ = MoveWindow(
                        child,
                        r.left,
                        r.top,
                        r.right - r.left,
                        r.bottom - r.top,
                        true,
                    );
                }
            }
            Ok(())
        })
    }

    fn SetRect(&self, prc: *const RECT) -> Result<()> {
        guard("Preview::SetRect", || {
            if prc.is_null() {
                return Err(E_POINTER.into());
            }
            let r = unsafe { *prc };
            self.rect.set(r);
            let child = self.child_hwnd.get();
            if !child.is_invalid() {
                unsafe {
                    let _ = MoveWindow(
                        child,
                        r.left,
                        r.top,
                        r.right - r.left,
                        r.bottom - r.top,
                        true,
                    );
                    let _ = InvalidateRect(Some(child), None, true);
                }
            }
            Ok(())
        })
    }

    fn DoPreview(&self) -> Result<()> {
        guard("Preview::DoPreview", || {
            // 1. Take the stream out so we can consume it.
            let stream = self
                .stream
                .borrow_mut()
                .take()
                .ok_or_else(|| windows::core::Error::from_hresult(E_FAIL))?;

            // A host may preview several files in a row without calling
            // `Unload`. Drop the previous image now, so that it neither
            // stays if this file has none nor passes for the new one
            // when both have the same size.
            *self.source.borrow_mut() = None;
            *self.cache.borrow_mut() = None;
            let child = self.child_hwnd.get();
            if !child.is_invalid() {
                unsafe {
                    let _ = InvalidateRect(Some(child), None, true);
                }
            }

            // 2. Reuse the existing decoder pipeline.
            let reader = ComStreamReader::new(stream);
            let first = archive::decode_first_image(
                reader,
                &settings::current(),
                decode::decode_with_limits,
            )
            .map_err(|e| {
                alog!("Preview: no image: {e}");
                windows::core::Error::from_hresult(E_FAIL)
            })?;
            let (name, img) = (first.name, first.image);
            alog!(
                "Preview: decoded {}x{} from {}",
                img.width(),
                img.height(),
                name
            );
            *self.source.borrow_mut() = Some(img);

            // 3. Create the child window if we don't have one yet.
            // An existing one is reused and was invalidated above.
            if child.is_invalid() {
                self.create_child_window()?;
            }
            Ok(())
        })
    }

    fn Unload(&self) -> Result<()> {
        // Unload must always succeed; swallow any internal failure.
        let _ = guard("Preview::Unload", || {
            let hwnd = self.child_hwnd.replace(HWND::default());
            if !hwnd.is_invalid() {
                unsafe {
                    SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                    let _ = DestroyWindow(hwnd);
                }
            }
            *self.cache.borrow_mut() = None;
            *self.source.borrow_mut() = None;
            *self.stream.borrow_mut() = None;
            Ok(())
        });
        Ok(())
    }

    fn SetFocus(&self) -> Result<()> {
        let child = self.child_hwnd.get();
        if child.is_invalid() {
            return Err(windows::core::Error::from_hresult(S_FALSE));
        }
        unsafe {
            let _ = SetFocus(Some(child));
        }
        Ok(())
    }

    fn QueryFocus(&self) -> Result<HWND> {
        let focus = unsafe { GetFocus() };
        if focus.is_invalid() {
            Err(windows::core::Error::from_hresult(S_FALSE))
        } else {
            Ok(focus)
        }
    }

    fn TranslateAccelerator(&self, _pmsg: *const MSG) -> Result<()> {
        // We never intercept accelerators. S_FALSE = "not handled".
        Err(windows::core::Error::from_hresult(S_FALSE))
    }
}

// =============================================================================
// Window creation
// =============================================================================

impl ArcThumbPreviewHandler_Impl {
    fn create_child_window(&self) -> Result<()> {
        let parent = self.parent_hwnd.get();
        if parent.is_invalid() {
            return Err(windows::core::Error::from_hresult(E_FAIL));
        }
        let atom = render::register_window_class();
        if atom == 0 {
            return Err(windows::core::Error::from_hresult(E_FAIL));
        }
        let r = self.rect.get();
        let width = (r.right - r.left).max(1);
        let height = (r.bottom - r.top).max(1);

        // Pass a pointer to the user struct (the target of our `Deref`) so the
        // window proc can recover us via GWLP_USERDATA in WM_NCCREATE.
        let user_ptr: *const ArcThumbPreviewHandler = &**self;

        let hinstance: HINSTANCE = unsafe {
            GetModuleHandleW(None)
                .map(|h| HINSTANCE(h.0))
                .unwrap_or_default()
        };

        let hwnd = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                PCWSTR(atom as usize as *const u16),
                w!(""),
                WS_CHILD | WS_VISIBLE,
                r.left,
                r.top,
                width,
                height,
                Some(parent),
                None,
                Some(hinstance),
                Some(user_ptr as *const c_void),
            )
        }
        .map_err(|e| {
            alog!("Preview: CreateWindowExW failed: {e}");
            windows::core::Error::from_hresult(E_FAIL)
        })?;

        self.child_hwnd.set(hwnd);
        unsafe {
            let _ = InvalidateRect(Some(hwnd), None, true);
        }
        Ok(())
    }
}
