//! Which plugins the audio filter may load.
//!
//! It runs as LOCAL SERVICE inside `audiodg.exe`, and the config naming the
//! plugins is any user's to edit, so loading takes more than a line there:
//!
//! - the file is in the system VST3 folder (administrators' to write);
//! - an administrator approved it (`fxtool plugin allow`), recorded under
//!   `HKLM\SOFTWARE\openwave-fx\Plugins`;
//! - it has not been marked as crashed. It is if it crashes while loading,
//!   twice in ten minutes later on, or takes the audio engine down; then it
//!   stays off until approved again. (A marker written before a plugin loads,
//!   and removed once it has processed a couple of seconds, catches the
//!   crashes nothing else can.)

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::thread::JoinHandle;
use std::time::Duration;

use openwave_fx_dsp::Vst3Config;
use windows::Win32::System::Registry::{HKEY_LOCAL_MACHINE, RRF_RT_REG_DWORD, RegGetValueW};
use windows::core::HSTRING;

use crate::crash;
use crate::module;
use crate::plugin::{LoadError, Plugin, State};

/// Under `HKEY_LOCAL_MACHINE`: a value per approved plugin, named by its
/// DLL's path ([`approval_name`]), holding 1.
pub const APPROVED_KEY: &str = r"SOFTWARE\openwave-fx\Plugins";

/// Audio a new plugin must get through before it is trusted again.
const PROVEN_SECONDS: f32 = 2.0;

/// The full, ordinary form of a path: links followed, no `\\?\` prefix.
fn plain(path: &Path) -> std::io::Result<PathBuf> {
    let full = path.canonicalize()?;
    let text = full.to_string_lossy();
    Ok(match text.strip_prefix(r"\\?\") {
        Some(rest) if rest.as_bytes().get(1) == Some(&b':') => PathBuf::from(rest),
        _ => full,
    })
}

/// How a plugin's DLL is named in the approved list and in crash markers.
pub fn approval_name(dll: &Path) -> Result<String, String> {
    plain(dll)
        .map(|p| p.to_string_lossy().into_owned())
        .map_err(|e| format!("{}: {e}", dll.display()))
}

/// Whether an administrator approved the plugin DLL.
pub fn is_approved(dll: &Path) -> bool {
    let Ok(name) = approval_name(dll) else {
        return false;
    };
    let mut value = 0u32;
    let mut size = 4u32;
    let result = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            &HSTRING::from(APPROVED_KEY),
            &HSTRING::from(name.as_str()),
            RRF_RT_REG_DWORD,
            None,
            Some((&raw mut value).cast()),
            Some(&mut size),
        )
    };
    result.is_ok() && value == 1
}

/// Where plugins may come from, and where crashes are noted.
pub struct Policy {
    pub folder: PathBuf,
    pub approved: fn(&Path) -> bool,
    /// For the markers; created when needed.
    pub markers: PathBuf,
}

impl Policy {
    /// The audio filter's: the system VST3 folder, the registry's approved
    /// list, and markers in `markers`.
    pub fn system(markers: PathBuf) -> Self {
        Policy {
            folder: module::plugin_folder(),
            approved: is_approved,
            markers,
        }
    }

    /// The DLL `config` names, if it may be loaded.
    fn check(&self, config: &Vst3Config) -> Result<PathBuf, String> {
        let dll = module::resolve(Path::new(&config.path))?;
        let dll = plain(&dll).map_err(|e| format!("{}: {e}", dll.display()))?;
        let inside = plain(&self.folder).is_ok_and(|f| dll.starts_with(f));
        if !inside {
            return Err(format!(
                "{}: not in {}, so not loaded",
                dll.display(),
                self.folder.display()
            ));
        }
        if !(self.approved)(&dll) {
            return Err(format!(
                "{}: not approved; an administrator runs `fxtool plugin allow`",
                dll.display()
            ));
        }
        Ok(dll)
    }

    /// The plugin, if the policy lets it load.
    pub fn load(&self, config: &Vst3Config) -> Result<Plugin, String> {
        let dll = self.check(config)?;
        let state = State::from_config(config)?;
        let guard = Guard::arm(&self.markers, &dll)?;
        let crashed = self
            .markers
            .join(format!("{}.crashed", marker_name(&dll.to_string_lossy())));
        let mut plugin = match Plugin::load_dll(&dll, config.class.as_deref(), &state) {
            Ok(plugin) => plugin,
            Err(e) => {
                if let LoadError::Crashed(_) = e {
                    let _ = std::fs::write(&crashed, "");
                }
                return Err(e.into());
            }
        };
        crash::watch(&dll, &crashed);
        plugin.blame(&dll, crashed);
        plugin.guard = Some(guard);
        Ok(plugin)
    }

