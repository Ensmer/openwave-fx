//! Plugin files: finding them, loading them, and what is in them.
//!
//! A `.vst3` is a DLL, alone or inside a bundle folder
//! (`Name.vst3\Contents\x86_64-win\Name.vst3`). A loaded one stays loaded:
//! plugins often leave threads and windows behind that unloading would pull
//! the code from under.

use std::collections::HashMap;
use std::ffi::{CStr, c_char, c_void};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use vst3::Steinberg::*;
use vst3::{ComPtr, Interface};
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx};
use windows::Win32::System::LibraryLoader::{
    GetProcAddress, LOAD_WITH_ALTERED_SEARCH_PATH, LoadLibraryExW,
};
use windows::core::{HSTRING, s};

/// One audio effect inside a plugin file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PluginClass {
    /// The DLL.
    pub path: PathBuf,
    /// The class id, 32 hex digits, as the config writes it.
    pub id: String,
    pub name: String,
    /// Empty if the plugin doesn't say.
    pub vendor: String,
}

/// `%CommonProgramFiles%\VST3`: where plugins are installed, and writable by
/// administrators only.
pub fn plugin_folder() -> PathBuf {
    std::env::var_os("CommonProgramW6432")
        .or_else(|| std::env::var_os("CommonProgramFiles"))
        .map_or_else(
            || PathBuf::from(r"C:\Program Files\Common Files"),
            PathBuf::from,
        )
        .join("VST3")
}

/// The DLL `path` stands for: itself, or the 64-bit one inside a bundle.
pub fn resolve(path: &Path) -> Result<PathBuf, String> {
    if path.is_file() {
        return Ok(path.to_path_buf());
    }
    let inner = path.join("Contents").join("x86_64-win");
    let named = path.file_name().map(|n| inner.join(n));
    if let Some(dll) = named.filter(|p| p.is_file()) {
        return Ok(dll);
    }
    std::fs::read_dir(&inner)
        .ok()
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .find(|p| p.is_file() && is_vst3(p))
        .ok_or_else(|| format!("{}: no 64-bit VST3 plugin there", path.display()))
}

fn is_vst3(path: &Path) -> bool {
    path.extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("vst3"))
}

/// Every plugin DLL under `folder`, sorted. 32-bit ones are left out.
pub fn installed(folder: &Path) -> Vec<PathBuf> {
    fn walk(dir: &Path, depth: usize, out: &mut Vec<PathBuf>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for path in entries.flatten().map(|e| e.path()) {
            if path.is_dir() {
                let other_arch = path.file_name().is_some_and(|n| {
                    let n = n.to_string_lossy().to_ascii_lowercase();
                    n.ends_with("-win") && n != "x86_64-win"
                });
                if !other_arch && depth < 6 {
                    walk(&path, depth + 1, out);
                }
            } else if is_vst3(&path) {
                out.push(path);
            }
        }
    }
    let mut out = Vec::new();
    walk(folder, 0, &mut out);
    out.sort();
    out
}

/// A loaded plugin DLL's factory.
pub(crate) struct Module {
    factory: ComPtr<IPluginFactory>,
}

// SAFETY: a plugin factory may be called from any thread, one call at a time;
// `load` hands out modules and every use is behind the module's own lock.
unsafe impl Send for Module {}

type Modules = Mutex<HashMap<PathBuf, &'static Mutex<Module>>>;

/// The module at `dll`, loaded once per process.
pub(crate) fn load(dll: &Path) -> Result<&'static Mutex<Module>, String> {
    static MODULES: OnceLock<Modules> = OnceLock::new();
    // Plugins may use COM. Already set up (in any mode) is fine.
    let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
    let mut modules = MODULES
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|p| p.into_inner());
    if let Some(m) = modules.get(dll) {
        return Ok(m);
    }
    let fail = |what: &str| format!("{}: {what}", dll.display());
    // The plugin's own folder is searched for the DLLs it needs.
    let full = std::path::absolute(dll).map_err(|e| fail(&e.to_string()))?;
    let library = unsafe {
        LoadLibraryExW(
            &HSTRING::from(full.as_os_str()),
            None,
            LOAD_WITH_ALTERED_SEARCH_PATH,
        )
    }
    .map_err(|e| fail(&format!("cannot load it: {}", e.message())))?;
    type Init = unsafe extern "system" fn() -> bool;
    type GetFactory = unsafe extern "system" fn() -> *mut IPluginFactory;
    if let Some(init) = unsafe { GetProcAddress(library, s!("InitDll")) } {
        let init: Init = unsafe { std::mem::transmute(init) };
        if !unsafe { init() } {
            return Err(fail("the plugin refused to start"));
        }
    }
    let get = unsafe { GetProcAddress(library, s!("GetPluginFactory")) }
        .ok_or_else(|| fail("not a VST3 plugin"))?;
    let get: GetFactory = unsafe { std::mem::transmute(get) };
    let factory =
        unsafe { ComPtr::from_raw(get()) }.ok_or_else(|| fail("it has no plugin factory"))?;
    let module: &'static Mutex<Module> = Box::leak(Box::new(Mutex::new(Module { factory })));
    modules.insert(dll.to_path_buf(), module);
    Ok(module)
}

