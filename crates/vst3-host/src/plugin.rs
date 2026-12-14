//! One plugin instance, run as an effect.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use openwave_fx_dsp::{Effect, Vst3Config};
use vst3::Steinberg::Vst::*;
use vst3::Steinberg::*;
use vst3::{ComPtr, ComWrapper};

use crate::com::{Changes, Stream, host};
use crate::crash::{self, Fault, guarded};
use crate::module::{self, Module};
use crate::policy::Guard;

/// The most frames handed to a plugin at once; longer blocks are split.
const BLOCK: usize = 4096;

/// What a plugin saves: its processor's settings, and its editor's.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct State {
    pub component: Option<Vec<u8>>,
    pub controller: Option<Vec<u8>>,
}

fn decode(what: &str, text: &Option<String>) -> Result<Option<Vec<u8>>, String> {
    text.as_deref()
        .map(|t| STANDARD.decode(t).map_err(|e| format!("bad {what}: {e}")))
        .transpose()
}

impl State {
    pub fn from_config(config: &Vst3Config) -> Result<Self, String> {
        Ok(State {
            component: decode("state", &config.state)?,
            controller: decode("controller-state", &config.controller_state)?,
        })
    }

    pub fn write_to(&self, config: &mut Vst3Config) {
        let text = |b: &Option<Vec<u8>>| b.as_ref().map(|b| STANDARD.encode(b));
        config.state = text(&self.component);
        config.controller_state = text(&self.controller);
    }
}

/// Why a plugin could not be loaded.
pub(crate) enum LoadError {
    Crashed(String),
    Other(String),
}

impl From<String> for LoadError {
    fn from(e: String) -> Self {
        LoadError::Other(e)
    }
}

impl From<LoadError> for String {
    fn from(e: LoadError) -> Self {
        match e {
            LoadError::Crashed(e) | LoadError::Other(e) => e,
        }
    }
}

impl From<Fault> for LoadError {
    fn from(_: Fault) -> Self {
        LoadError::Crashed("it crashed while loading".into())
    }
}

#[derive(Default)]
struct Shared {
    component: Mutex<Option<ComPtr<IComponent>>>,
    /// The plugin faulted: it must not be called again.
    faulted: AtomicBool,
    /// The fault was counted and reported.
    settled: AtomicBool,
    /// The DLL, and where to note that it is off.
    blame: OnceLock<(PathBuf, Option<PathBuf>)>,
}

/// A running plugin's processor, for giving it new settings from another
/// thread while it processes, as VST3 lets a host do, and for hearing that it
/// crashed. Empty once the plugin is closed.
#[derive(Clone, Default)]
pub struct Remote(Arc<Shared>);

// SAFETY: the one call made through it, `setState`, is the host's UI thread's
// to make whatever the audio thread is doing; the lock keeps it from racing
// the plugin's closing.
unsafe impl Send for Remote {}

impl Remote {
    fn component(&self) -> std::sync::MutexGuard<'_, Option<ComPtr<IComponent>>> {
        self.0.component.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn faulted(&self) -> bool {
        self.0.faulted.load(Ordering::Acquire)
    }

    /// Real-time safe.
    fn fault(&self) {
        self.0.faulted.store(true, Ordering::Release);
    }

    /// If the plugin has crashed since the last call, what to tell of it: it
    /// no longer processes, and a second crash soon after turns it off. Not
    /// for the audio thread.
    pub fn crashed(&self) -> Option<String> {
        if !self.faulted() || self.0.settled.swap(true, Ordering::AcqRel) {
            return None;
        }
        let (name, marker) = match self.0.blame.get() {
            Some((dll, marker)) => (dll.display().to_string(), marker.as_deref()),
            None => ("a plugin".to_string(), None),
        };
        Some(match marker {
            Some(m) if crash::count(m) => format!(
                "{name}: it crashed again, so it is off; `fxtool plugin allow` tries it again"
            ),
            _ => format!("{name}: it crashed"),
        })
    }

