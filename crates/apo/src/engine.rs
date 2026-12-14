//! The parts of the filter that don't depend on Windows: building a
//! microphone's chain from the config, handing new chains to the audio thread
//! without blocking it, and watching the config file for changes.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, SystemTime};

use openwave_fx_control::{Config, MicConfig};
use openwave_fx_dsp::{Chain, Effect, Vst3Config};

/// How often the config file is checked for changes.
pub const POLL: Duration = Duration::from_millis(250);

/// The stream a chain is built for.
#[derive(Clone, Debug, PartialEq)]
pub struct Stream {
    /// The microphone: Windows' endpoint ID, or the GUID at its end.
    pub endpoint: String,
    pub sample_rate: f32,
    pub channels: usize,
}

/// Whether `id` (from the config) names `endpoint`. The audio engine gives
/// the filter only the endpoint's GUID, the last part of the full ID.
pub fn same_endpoint(id: &str, endpoint: &str) -> bool {
    let (id, endpoint) = (id.to_ascii_lowercase(), endpoint.to_ascii_lowercase());
    !endpoint.is_empty() && (id == endpoint || id.ends_with(&format!(".{endpoint}")))
}

/// The microphone's settings in `config`, if it has any.
pub fn mic_for<'a>(config: &'a Config, endpoint: &str) -> Option<&'a MicConfig> {
    config.mics.iter().find(|m| same_endpoint(&m.id, endpoint))
}

/// A plugin, through the policy for what may load in the audio engine; crash
/// markers go next to the config at `path`.
#[cfg(windows)]
fn load_plugin(path: &Path, plugin: &Vst3Config) -> Result<Box<dyn Effect>, String> {
    openwave_fx_vst3_host::Policy::system(path.with_file_name("plugins")).load(plugin)
}

#[cfg(not(windows))]
fn load_plugin(_path: &Path, plugin: &Vst3Config) -> Result<Box<dyn Effect>, String> {
    Err(format!("{}: VST3 plugins run on Windows only", plugin.path))
}

/// The chain for `stream` from the config file at `path`, prepared and ready
/// to run. `Ok(None)`: nothing to run (no file, no entry, disabled, empty).
/// A plugin that cannot run is left out, and `log` told why; the other
/// effects still run.
pub fn load_chain(
    path: &Path,
    stream: &Stream,
    log: &dyn Fn(&str),
) -> Result<Option<Chain>, String> {
    let config = Config::load(path).map_err(|e| format!("{e:#}"))?;
    let Some(mic) = mic_for(&config, &stream.endpoint) else {
        return Ok(None);
    };
    let effects = mic.chain().map_err(|e| format!("{e:#}"))?;
    if effects.is_empty() {
        return Ok(None);
    }
    let mut chain = Chain::with_plugins(&effects, |plugin| {
        Ok(load_plugin(path, plugin)
            .map_err(|e| log(&format!("plugin left out: {e}")))
            .ok())
    })
    .map_err(|e| e.to_string())?;
    chain.prepare(stream.sample_rate, stream.channels);
    #[cfg(windows)]
    for e in openwave_fx_vst3_host::take_errors() {
        log(&format!("plugin not running: {e}"));
    }
    Ok((!chain.is_empty()).then_some(chain))
}

/// Hands chains built elsewhere to the audio thread, which never waits for
/// it: it only tries the lock, and never frees memory (the chain it replaces
/// is left here and dropped by the next [`Handoff::offer`] or
/// [`Handoff::collect`]).
#[derive(Default)]
pub struct Handoff {
    slot: Mutex<Slot>,
}

#[derive(Default)]
struct Slot {
    chain: Option<Chain>,
    /// `chain` is new, not yet taken.
    fresh: bool,
}

impl Handoff {
    /// Offers a new chain (`None`: run nothing).
    pub fn offer(&self, chain: Option<Chain>) {
        let mut slot = self.slot.lock().unwrap_or_else(|p| p.into_inner());
        slot.chain = chain;
        slot.fresh = true;
    }

