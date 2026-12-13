//! The audio filter (an APO, "audio processing object") that Windows' audio
//! engine runs on a microphone's capture stream, inside `audiodg.exe`.
//!
//! Built as a COM DLL. For each stream it reads the microphone's effects from
//! the config file (see `openwave_fx_control::config::default_path`), runs
//! them on every block, and rebuilds them when the file changes. A microphone
//! without an entry passes through unchanged. Adding the filter to a
//! microphone is the installer's job (`crates/install`).

pub mod engine;

#[cfg(windows)]
mod apo;
#[cfg(windows)]
pub use apo::{Apo, registration};
#[cfg(windows)]
pub use dll::*;

/// The filter's COM class.
#[cfg(windows)]
pub const CLSID: windows::core::GUID =
    windows::core::GUID::from_u128(0xd1b1f1e8_c927_4a84_b545_7c7429be409b);
/// [`CLSID`] as the registry writes it.
pub const CLSID_TEXT: &str = "{D1B1F1E8-C927-4A84-B545-7C7429BE409B}";

/// `APO_FLAG_INPLACE` and the three "must match" flags: the filter changes
/// samples in place, never the format.
pub const FLAGS: u32 = 1 | 2 | 4 | 8;
/// The interface the audio engine is told the filter has.
pub const INTERFACE_TEXT: &str = "{FD7F2B29-24D0-4B5C-B177-592C39F9CA10}";

/// What Windows shows for the filter.
pub const NAME: &str = "openwave-fx";
pub const COPYRIGHT: &str = "Copyright (c) 2026 openwave-fx contributors (MIT)";
/// Major and minor version, from the crate's.
pub const VERSION: (u32, u32) = (
    parse_u32(env!("CARGO_PKG_VERSION_MAJOR")),
    parse_u32(env!("CARGO_PKG_VERSION_MINOR")),
);

const fn parse_u32(s: &str) -> u32 {
    let b = s.as_bytes();
    let mut i = 0;
    let mut n = 0;
    while i < b.len() {
        n = n * 10 + (b[i] - b'0') as u32;
        i += 1;
    }
    n
}

/// Writes to the debugger output (see it with DebugView): the filter runs
/// inside `audiodg.exe`, with no console or log file of its own.
#[cfg(windows)]
pub(crate) fn log(message: &str) {
    let text: Vec<u16> = format!("openwave-fx: {message}\n")
        .encode_utf16()
        .chain([0])
        .collect();
    unsafe {
        windows::Win32::System::Diagnostics::Debug::OutputDebugStringW(windows::core::PCWSTR(
            text.as_ptr(),
        ))
    };
}

#[cfg(windows)]
mod dll {
    #![allow(non_snake_case)]

    use std::ffi::c_void;

    use windows::Win32::Foundation::{
        CLASS_E_CLASSNOTAVAILABLE, CLASS_E_NOAGGREGATION, E_POINTER, S_FALSE,
    };
    use windows::Win32::System::Com::{IClassFactory, IClassFactory_Impl};
    use windows::core::{BOOL, GUID, HRESULT, IUnknown, Interface, Ref, Result, implement};

    use crate::{Apo, CLSID};

    #[implement(IClassFactory)]
    struct Factory;

    impl IClassFactory_Impl for Factory_Impl {
        fn CreateInstance(
            &self,
            punkouter: Ref<IUnknown>,
            riid: *const GUID,
            ppvobject: *mut *mut c_void,
        ) -> Result<()> {
            if ppvobject.is_null() {
                return Err(E_POINTER.into());
            }
            unsafe { *ppvobject = std::ptr::null_mut() };
            if !punkouter.is_null() {
                return Err(CLASS_E_NOAGGREGATION.into());
            }
            crate::log("created");
            let apo: IUnknown = Apo::default().into();
            unsafe { apo.query(riid, ppvobject).ok() }
        }

        fn LockServer(&self, _flock: BOOL) -> Result<()> {
            Ok(())
        }
    }

    /// COM's entry point: the class factory for [`CLSID`].
    ///
    /// # Safety
    ///
    /// Called by COM with valid pointers.
    #[unsafe(no_mangle)]
    pub unsafe extern "system" fn DllGetClassObject(
        rclsid: *const GUID,
        riid: *const GUID,
        ppv: *mut *mut c_void,
    ) -> HRESULT {
        if rclsid.is_null() || riid.is_null() || ppv.is_null() {
            return E_POINTER;
        }
        unsafe { *ppv = std::ptr::null_mut() };
        if unsafe { *rclsid } != CLSID {
            return CLASS_E_CLASSNOTAVAILABLE;
        }
        let factory: IClassFactory = Factory.into();
        unsafe { factory.query(riid, ppv) }
    }

    /// Always "no": the audio engine keeps the DLL for its lifetime anyway,
    /// and unloading code a stream may still run is not worth the risk.
    #[unsafe(no_mangle)]
    pub extern "system" fn DllCanUnloadNow() -> HRESULT {
        S_FALSE
    }
}
