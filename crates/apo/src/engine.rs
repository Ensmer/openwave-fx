//! The parts of the filter that don't depend on Windows: building a
//! microphone's chain from the config, handing new chains to the audio thread
//! without blocking it, and watching the config file for changes.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, SystemTime};

use openwave_fx_control::{Config, MicConfig};
use openwave_fx_dsp::{Chain, Effect, EffectConfig, Vst3Config};
#[cfg(windows)]
use openwave_fx_vst3_host::{Plugin, Remote};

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
fn load_plugin(path: &Path, plugin: &Vst3Config) -> Result<Plugin, String> {
    openwave_fx_vst3_host::Policy::system(path.with_file_name("plugins")).load(plugin)
}

#[cfg(not(windows))]
type Plugin = openwave_fx_dsp::Gain;
#[cfg(not(windows))]
fn load_plugin(_path: &Path, plugin: &Vst3Config) -> Result<Plugin, String> {
    Err(format!("{}: VST3 plugins run on Windows only", plugin.path))
}

/// What a chain was built from, and the way to its plugins while it runs.
#[derive(Default)]
pub struct Live {
    effects: Vec<EffectConfig>,
    /// One per plugin in `effects`, in order; `None`: it was left out.
    #[cfg(windows)]
    plugins: Vec<Option<Remote>>,
}

impl Live {
    /// Makes the running chain match `effects` without rebuilding it, which
    /// works when nothing but plugins' settings differ: they take theirs as
    /// they run, so tuning one in its editor is heard without a gap. `false`:
    /// the chain must be rebuilt.
    pub fn update(&mut self, effects: &[EffectConfig]) -> bool {
        if effects.len() != self.effects.len() {
            return false;
        }
        let mut plugin = 0;
        let mut changes = Vec::new();
        for (old, new) in self.effects.iter().zip(effects) {
            if let (EffectConfig::Vst3(old), EffectConfig::Vst3(new)) = (old, new) {
                // One left out is tried again: by rebuilding.
                if !self.runs(plugin) || old.path != new.path || old.class != new.class {
                    return false;
                }
                if old.state != new.state {
                    changes.push((plugin, new));
                }
                plugin += 1;
            } else if old != new {
                return false;
            }
        }
        if !changes.into_iter().all(|(i, new)| self.set(i, new)) {
            return false;
        }
        self.effects = effects.to_vec();
        true
    }

    /// Whether a plugin has crashed since the last call: then the chain is to
    /// be rebuilt, which starts it afresh, or leaves it out if it keeps
    /// crashing. `log` is told.
    pub fn crashed(&self, log: &dyn Fn(&str)) -> bool {
        #[cfg(windows)]
        {
            let mut any = false;
            for e in self.plugins.iter().flatten().filter_map(Remote::crashed) {
                log(&format!("plugin crashed: {e}"));
                any = true;
            }
            any
        }
        #[cfg(not(windows))]
        {
            let _ = log;
            false
        }
    }

    #[cfg(windows)]
    fn runs(&self, plugin: usize) -> bool {
        self.plugins.get(plugin).is_some_and(Option::is_some)
    }

    #[cfg(windows)]
    fn set(&self, plugin: usize, config: &Vst3Config) -> bool {
        self.plugins[plugin]
            .as_ref()
            .is_some_and(|p| p.set_state(config))
    }

    #[cfg(not(windows))]
    fn runs(&self, _plugin: usize) -> bool {
        false
    }

    #[cfg(not(windows))]
    fn set(&self, _plugin: usize, _config: &Vst3Config) -> bool {
        false
    }
}

/// A chain ready to run (`None`: nothing to run), and its [`Live`].
#[derive(Default)]
pub struct Loaded {
    pub chain: Option<Chain>,
    pub live: Live,
}

/// The effects the config file at `path` gives `stream`'s microphone.
fn effects_for(path: &Path, stream: &Stream) -> Result<Vec<EffectConfig>, String> {
    let config = Config::load(path).map_err(|e| format!("{e:#}"))?;
    match mic_for(&config, &stream.endpoint) {
        Some(mic) => config.chain(&mic.id).map_err(|e| format!("{e:#}")),
        None => Ok(Vec::new()),
    }
}

/// The chain for `stream` from the config file at `path`, prepared and ready
/// to run. No chain: nothing to run (no file, no entry, disabled, empty).
/// A plugin that cannot run is left out, and `log` told why; the other
/// effects still run.
pub fn load_chain(path: &Path, stream: &Stream, log: &dyn Fn(&str)) -> Result<Loaded, String> {
    let effects = effects_for(path, stream)?;
    build(effects, stream, log, |plugin| load_plugin(path, plugin))
}