    /// Gives the plugin the settings `config` holds. `false` if it is closed,
    /// there are none, or it refused them.
    pub fn set_state(&self, config: &Vst3Config) -> bool {
        let Ok(Some(data)) = State::from_config(config).map(|s| s.component) else {
            return false;
        };
        let stream = Stream::with(data);
        let Some(ptr) = stream.to_com_ptr::<IBStream>() else {
            return false;
        };
        let component = self.component();
        let Some(c) = component.as_ref().filter(|_| !self.faulted()) else {
            return false;
        };
        match guarded(|| unsafe { c.setState(ptr.as_ptr()) }) {
            Ok(result) => result == kResultOk,
            Err(Fault) => {
                self.fault();
                false
            }
        }
    }
}

/// One side (input or output) of a plugin's buses, with the buffers.
#[derive(Default)]
struct Buses {
    /// Channels of each audio bus.
    channels: Vec<usize>,
    /// `BLOCK` samples per channel, per bus.
    samples: Vec<Vec<f32>>,
    pointers: Vec<Vec<*mut f32>>,
    buffers: Vec<AudioBusBuffers>,
}

impl Buses {
    fn new(channels: Vec<usize>) -> Self {
        Buses {
            samples: channels.iter().map(|&c| vec![0.0; c * BLOCK]).collect(),
            pointers: channels
                .iter()
                .map(|&c| vec![std::ptr::null_mut(); c])
                .collect(),
            buffers: channels
                .iter()
                .map(|&c| AudioBusBuffers {
                    numChannels: c as i32,
                    silenceFlags: 0,
                    __field0: AudioBusBuffers__type0 {
                        channelBuffers32: std::ptr::null_mut(),
                    },
                })
                .collect(),
            channels,
        }
    }

    /// Points the plugin's view at the sample buffers.
    fn point(&mut self) {
        for ((samples, pointers), buffer) in self
            .samples
            .iter_mut()
            .zip(&mut self.pointers)
            .zip(&mut self.buffers)
        {
            let base = samples.as_mut_ptr();
            for (i, p) in pointers.iter_mut().enumerate() {
                *p = unsafe { base.add(i * BLOCK) };
            }
            buffer.silenceFlags = 0;
            buffer.__field0.channelBuffers32 = pointers.as_mut_ptr();
        }
    }
}

/// A loaded plugin, processing with its saved state.
pub struct Plugin {
    component: ComPtr<IComponent>,
    processor: ComPtr<IAudioProcessor>,
    /// The host object the plugin holds.
    _host: ComPtr<FUnknown>,
    no_changes: ComWrapper<Changes>,
    reported: ComWrapper<Changes>,
    inputs: Buses,
    outputs: Buses,
    /// Channels of the stream it runs on.
    channels: usize,
    rate: f32,
    position: i64,
    active: bool,
    latency: usize,
    remote: Remote,
    /// Set while the plugin is new enough that a crash is blamed on it.
    pub(crate) guard: Option<Guard>,
}

// SAFETY: VST3 lets a processor be set up on one thread and run on another,
// one call at a time, which `&mut self` ensures.
unsafe impl Send for Plugin {}

impl Plugin {
    /// Loads the plugin `config` names and gives it its saved state. It runs
    /// only after [`Effect::prepare`].
    pub fn load(config: &Vst3Config) -> Result<Self, String> {
        let dll = module::resolve(Path::new(&config.path))?;
        let state = State::from_config(config)?;
        Self::load_dll(&dll, config.class.as_deref(), &state).map_err(String::from)
    }

    pub(crate) fn load_dll(
        dll: &Path,
        class: Option<&str>,
        state: &State,
    ) -> Result<Self, LoadError> {
        let module = module::load(dll)?;
        let module = module.lock().unwrap_or_else(|p| p.into_inner());
        let name = |e: LoadError| {
            let text = |e: String| format!("{}: {e}", dll.display());
            match e {
                LoadError::Crashed(e) => LoadError::Crashed(text(e)),
                LoadError::Other(e) => LoadError::Other(text(e)),
            }
        };
        // The lock is held outside the guard, so a fault cannot keep it.
        let plugin = guarded(|| {
            let cid = module.class(dll, class)?;
            Self::create(&module, &cid, state).map_err(LoadError::Other)
        })
        .map_err(|f| name(f.into()))?
        .map_err(name)?;
        let _ = plugin.remote.0.blame.set((dll.to_path_buf(), None));
        Ok(plugin)
    }