    /// Drops the chain the audio thread replaced.
    pub fn collect(&self) {
        let mut slot = self.slot.lock().unwrap_or_else(|p| p.into_inner());
        if !slot.fresh {
            slot.chain = None;
        }
    }

    /// Empties the slot, when no stream runs: nothing is left pending for
    /// the next stream to pick up.
    pub fn clear(&self) {
        let mut slot = self.slot.lock().unwrap_or_else(|p| p.into_inner());
        slot.chain = None;
        slot.fresh = false;
    }

    /// On the audio thread: swaps in an offered chain, if there is one and
    /// the lock is free. Real-time safe.
    pub fn take(&self, active: &mut Option<Chain>) -> bool {
        let Ok(mut slot) = self.slot.try_lock() else {
            return false;
        };
        if !slot.fresh {
            return false;
        }
        std::mem::swap(active, &mut slot.chain);
        slot.fresh = false;
        true
    }
}

/// Where the watcher reports: a changed chain, or why the file was not used
/// (prefixed `config error: `).
pub type Log = Box<dyn Fn(&str) + Send>;

/// Rebuilds the chain whenever the config file changes, and offers it.
pub struct Watcher {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

/// What identifies a version of the config file.
fn stamp(path: &Path) -> Option<(SystemTime, u64)> {
    let meta = std::fs::metadata(path).ok()?;
    Some((meta.modified().ok()?, meta.len()))
}

impl Watcher {
    /// Watches `path`; the chain offered so far was built from the file as it
    /// is now.
    pub fn start(
        path: PathBuf,
        stream: Stream,
        handoff: Arc<Handoff>,
        log: Log,
    ) -> std::io::Result<Self> {
        let stop = Arc::new(AtomicBool::new(false));
        let flag = stop.clone();
        let mut seen = stamp(&path);
        let thread = thread::Builder::new()
            .name("openwave-fx config".into())
            .spawn(move || {
                while !flag.load(Ordering::Acquire) {
                    thread::park_timeout(POLL);
                    handoff.collect();
                    let now = stamp(&path);
                    if now == seen {
                        continue;
                    }
                    seen = now;
                    match load_chain(&path, &stream, &*log) {
                        Ok(chain) => {
                            log(&format!(
                                "config changed: {} effects",
                                chain.as_ref().map_or(0, Chain::len)
                            ));
                            handoff.offer(chain)
                        }
                        // A half-written or broken file: keep what runs.
                        Err(e) => log(&format!("config error: {e}")),
                    }
                }
            })?;
        Ok(Self {
            stop,
            thread: Some(thread),
        })
    }
}

impl Drop for Watcher {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(t) = self.thread.take() {
            t.thread().unpark();
            let _ = t.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    const ID: &str = "{0.0.1.00000000}.{9fe3d5ee-c1ec-4058-a34c-fa51f3f42f9b}";
    const GUID: &str = "{9FE3D5EE-C1EC-4058-A34C-FA51F3F42F9B}";

    fn stream() -> Stream {
        Stream {
            endpoint: GUID.into(),
            sample_rate: 48000.0,
            channels: 1,
        }
    }

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("openwave-fx-engine-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir.join(name)
    }

    fn gain_config(gain: f32) -> String {
        format!("[[mic]]\nid = \"{ID}\"\n\n[[mic.effect]]\ntype = \"gain\"\ngain = {gain}\n")
    }

    fn run(chain: &mut Option<Chain>) -> f32 {
        let mut x = [0.25f32; 4];
        if let Some(c) = chain {
            c.process(&mut x);
        }
        x[0]
    }

    #[test]
    fn matches_the_endpoint_by_guid_or_full_id() {
        assert!(same_endpoint(ID, GUID));
        assert!(same_endpoint(ID, ID));
        assert!(!same_endpoint(ID, "{9fe3d5ee}"));
        assert!(!same_endpoint(ID, ""));
        assert!(!same_endpoint("{0.0.1.00000000}.{other}", GUID));
    }