fn build(
    effects: Vec<EffectConfig>,
    stream: &Stream,
    log: &dyn Fn(&str),
    load: impl Fn(&Vst3Config) -> Result<Plugin, String>,
) -> Result<Loaded, String> {
    #[cfg(windows)]
    let mut plugins = Vec::new();
    let mut chain = Chain::with_plugins(&effects, |config| {
        let plugin = load(config)
            .map_err(|e| log(&format!("plugin left out: {e}")))
            .ok();
        #[cfg(windows)]
        plugins.push(plugin.as_ref().map(Plugin::remote));
        Ok(plugin.map(|p| Box::new(p) as Box<dyn Effect>))
    })
    .map_err(|e| e.to_string())?;
    chain.prepare(stream.sample_rate, stream.channels);
    #[cfg(windows)]
    for e in openwave_fx_vst3_host::take_errors() {
        log(&format!("plugin not running: {e}"));
    }
    Ok(Loaded {
        chain: (!chain.is_empty()).then_some(chain),
        live: Live {
            effects,
            #[cfg(windows)]
            plugins,
        },
    })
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

/// Rebuilds the chain whenever the config file changes or a plugin crashes, and
/// offers it.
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
    /// is now, and `live` came with it.
    pub fn start(
        path: PathBuf,
        stream: Stream,
        mut live: Live,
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
                    let crashed = live.crashed(&*log);
                    let now = stamp(&path);
                    if now == seen && !crashed {
                        continue;
                    }
                    seen = now;
                    // Only plugins' settings, or nothing of this mic's: no
                    // new chain.
                    if !crashed && effects_for(&path, &stream).is_ok_and(|e| live.update(&e)) {
                        continue;
                    }
                    match load_chain(&path, &stream, &*log) {
                        Ok(loaded) => {
                            let why = if crashed {
                                "restarted"
                            } else {
                                "config changed"
                            };
                            log(&format!(
                                "{why}: {} effects",
                                loaded.chain.as_ref().map_or(0, Chain::len)
                            ));
                            live = loaded.live;
                            handoff.offer(loaded.chain)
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
        // Left by an earlier run: process ids come round again.
        let path = dir.join(name);
        let _ = std::fs::remove_file(&path);
        path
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
            load_chain(&path, &stream(), &|_| {})
                .unwrap()
                .chain
                .is_none(),
            "no file"
        );
        std::fs::write(&path, gain_config(6.0206)).unwrap();
        let mut chain = load_chain(&path, &stream(), &|_| {}).unwrap().chain;
        assert!((run(&mut chain) - 0.5).abs() < 1e-3);
        let other = Stream {
            endpoint: "{00000000-0000-0000-0000-000000000000}".into(),
            ..stream()
        };
        assert!(load_chain(&path, &other, &|_| {}).unwrap().chain.is_none());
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
        let mut loaded = load_chain(&path, &stream(), &|m| {
            said.lock().unwrap().push(m.to_string())
        })
        .unwrap();
        let effects = effects_for(&path, &stream()).unwrap();
        assert!(
            !loaded.live.update(&effects),
            "a plugin left out is retried"
        );
        let mut chain = loaded.chain;
        assert!((run(&mut chain) - 0.5).abs() < 1e-3, "the gain still runs");
        let said = said.into_inner().unwrap();
        assert!(
            said.len() == 1 && said[0].starts_with("plugin left out: "),
            "{said:?}"
        );
    }

    #[cfg(windows)]
    #[test]
    fn a_plugins_new_settings_reach_it_as_it_runs() {
        use openwave_fx_vst3_host::State;

        let config = |gain: f64| {
            let mut plugin = Vst3Config {
                path: openwave_fx_test_plugin::dll().display().to_string(),
                ..Default::default()
            };
            State {
                component: Some(gain.to_le_bytes().to_vec()),
                controller: None,
            }
            .write_to(&mut plugin);
            vec![EffectConfig::Vst3(plugin)]
        };
        let load = |c: &Vst3Config| Plugin::load(c);
        let mut loaded = build(config(0.25), &stream(), &|m| panic!("{m}"), load).unwrap();
        assert!((run(&mut loaded.chain) - 0.125).abs() < 1e-6);
        assert!(loaded.live.update(&config(0.25)), "nothing changed");
        assert!(loaded.live.update(&config(1.0)));
        assert!((run(&mut loaded.chain) - 0.5).abs() < 1e-6, "same chain");
        // Anything else about the chain rebuilds it.
        let mut more = config(1.0);
        more.push(EffectConfig::Gain { gain: 1.0 });
        assert!(!loaded.live.update(&more));
        // So does a plugin that has been closed.
        loaded.chain = None;
        assert!(!loaded.live.update(&config(0.5)));
    }

    #[cfg(windows)]
    #[test]
    fn a_crashed_plugin_passes_dry_and_asks_for_a_new_chain() {
        use openwave_fx_vst3_host::State;

        let mut plugin = Vst3Config {
            path: openwave_fx_test_plugin::dll().display().to_string(),
            ..Default::default()
        };
        State {
            component: Some(
                openwave_fx_test_plugin::CRASH_PROCESSING
                    .to_le_bytes()
                    .to_vec(),
            ),
            controller: None,
        }
        .write_to(&mut plugin);
        let effects = vec![
            EffectConfig::Vst3(plugin),
            EffectConfig::Gain { gain: 6.0206 },
        ];
        let load = |c: &Vst3Config| Plugin::load(c);
        let mut loaded = build(effects, &stream(), &|m| panic!("{m}"), load).unwrap();
        let said = Mutex::new(Vec::new());
        let log = |m: &str| said.lock().unwrap().push(m.to_string());
        assert!(!loaded.live.crashed(&log));
        assert!((run(&mut loaded.chain) - 0.5).abs() < 1e-3, "the rest runs");
        assert!(loaded.live.crashed(&log));
        assert!(!loaded.live.crashed(&log), "once");
        let said = said.into_inner().unwrap();
        assert!(
            said.len() == 1 && said[0].starts_with("plugin crashed: "),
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
        let loaded = load_chain(&path, &stream(), &|_| {}).unwrap();
        let mut active = loaded.chain;
        let errors = Arc::new(Mutex::new(Vec::<String>::new()));
        let sink = errors.clone();
        let _w = Watcher::start(
            path.clone(),
            stream(),
            loaded.live,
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