    /// Forgets that the plugin DLL crashed, so it may be tried again.
    pub fn forgive(markers: &Path, dll: &Path) -> Result<(), String> {
        let name = marker_name(&approval_name(dll)?);
        for ext in ["loading", "crashed"] {
            let path = markers.join(format!("{name}.{ext}"));
            match std::fs::remove_file(&path) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                    return Err(format!("{}: {e}", path.display()));
                }
                _ => {}
            }
        }
        Ok(())
    }

    /// Whether the plugin DLL is marked as having crashed.
    pub fn crashed(markers: &Path, dll: &Path) -> bool {
        approval_name(dll).is_ok_and(|n| {
            markers
                .join(format!("{}.crashed", marker_name(&n)))
                .exists()
        })
    }
}

/// A file name for a plugin path: its stem, and a hash of the whole path.
fn marker_name(path: &str) -> String {
    // FNV-1a: the same in every build.
    let hash = path
        .to_ascii_lowercase()
        .bytes()
        .fold(0xcbf29ce484222325u64, |h, b| {
            (h ^ u64::from(b)).wrapping_mul(0x100000001b3)
        });
    let stem = Path::new(path)
        .file_stem()
        .map_or_else(String::new, |s| s.to_string_lossy().into_owned());
    format!("{stem}-{hash:016x}")
}

/// Unproven instances per marker in this process: the marker stays until the
/// last one is proven or closed.
fn pending() -> MutexGuard<'static, HashMap<PathBuf, usize>> {
    static PENDING: OnceLock<Mutex<HashMap<PathBuf, usize>>> = OnceLock::new();
    PENDING
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|p| p.into_inner())
}

struct Marker {
    path: PathBuf,
    released: AtomicBool,
    proven: AtomicBool,
}

impl Marker {
    fn release(&self) {
        let mut pending = pending();
        if self.released.swap(true, Ordering::AcqRel) {
            return;
        }
        if let Some(n) = pending.get_mut(&self.path) {
            *n -= 1;
            if *n == 0 {
                pending.remove(&self.path);
                let _ = std::fs::remove_file(&self.path);
            }
        }
    }
}

/// Blames a crash on a plugin while it is new.
pub(crate) struct Guard {
    marker: Arc<Marker>,
    frames: usize,
    /// Removes the marker off the audio thread once the plugin is proven.
    thread: Option<JoinHandle<()>>,
}

impl Guard {
    fn arm(markers: &Path, dll: &Path) -> Result<Self, String> {
        let name = marker_name(&dll.to_string_lossy());
        let loading = markers.join(format!("{name}.loading"));
        let crashed = markers.join(format!("{name}.crashed"));
        let refuse = || {
            format!(
                "{}: it crashed the audio engine before, so it is off; \
                 `fxtool plugin allow` tries it again",
                dll.display()
            )
        };
        if crashed.exists() {
            return Err(refuse());
        }
        let _ = std::fs::create_dir_all(markers);
        let mut pending = pending();
        let ours = pending.get(&loading).copied().unwrap_or(0);
        let me = std::process::id().to_string();
        if ours == 0 && std::fs::read_to_string(&loading).is_ok_and(|pid| pid != me) {
            let _ = std::fs::rename(&loading, &crashed);
            return Err(refuse());
        }
        // Without the marker the plugin still runs; only the blame is lost.
        let _ = std::fs::write(&loading, me);
        pending.insert(loading.clone(), ours + 1);
        drop(pending);
        let marker = Arc::new(Marker {
            path: loading,
            released: AtomicBool::new(false),
            proven: AtomicBool::new(false),
        });
        let watched = marker.clone();
        let thread = std::thread::Builder::new()
            .name("openwave-fx plugin guard".into())
            .spawn(move || {
                while !watched.released.load(Ordering::Acquire) {
                    if watched.proven.load(Ordering::Acquire) {
                        watched.release();
                        break;
                    }
                    std::thread::park_timeout(Duration::from_millis(250));
                }
            })
            .ok();
        Ok(Guard {
            marker,
            frames: 0,
            thread,
        })
    }

    /// On the audio thread: counts what the plugin got through.
    pub(crate) fn ran(&mut self, frames: usize, rate: f32) {
        self.frames = self.frames.saturating_add(frames);
        if self.frames as f32 >= PROVEN_SECONDS * rate {
            self.marker.proven.store(true, Ordering::Release);
        }
    }
}

impl Drop for Guard {
    fn drop(&mut self) {
        self.marker.release();
        if let Some(t) = self.thread.take() {
            t.thread().unpark();
            let _ = t.join();
        }
    }
}