    #[test]
    fn loads_the_mic_chain() {
        let path = temp("load.toml");
        assert!(
            load_chain(&path, &stream(), &|_| {}).unwrap().is_none(),
            "no file"
        );
        std::fs::write(&path, gain_config(6.0206)).unwrap();
        let mut chain = load_chain(&path, &stream(), &|_| {}).unwrap();
        assert!((run(&mut chain) - 0.5).abs() < 1e-3);
        let other = Stream {
            endpoint: "{00000000-0000-0000-0000-000000000000}".into(),
            ..stream()
        };
        assert!(load_chain(&path, &other, &|_| {}).unwrap().is_none());
        std::fs::write(&path, "[[mic]]\nid = 3\n").unwrap();
        assert!(load_chain(&path, &stream(), &|_| {}).is_err());
    }

    #[test]
    fn a_plugin_that_cannot_load_is_left_out() {
        let path = temp("plugin.toml");
        let text = format!(
            "{}\n[[mic.effect]]\ntype = \"vst3\"\npath = 'C:\\nowhere\\x.vst3'\n",
            gain_config(6.0206)
        );
        std::fs::write(&path, text).unwrap();
        let said = Mutex::new(Vec::new());
        let mut chain = load_chain(&path, &stream(), &|m| {
            said.lock().unwrap().push(m.to_string())
        })
        .unwrap();
        assert!((run(&mut chain) - 0.5).abs() < 1e-3, "the gain still runs");
        let said = said.into_inner().unwrap();
        assert!(
            said.len() == 1 && said[0].starts_with("plugin left out: "),
            "{said:?}"
        );
    }

    #[test]
    fn handoff_swaps_without_blocking() {
        let h = Handoff::default();
        let mut active = None;
        assert!(!h.take(&mut active), "nothing offered");
        let mut chain =
            Chain::new(&[openwave_fx_dsp::EffectConfig::Gain { gain: 6.0206 }]).unwrap();
        chain.prepare(48000.0, 1);
        h.offer(Some(chain));
        {
            let _busy = h.slot.lock().unwrap();
            assert!(!h.take(&mut active), "lock held: no wait");
        }
        assert!(h.take(&mut active));
        assert!((run(&mut active) - 0.5).abs() < 1e-3);
        assert!(!h.take(&mut active), "taken once");
        h.offer(None);
        assert!(h.take(&mut active));
        assert!(active.is_none());
        // The replaced chain waits in the slot to be dropped off the audio thread.
        assert!(h.slot.lock().unwrap().chain.is_some());
        h.collect();
        assert!(h.slot.lock().unwrap().chain.is_none());
    }

    #[test]
    fn watcher_picks_up_changes() {
        let path = temp("watch.toml");
        std::fs::write(&path, gain_config(6.0206)).unwrap();
        let handoff = Arc::new(Handoff::default());
        let mut active = load_chain(&path, &stream(), &|_| {}).unwrap();
        let errors = Arc::new(Mutex::new(Vec::<String>::new()));
        let sink = errors.clone();
        let _w = Watcher::start(
            path.clone(),
            stream(),
            handoff.clone(),
            Box::new(move |e| sink.lock().unwrap().push(e.into())),
        )
        .unwrap();

        let wait_for = |active: &mut Option<Chain>, want: f32| {
            let start = Instant::now();
            while start.elapsed() < Duration::from_secs(5) {
                handoff.take(active);
                if (run(active) - want).abs() < 1e-3 {
                    return true;
                }
                thread::sleep(Duration::from_millis(20));
            }
            false
        };
        // Different length too, so the change shows even within the file
        // system's time resolution.
        std::fs::write(&path, gain_config(-6.0206)).unwrap();
        assert!(wait_for(&mut active, 0.125));
        std::fs::write(&path, "not toml [").unwrap();
        let start = Instant::now();
        let has_error = || {
            errors
                .lock()
                .unwrap()
                .iter()
                .any(|e| e.starts_with("config error: "))
        };
        while !has_error() && start.elapsed() < Duration::from_secs(5) {
            thread::sleep(Duration::from_millis(20));
        }
        assert!(has_error());
        assert!(
            wait_for(&mut active, 0.125),
            "a broken file keeps what runs"
        );
        std::fs::remove_file(&path).unwrap();
        assert!(wait_for(&mut active, 0.25), "no file: nothing runs");
    }
}
