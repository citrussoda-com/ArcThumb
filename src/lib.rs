//! ArcThumb — Windows Shell Extension that shows the first image of an
//! archive or the cover of an ebook.
//!
//! The DLL hosts three COM classes: a thumbnail provider
//! (`IThumbnailProvider`, in `com`), a preview pane handler
//! (`IPreviewHandler`, in `preview`) and a thumbnail provider for folders
//! (in `folder`). The first two read the file through `archive`, decode
//! the image with `decode` and scale it with `resize`. The third puts
//! what the first one made into a folder icon.
//!
//! This file holds the DLL exports. The crate is also built as a normal
//! library for `arcthumb-config`, the settings GUI, which uses the
//! public modules.

#![allow(non_snake_case)]

mod archive;
pub mod association;
mod bitmap;
mod com;
mod decode;
mod ebook;
pub mod elevation;
mod failure;
mod folder;
mod folder_art;
pub mod language;
mod limits;
mod log;
mod overlay;
mod preview;
pub mod registry;
mod resize;
pub mod settings;
mod stream;

pub use decode::heic;

use std::panic::catch_unwind;

use windows::Win32::Foundation::{E_FAIL, E_POINTER, S_FALSE, S_OK};
use windows::Win32::System::Com::IClassFactory;
use windows::core::{GUID, HRESULT, Interface};

pub use archive::remove_temp_files;
pub use com::{CLSID_ARCTHUMB_PROVIDER, thumbnail_of_file};
pub use folder::CLSID_ARCTHUMB_FOLDER;
pub use preview::CLSID_ARCTHUMB_PREVIEW;

/// COM error: "no class factory for the requested CLSID".
const CLASS_E_CLASSNOTAVAILABLE: HRESULT = HRESULT(0x80040111u32 as i32);

/// Catch any panic inside `f` and turn it into `E_FAIL`.
///
/// Rust panics propagating across `extern "system"` are undefined
/// behaviour — on Windows they'd crash Explorer. Every COM entry
/// point in this DLL funnels through this helper.
fn guard<F: FnOnce() -> HRESULT + std::panic::UnwindSafe>(f: F) -> HRESULT {
    match catch_unwind(f) {
        Ok(hr) => hr,
        Err(_) => {
            crate::log::log("PANIC caught at DLL entry point");
            E_FAIL
        }
    }
}

/// Called by COM when a client asks this DLL for a class factory.
///
/// Our job:
/// 1. Check the requested CLSID is one of ours.
/// 2. Hand back an `IClassFactory` for that class.
///
/// # Safety
///
/// This is the COM ABI surface, called by the OLE runtime. Callers
/// must guarantee:
/// - `rclsid`, `riid`, and `ppv` are either null or point to valid,
///   properly aligned objects of the right type for the duration of
///   the call. The function explicitly checks for null and returns
///   `E_POINTER` in that case, so unaligned/dangling pointers are
///   the only remaining UB risk.
/// - `*ppv` will be initialised by this function on success and
///   left untouched on failure; callers must not rely on its value
///   if the returned `HRESULT` is a failure code.
/// - The returned interface follows COM reference counting rules:
///   on success, the caller owns one reference and must `Release`
///   it. The OLE runtime handles this for normal `CoCreateInstance`
///   paths.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn DllGetClassObject(
    rclsid: *const GUID,
    riid: *const GUID,
    ppv: *mut *mut core::ffi::c_void,
) -> HRESULT {
    guard(|| {
        if rclsid.is_null() || riid.is_null() || ppv.is_null() {
            return E_POINTER;
        }
        unsafe {
            if *rclsid == CLSID_ARCTHUMB_PROVIDER {
                let create = || com::ArcThumbProvider::default().into();
                let factory: IClassFactory = com::ArcThumbClassFactory { create }.into();
                factory.query(&*riid, ppv)
            } else if *rclsid == CLSID_ARCTHUMB_FOLDER {
                let create = || folder::ArcThumbFolderProvider::default().into();
                let factory: IClassFactory = com::ArcThumbClassFactory { create }.into();
                factory.query(&*riid, ppv)
            } else if *rclsid == CLSID_ARCTHUMB_PREVIEW {
                let factory: IClassFactory = preview::ArcThumbPreviewClassFactory.into();
                factory.query(&*riid, ppv)
            } else {
                CLASS_E_CLASSNOTAVAILABLE
            }
        }
    })
}

/// Called by COM to ask whether this DLL can be unloaded.
///
/// Returning `S_FALSE` tells the host "please keep me loaded". Tracking
/// live object counts correctly is finicky; for a shell extension this
/// is a reasonable default — Explorer unloads us when it shuts down
/// or when the DLL idle timer fires.
#[unsafe(no_mangle)]
pub extern "system" fn DllCanUnloadNow() -> HRESULT {
    guard(|| S_FALSE)
}

/// Called by `regsvr32 arcthumb.dll`.
#[unsafe(no_mangle)]
pub extern "system" fn DllRegisterServer() -> HRESULT {
    guard(|| match registry::register() {
        Ok(()) => S_OK,
        Err(_) => E_FAIL,
    })
}

/// Called by `regsvr32 /u arcthumb.dll`.
#[unsafe(no_mangle)]
pub extern "system" fn DllUnregisterServer() -> HRESULT {
    guard(|| match registry::unregister() {
        Ok(()) => S_OK,
        Err(_) => E_FAIL,
    })
}