pub(crate) fn text(chars: &[c_char]) -> String {
    let bytes: Vec<u8> = chars
        .iter()
        .map(|&c| c as u8)
        .take_while(|&c| c != 0)
        .collect();
    String::from_utf8_lossy(&bytes).into_owned()
}

fn hex(id: &TUID) -> String {
    id.iter().map(|&b| format!("{:02X}", b as u8)).collect()
}

fn unhex(id: &str) -> Option<TUID> {
    if id.len() != 32 || !id.is_ascii() {
        return None;
    }
    let mut out: TUID = [0; 16];
    for (i, b) in out.iter_mut().enumerate() {
        *b = u8::from_str_radix(&id[2 * i..2 * i + 2], 16).ok()? as _;
    }
    Some(out)
}

impl Module {
    /// The audio effects in the file.
    fn classes(&self, path: &Path) -> Vec<PluginClass> {
        let factory2 = self.factory.cast::<IPluginFactory2>();
        let mut vendor = String::new();
        let mut info: PFactoryInfo = unsafe { std::mem::zeroed() };
        if unsafe { self.factory.getFactoryInfo(&mut info) } == kResultOk {
            vendor = text(&info.vendor);
        }
        (0..unsafe { self.factory.countClasses() })
            .filter_map(|i| {
                let mut info: PClassInfo = unsafe { std::mem::zeroed() };
                if unsafe { self.factory.getClassInfo(i, &mut info) } != kResultOk
                    || text(&info.category) != "Audio Module Class"
                {
                    return None;
                }
                let mut vendor = vendor.clone();
                if let Some(f) = &factory2 {
                    let mut more: PClassInfo2 = unsafe { std::mem::zeroed() };
                    if unsafe { f.getClassInfo2(i, &mut more) } == kResultOk
                        && !text(&more.vendor).is_empty()
                    {
                        vendor = text(&more.vendor);
                    }
                }
                Some(PluginClass {
                    path: path.to_path_buf(),
                    id: hex(&info.cid),
                    name: text(&info.name),
                    vendor,
                })
            })
            .collect()
    }

    /// A new object of class `cid`.
    pub(crate) fn create<I: Interface>(&self, cid: &TUID) -> Option<ComPtr<I>> {
        let mut object: *mut c_void = std::ptr::null_mut();
        let result = unsafe {
            self.factory
                .createInstance(cid.as_ptr(), I::IID.as_ptr().cast::<c_char>(), &mut object)
        };
        if result != kResultOk {
            return None;
        }
        unsafe { ComPtr::from_raw(object.cast::<I>()) }
    }

    /// The class to use: `id`, or the file's first effect.
    pub(crate) fn class(&self, path: &Path, id: Option<&str>) -> Result<TUID, String> {
        let found = match id {
            Some(id) => self
                .classes(path)
                .into_iter()
                .find(|c| c.id.eq_ignore_ascii_case(id)),
            None => self.classes(path).into_iter().next(),
        };
        found.and_then(|c| unhex(&c.id)).ok_or_else(|| match id {
            Some(id) => format!("{}: has no effect with class {id}", path.display()),
            None => format!("{}: has no audio effect", path.display()),
        })
    }
}

/// The audio effects in the plugin at `path` (a DLL or a bundle). Loads it.
pub fn classes(path: &Path) -> Result<Vec<PluginClass>, String> {
    let dll = resolve(path)?;
    let module = load(&dll)?;
    let module = module.lock().unwrap_or_else(|p| p.into_inner());
    Ok(module.classes(&dll))
}

/// A NUL-terminated name from a plugin.
///
/// # Safety
/// `p` is null or points to a NUL-terminated string.
pub(crate) unsafe fn c_text(p: *const c_char) -> String {
    if p.is_null() {
        return String::new();
    }
    unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned()
}
