//! Keeping a crashing plugin from taking Windows' audio with it.
//!
//! The filter runs plugins inside `audiodg.exe`, so this is damage control,
//! not isolation:
//!
//! - a fault inside a call into a plugin is caught ([`guarded`]): the plugin
//!   is never called again, audio passes it by, and the filter makes a new
//!   one. The second fault in [`AGAIN`] turns it off;
//! - a fault nothing catches, say on the plugin's own thread, ends the
//!   process; if it happened in the plugin's code, it is noted on the way
//!   down ([`watch`]) and the plugin is off when Windows restarts the audio.

use std::collections::HashMap;
use std::ffi::c_void;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Mutex, Once, OnceLock, RwLock};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{CloseHandle, GENERIC_WRITE, HMODULE};
use windows::Win32::Storage::FileSystem::{
    CREATE_ALWAYS, CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_READ,
};
use windows::Win32::System::Diagnostics::Debug::{
    EXCEPTION_POINTERS, LPTOP_LEVEL_EXCEPTION_FILTER, SetUnhandledExceptionFilter,
};
use windows::Win32::System::LibraryLoader::{
    GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_PIN,
    GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT, GetModuleHandleExW, GetModuleHandleW,
};
use windows::core::{HSTRING, PCWSTR};

/// Two faults closer than this turn a plugin off.
const AGAIN: Duration = Duration::from_secs(10 * 60);

/// A fault was caught.
#[derive(Debug)]
pub(crate) struct Fault;

/// Runs a call into a plugin, catching a fault in it. What the call had not
/// finished stays unfinished (nothing is dropped), so keep locks and owned
/// values outside, and don't call the plugin again. Real-time safe when
/// nothing faults.
pub(crate) fn guarded<R>(call: impl FnMut() -> R) -> Result<R, Fault> {
    microseh::try_seh(call).map_err(|_| Fault)
}

/// Counts a fault of the plugin whose `.crashed` marker is `marker`, writes
/// the marker if it is one too many, and says whether it did.
pub(crate) fn count(marker: &Path) -> bool {
    static LAST: OnceLock<Mutex<HashMap<PathBuf, Instant>>> = OnceLock::new();
    let mut last = LAST
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|p| p.into_inner());
    let now = Instant::now();
    let off = last
        .insert(marker.to_path_buf(), now)
        .is_some_and(|then| now.duration_since(then) < AGAIN);
    if off {
        last.remove(marker);
        let _ = std::fs::write(marker, "");
    }
    off
}

/// A plugin's DLL, and its marker's path, NUL-terminated: ready for a
/// process that can no longer allocate.
struct Watched {
    module: usize,
    marker: Vec<u16>,
}

static WATCHED: RwLock<Vec<Watched>> = RwLock::new(Vec::new());
/// The filter that was there before ours.
static PREVIOUS: AtomicUsize = AtomicUsize::new(0);

/// From now on, if the process dies of a fault in the loaded DLL `dll`, the
/// file `marker` is written first.
pub(crate) fn watch(dll: &Path, marker: &Path) {
    // The filter must stay where the process will look for it.
    static PIN: Once = Once::new();
    PIN.call_once(|| {
        let mut ours = HMODULE::default();
        let _ = unsafe {
            GetModuleHandleExW(
                GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_PIN,
                PCWSTR(last_words as *const () as *const u16),
                &mut ours,
            )
        };
    });
    let Ok(module) = (unsafe { GetModuleHandleW(&HSTRING::from(dll.as_os_str())) }) else {
        return;
    };
    let mut watched = WATCHED.write().unwrap_or_else(|p| p.into_inner());
    if !watched.iter().any(|w| w.module == module.0 as usize) {
        watched.push(Watched {
            module: module.0 as usize,
            marker: marker.as_os_str().encode_wide().chain([0]).collect(),
        });
    }
    drop(watched);
    // Again at every load: a plugin may have set its own since.
    let previous = unsafe { SetUnhandledExceptionFilter(Some(last_words)) };
    if let Some(p) = previous
        && p as usize != last_words as *const () as usize
    {
        PREVIOUS.store(p as usize, Ordering::Release);
    }
}

/// Windows calls this when a fault is about to end the process.
unsafe extern "system" fn last_words(info: *const EXCEPTION_POINTERS) -> i32 {
    // A filter set after ours may pass back to us.
    static BUSY: AtomicBool = AtomicBool::new(false);
    if BUSY.swap(true, Ordering::AcqRel) {
        return 0; // EXCEPTION_CONTINUE_SEARCH
    }
    let address = unsafe {
        info.as_ref()
            .and_then(|i| i.ExceptionRecord.as_ref())
            .map(|r| r.ExceptionAddress)
    };
    if let Some(address) = address {
        note(address);
    }
    let previous = PREVIOUS.load(Ordering::Acquire);
    // SAFETY: only ever a filter `SetUnhandledExceptionFilter` returned.
    let previous: LPTOP_LEVEL_EXCEPTION_FILTER =
        unsafe { std::mem::transmute::<usize, LPTOP_LEVEL_EXCEPTION_FILTER>(previous) };
    let result = previous.map_or(0, |p| unsafe { p(info) });
    BUSY.store(false, Ordering::Release);
    result
}

/// Writes the marker of the plugin `address` is in, if it is in one.
fn note(address: *mut c_void) {
    let mut module = HMODULE::default();
    let found = unsafe {
        GetModuleHandleExW(
            GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
            PCWSTR(address.cast()),
            &mut module,
        )
    };
    let (Ok(()), Ok(watched)) = (found, WATCHED.try_read()) else {
        return;
    };
    if let Some(w) = watched.iter().find(|w| w.module == module.0 as usize) {
        let file = unsafe {
            CreateFileW(
                PCWSTR(w.marker.as_ptr()),
                GENERIC_WRITE.0,
                FILE_SHARE_READ,
                None,
                CREATE_ALWAYS,
                FILE_ATTRIBUTE_NORMAL,
                None,
            )
        };
        if let Ok(file) = file {
            let _ = unsafe { CloseHandle(file) };
        }
    }
}