    pub(crate) fn create(module: &Module, cid: &TUID, state: &State) -> Result<Self, String> {
        let component: ComPtr<IComponent> = module.create(cid).ok_or("cannot create it")?;
        let host = host();
        if unsafe { component.initialize(host.as_ptr()) } != kResultOk {
            return Err("it did not initialize".into());
        }
        let Some(processor) = component.cast::<IAudioProcessor>() else {
            unsafe { component.terminate() };
            return Err("it does not process audio".into());
        };
        let plugin = Plugin {
            component,
            processor,
            _host: host,
            no_changes: Changes::input(&[]),
            reported: Changes::output(),
            inputs: Buses::default(),
            outputs: Buses::default(),
            channels: 0,
            rate: 0.0,
            position: 0,
            active: false,
            latency: 0,
            remote: Remote::default(),
            guard: None,
        };
        *plugin.remote.component() = Some(plugin.component.clone());
        let sample32 = SymbolicSampleSizes_::kSample32;
        if unsafe { plugin.processor.canProcessSampleSize(sample32) } != kResultOk {
            return Err("it cannot process 32-bit float audio".into());
        }
        if let Some(data) = &state.component {
            let stream = Stream::with(data.clone());
            let ptr = stream.to_com_ptr::<IBStream>().ok_or("no state stream")?;
            if unsafe { plugin.component.setState(ptr.as_ptr()) } != kResultOk {
                return Err("it did not accept its saved state".into());
            }
        }
        Ok(plugin)
    }

    /// A handle for changing its settings while it runs.
    pub fn remote(&self) -> Remote {
        self.remote.clone()
    }

    pub(crate) fn component(&self) -> &ComPtr<IComponent> {
        &self.component
    }

    /// Where to note that it is off, if it keeps crashing.
    pub(crate) fn blame(&mut self, dll: &Path, marker: PathBuf) {
        // Replaces what `load_dll` set.
        let shared = Arc::get_mut(&mut self.remote.0).expect("no handle given out yet");
        shared.blame = OnceLock::from((dll.to_path_buf(), Some(marker)));
    }

    /// The processor's settings, as the config saves them.
    pub fn component_state(&self) -> Option<Vec<u8>> {
        if self.remote.faulted() {
            return None;
        }
        let stream = ComWrapper::new(Stream::default());
        let ptr = stream.to_com_ptr::<IBStream>()?;
        match guarded(|| unsafe { self.component.getState(ptr.as_ptr()) }) {
            Ok(result) => (result == kResultOk).then(|| stream.data.borrow().clone()),
            Err(Fault) => {
                self.remote.fault();
                None
            }
        }
    }

    fn stop(&mut self) {
        if self.active {
            unsafe {
                self.processor.setProcessing(0);
                self.component.setActive(0);
            }
            self.active = false;
        }
    }

    fn arrangement(&self, dir: BusDirections, index: i32) -> SpeakerArrangement {
        let mut a: SpeakerArrangement = 0;
        unsafe {
            self.processor
                .getBusArrangement(dir as BusDirection, index, &mut a)
        };
        a
    }

    /// Asks for stereo on the main buses, for a mono stream too, then takes
    /// what the plugin settled on. Stereo is what every plugin is built for:
    /// some accept a mono layout and then crash in it, which here would take
    /// Windows' audio down.
    fn start(&mut self, rate: f32, channels: usize) -> Result<(), String> {
        self.stop();
        let audio = MediaTypes_::kAudio as MediaType;
        let (input, output) = (BusDirections_::kInput, BusDirections_::kOutput);
        let count =
            |d: BusDirections| unsafe { self.component.getBusCount(audio, d as BusDirection) };
        let (ins, outs) = (count(input), count(output));
        if ins < 1 || outs < 1 {
            return Err("it has no audio input or no output".into());
        }
        let wanted = (channels <= 2).then_some(SpeakerArr::kStereo);
        let mut in_a: Vec<_> = (0..ins).map(|i| self.arrangement(input, i)).collect();
        let mut out_a: Vec<_> = (0..outs).map(|i| self.arrangement(output, i)).collect();
        if let Some(wanted) = wanted {
            in_a[0] = wanted;
            out_a[0] = wanted;
            // Refused: it keeps its own layout, read back below.
            unsafe {
                self.processor
                    .setBusArrangements(in_a.as_mut_ptr(), ins, out_a.as_mut_ptr(), outs)
            };
        }
        let layout = |d: BusDirections, n: i32| -> Vec<usize> {
            (0..n)
                .map(|i| self.arrangement(d, i).count_ones() as usize)
                .collect()
        };
        let inputs = Buses::new(layout(input, ins));
        let outputs = Buses::new(layout(output, outs));
        if inputs.channels[0] == 0 || outputs.channels[0] == 0 {
            return Err("its main input or output has no channels".into());
        }
        let mut setup = ProcessSetup {
            processMode: ProcessModes_::kRealtime,
            symbolicSampleSize: SymbolicSampleSizes_::kSample32,
            maxSamplesPerBlock: BLOCK as i32,
            sampleRate: f64::from(rate),
        };
        if unsafe { self.processor.setupProcessing(&mut setup) } != kResultOk {
            return Err(format!("it cannot run at {rate} Hz"));
        }
        for (d, n) in [(input, ins), (output, outs)] {
            for i in 0..n {
                unsafe {
                    self.component
                        .activateBus(audio, d as BusDirection, i, u8::from(i == 0))
                };
            }
        }
        if unsafe { self.component.setActive(1) } != kResultOk {
            return Err("it did not start".into());
        }
        // Some plugins don't implement this and say so.
        unsafe { self.processor.setProcessing(1) };
        self.active = true;
        self.inputs = inputs;
        self.outputs = outputs;
        self.channels = channels;
        self.rate = rate;
        self.position = 0;
        self.latency = unsafe { self.processor.getLatencySamples() } as usize;
        Ok(())
    }

    /// Runs up to `BLOCK` frames in place.
    fn block(&mut self, frames: &mut [f32], changes: &ComWrapper<Changes>) {
        let ch = self.channels;
        let n = frames.len() / ch;
        // The main input: the stream's channels, the last one repeated to
        // fill (mono to stereo). Other inputs (side chains) hear silence.
        let main_in = self.inputs.channels[0];
        for c in 0..main_in {
            let to = &mut self.inputs.samples[0][c * BLOCK..c * BLOCK + n];
            if main_in == 1 && ch > 1 {
                for (s, f) in to.iter_mut().zip(frames.chunks_exact(ch)) {
                    *s = f.iter().sum::<f32>() / ch as f32;
                }
            } else {
                for (s, f) in to.iter_mut().zip(frames.chunks_exact(ch)) {
                    *s = f[c.min(ch - 1)];
                }
            }
        }
        for bus in &mut self.inputs.samples[1..] {
            bus.fill(0.0);
        }
        self.inputs.point();
        self.outputs.point();
        let mut context: ProcessContext = unsafe { std::mem::zeroed() };
        context.sampleRate = f64::from(self.rate);
        context.projectTimeSamples = self.position;
        context.tempo = 120.0;
        let parameters = |c: &ComWrapper<Changes>| {
            c.as_com_ref::<IParameterChanges>()
                .map_or(std::ptr::null_mut(), |p| p.as_ptr())
        };
        let mut data = ProcessData {
            processMode: ProcessModes_::kRealtime,
            symbolicSampleSize: SymbolicSampleSizes_::kSample32,
            numSamples: n as i32,
            numInputs: self.inputs.buffers.len() as i32,
            numOutputs: self.outputs.buffers.len() as i32,
            inputs: self.inputs.buffers.as_mut_ptr(),
            outputs: self.outputs.buffers.as_mut_ptr(),
            inputParameterChanges: parameters(changes),
            outputParameterChanges: parameters(&self.reported),
            inputEvents: std::ptr::null_mut(),
            outputEvents: std::ptr::null_mut(),
            processContext: &mut context,
        };
        self.position += n as i64;
        match guarded(|| unsafe { self.processor.process(&mut data) }) {
            Ok(result) if result == kResultOk => {}
            Ok(_) => return, // the block stays dry
            Err(Fault) => {
                self.remote.fault();
                return;
            }
        }
        let out_ch = self.outputs.channels[0];
        let out = &self.outputs.samples[0];
        for (i, frame) in frames.chunks_exact_mut(ch).enumerate() {
            for (c, s) in frame.iter_mut().enumerate() {
                let v = if ch == 1 && out_ch > 1 {
                    0.5 * (out[i] + out[BLOCK + i])
                } else {
                    out[c.min(out_ch - 1) * BLOCK + i]
                };
                // Never hand apps a NaN.
                *s = if v.is_finite() { v } else { 0.0 };
            }
        }
    }

    /// Delivers parameter changes to the processor with a moment of silence,
    /// as the editor does with no audio running.
    pub(crate) fn apply(&mut self, edits: &[(u32, f64)]) {
        if !self.active || self.remote.faulted() || edits.is_empty() {
            return;
        }
        let changes = Changes::input(edits);
        let mut silence = vec![0.0; 64 * self.channels];
        self.block(&mut silence, &changes);
    }
}

impl Effect for Plugin {
    /// A plugin that cannot run in this format passes audio through; the
    /// reason is in [`take_errors`].
    fn prepare(&mut self, sample_rate: f32, channels: usize) {
        if self.remote.faulted() {
            return;
        }
        let started = guarded(|| {
            let result = self.start(sample_rate, channels.max(1));
            if result.is_err() {
                self.stop();
            }
            result
        });
        match started {
            Ok(Ok(())) => {}
            Ok(Err(e)) => errors().push(e),
            Err(Fault) => self.remote.fault(),
        }
    }

    fn process(&mut self, frames: &mut [f32]) {
        if !self.active || self.remote.faulted() {
            return;
        }
        let changes = self.no_changes.clone();
        for chunk in frames.chunks_mut(BLOCK * self.channels) {
            self.block(chunk, &changes);
            if self.remote.faulted() {
                return;
            }
        }
        if let Some(guard) = &mut self.guard {
            guard.ran(frames.len() / self.channels, self.rate);
        }
    }

    fn latency(&self) -> usize {
        if self.active && !self.remote.faulted() {
            self.latency
        } else {
            0
        }
    }
}

impl Drop for Plugin {
    fn drop(&mut self) {
        // No handle reaches it past here.
        let handle = self.remote.component().take();
        if !self.remote.faulted() {
            let closed = guarded(|| {
                self.stop();
                unsafe { self.component.terminate() };
            });
            if closed.is_err() {
                self.remote.fault();
            }
        }
        if self.remote.faulted() {
            // Not yet heard of: with the other errors.
            if let Some(e) = self.remote.crashed() {
                errors().push(e);
            }
            // Destroying it would call into it: keep a reference for good.
            let _ = guarded(|| {
                std::mem::forget(self.component.clone());
                std::mem::forget(self.processor.clone());
            });
            std::mem::forget(handle);
        }
    }
}

static ERRORS: Mutex<Vec<String>> = Mutex::new(Vec::new());

fn errors() -> std::sync::MutexGuard<'static, Vec<String>> {
    ERRORS.lock().unwrap_or_else(|p| p.into_inner())
}

/// Why plugins could not be set up since the last call, for a log.
pub fn take_errors() -> Vec<String> {
    std::mem::take(&mut *errors())
}
