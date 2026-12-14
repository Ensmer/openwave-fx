//! The COM object Windows' audio engine creates for each stream of a
//! microphone that has the filter.
//!
//! Call order (from the audio engine): `Initialize` once, with the endpoint's
//! property store; `IsInputFormatSupported` / `IsOutputFormatSupported` while
//! it picks a format; `LockForProcess` with the chosen format; `APOProcess`
//! on the real-time thread for each block; `UnlockForProcess` when the stream
//! stops. Only `APOProcess`, `CalcInputFrames` and `CalcOutputFrames` run on
//! the real-time thread: they don't wait, allocate or free.

#![allow(non_snake_case)]

use std::mem::size_of;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use openwave_fx_dsp::Chain;
use windows::Win32::Foundation::{E_INVALIDARG, E_OUTOFMEMORY, E_POINTER, HANDLE, PROPERTYKEY};
use windows::Win32::Media::Audio::Apo::*;
use windows::Win32::Media::Audio::PKEY_AudioEndpoint_GUID;
use windows::Win32::System::Com::CoTaskMemAlloc;
use windows::Win32::System::Com::StructuredStorage::{PropVariantClear, PropVariantToBSTR};
use windows::Win32::UI::Shell::PropertiesSystem::IPropertyStore;
use windows::core::{GUID, Ref, Result, implement};

use crate::engine::{Handoff, Loaded, Stream, Watcher, load_chain};
use crate::{CLSID, log};

/// `KSDATAFORMAT_SUBTYPE_IEEE_FLOAT`: 32-bit float samples.
const IEEE_FLOAT: GUID = GUID::from_u128(0x00000003_0000_0010_8000_00aa00389b71);

/// The audio engine's own processing runs in float; only that is accepted.
fn float_format(t: &IAudioMediaType) -> Result<UNCOMPRESSEDAUDIOFORMAT> {
    let mut f = UNCOMPRESSEDAUDIOFORMAT::default();
    unsafe { t.GetUncompressedAudioFormat(&mut f)? };
    if f.guidFormatType != IEEE_FLOAT
        || f.dwBytesPerSampleContainer != 4
        || f.dwValidBitsPerSample != 32
        || f.dwSamplesPerFrame == 0
        || f.fFramesPerSecond <= 0.0
    {
        return Err(APOERR_FORMAT_NOT_SUPPORTED.into());
    }
    Ok(f)
}

/// A format for messages, e.g. "48000 Hz, 1 ch, 32-bit float".
fn describe(t: &IAudioMediaType) -> String {
    let mut f = UNCOMPRESSEDAUDIOFORMAT::default();
    if unsafe { t.GetUncompressedAudioFormat(&mut f) }.is_err() {
        return "(unknown format)".into();
    }
    let kind = if f.guidFormatType == IEEE_FLOAT {
        "float"
    } else {
        "integer"
    };
    format!(
        "{} Hz, {} ch, {}-bit {kind} in {} bytes",
        f.fFramesPerSecond,
        f.dwSamplesPerFrame,
        f.dwValidBitsPerSample,
        f.dwBytesPerSampleContainer
    )
}

/// Float at the same rate on both sides. The channels may differ: an app
/// recording in stereo from a mono mic asks the filter for stereo out, and
/// Windows leaves the filter out of that app's sound if it says no.
fn check_format(
    opposite: Ref<IAudioMediaType>,
    requested: Ref<IAudioMediaType>,
) -> Result<IAudioMediaType> {
    let requested = requested.ok()?;
    let f = float_format(requested)
        .inspect_err(|_| log(&format!("format refused: {}", describe(requested))))?;
    if let Some(opp) = opposite.as_ref() {
        let o = float_format(opp)
            .inspect_err(|_| log(&format!("format refused: other side is {}", describe(opp))))?;
        if o.fFramesPerSecond != f.fFramesPerSecond {
            log(&format!(
                "format refused: {} against {} on the other side",
                describe(requested),
                describe(opp)
            ));
            return Err(APOERR_FORMAT_NOT_SUPPORTED.into());
        }
    }
    Ok(requested.clone())
}

/// Copies `src` (`in_ch` channels) to `dst` (`out_ch` channels): mono goes
/// to every channel, several channels to mono are averaged, otherwise the
/// shared channels are copied and the rest silenced.
fn remix(src: &[f32], in_ch: usize, dst: &mut [f32], out_ch: usize) {
    if in_ch == 0 || out_ch == 0 {
        return;
    }
    for (i, o) in src.chunks_exact(in_ch).zip(dst.chunks_exact_mut(out_ch)) {
        if in_ch == 1 {
            o.fill(i[0]);
        } else if out_ch == 1 {
            o[0] = i.iter().sum::<f32>() / in_ch as f32;
        } else {
            let k = in_ch.min(out_ch);
            o[..k].copy_from_slice(&i[..k]);
            o[k..].fill(0.0);
        }
    }
}

/// The input as the output, effects or not: a copy, or a remix when the
/// channels differ.
fn pass(
    input: &APO_CONNECTION_PROPERTY,
    output: &APO_CONNECTION_PROPERTY,
    frames: usize,
    in_ch: usize,
    out_ch: usize,
) {
    if in_ch == out_ch {
        copy(input, output, frames * in_ch);
    } else if input.pBuffer != 0 && output.pBuffer != 0 && input.pBuffer != output.pBuffer {
        let (src, dst) = unsafe {
            (
                std::slice::from_raw_parts(input.pBuffer as *const f32, frames * in_ch),
                std::slice::from_raw_parts_mut(output.pBuffer as *mut f32, frames * out_ch),
            )
        };
        remix(src, in_ch, dst, out_ch);
    }
}

/// A processing mode's name, for the log.
fn mode_name(mode: &GUID) -> String {
    const NAMES: [(GUID, &str); 6] = [
        (
            GUID::from_u128(0xc18e2f7e_933d_4965_b7d1_1eef228d2af3),
            "default",
        ),
        (
            GUID::from_u128(0x9e90ea20_b493_4fd1_a1a8_7e1361a956cf),
            "raw",
        ),
        (
            GUID::from_u128(0x98951333_b9cd_48b1_a0a3_ff40682d73f7),
            "communications",
        ),
        (
            GUID::from_u128(0xfc1cfc9b_b9d9_4cfa_b5ca_67b8f1c2a6a1),
            "speech",
        ),
        (
            GUID::from_u128(0x4780004e_7133_41d8_8c74_660dadd2c0ee),
            "media",
        ),
        (
            GUID::from_u128(0xb26feb0d_ec94_477c_9494_d1ab8e753f6e),
            "movie",
        ),
    ];
    NAMES
        .iter()
        .find(|(g, _)| g == mode)
        .map_or_else(|| format!("{mode:?}"), |(_, n)| n.to_string())
}

/// The endpoint GUID from its property store, e.g.
/// `{9FE3D5EE-C1EC-4058-A34C-FA51F3F42F9B}`.
fn endpoint_guid(props: &IPropertyStore) -> Result<String> {
    let key: PROPERTYKEY = PKEY_AudioEndpoint_GUID;
    let mut value = unsafe { props.GetValue(&key)? };
    let text = unsafe { PropVariantToBSTR(&value) };
    let _ = unsafe { PropVariantClear(&mut value) };
    Ok(text?.display().to_string())
}

/// Everything outside the real-time thread.
#[derive(Default)]
struct Setup {
    initialized: bool,
    /// The microphone, once known; `None`: run nothing.
    endpoint: Option<String>,
    config: Option<PathBuf>,
    /// While locked for processing.
    stream: Option<Stream>,
    watcher: Option<Watcher>,
}

/// The real-time thread's state.
#[derive(Default)]
struct Rt {
    active: Option<Chain>,
    channels: usize,
    /// Where the effects run when the output has other channels than the
    /// input: sized at lock time, so the audio thread never allocates.
    scratch: Vec<f32>,
    stats: Stats,
}

/// What a stream carried, for the log when it ends.
#[derive(Default)]
struct Stats {
    blocks: u64,
    sound: u64,
    samples: u64,
    /// Sums of squares before and after the effects.
    before: f64,
    after: f64,
}

impl Stats {
    fn report(&self) -> String {
        let db = |sum: f64| {
            if self.samples == 0 || sum <= 0.0 {
                "silence".to_string()
            } else {
                format!("{:.1} dBFS", 10.0 * (sum / self.samples as f64).log10())
            }
        };
        format!(
            "{} blocks, {} with sound; level before effects {}, after {}",
            self.blocks,
            self.sound,
            db(self.before),
            db(self.after)
        )
    }
}

#[implement(
    IAudioProcessingObject,
    IAudioProcessingObjectRT,
    IAudioProcessingObjectConfiguration,
    IAudioSystemEffects2
)]
#[derive(Default)]
pub struct Apo {
    setup: Mutex<Setup>,
    rt: Mutex<Rt>,
    /// The stream's input and output channels, for the audio thread when
    /// `rt` is busy.
    channels: AtomicUsize,
    out_channels: AtomicUsize,
    /// Whether this stream's first block was reported.
    reported: AtomicBool,
    handoff: Arc<Handoff>,
}

impl Apo {
    fn setup(&self) -> MutexGuard<'_, Setup> {
        self.setup.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn rt(&self) -> MutexGuard<'_, Rt> {
        self.rt.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// The chain for `stream`; logs why there is none.
    fn build(&self, setup: &Setup, stream: &Stream) -> Loaded {
        let Some(path) = setup.config.as_ref() else {
            return Loaded::default();
        };
        load_chain(path, stream, &log).unwrap_or_else(|e| {
            log(&format!("{}: {e}", path.display()));
            Loaded::default()
        })
    }
}

impl IAudioProcessingObject_Impl for Apo_Impl {
    fn Reset(&self) -> Result<()> {
        let setup = self.setup();
        if let Some(stream) = &setup.stream {
            // The watcher finds its handles closed at the next change, and
            // rebuilds.
            let chain = self.build(&setup, stream).chain;
            self.rt().active = chain;
        }
        Ok(())
    }

    fn GetLatency(&self) -> Result<i64> {
        let setup = self.setup();
        let frames = self.rt().active.as_ref().map_or(0, Chain::latency);
        let rate = setup.stream.as_ref().map_or(48000.0, |s| s.sample_rate);
        // In 100 ns units.
        Ok((frames as f64 * 1e7 / rate as f64).round() as i64)
    }

    fn GetRegistrationProperties(&self) -> Result<*mut APO_REG_PROPERTIES> {
        let p =
            unsafe { CoTaskMemAlloc(size_of::<APO_REG_PROPERTIES>()) } as *mut APO_REG_PROPERTIES;
        if p.is_null() {
            return Err(E_OUTOFMEMORY.into());
        }
        unsafe { p.write(registration()) };
        Ok(p)
    }

    fn Initialize(&self, cbdatasize: u32, pbydata: *const u8) -> Result<()> {
        let mut setup = self.setup();
        if setup.initialized {
            return Err(APOERR_ALREADY_INITIALIZED.into());
        }
        let size = cbdatasize as usize;
        let mut mode = String::new();
        if size > 0 {
            if pbydata.is_null() || size < size_of::<APOInitBaseStruct>() {
                return Err(E_INVALIDARG.into());
            }
            let base = unsafe { &*(pbydata as *const APOInitBaseStruct) };
            if base.cbSize as usize != size {
                return Err(E_INVALIDARG.into());
            }
            if base.clsid != CLSID {
                return Err(APOERR_INVALID_APO_CLSID.into());
            }
            // All three versions start with the base and the endpoint's
            // property store; the later two say if this is only a look.
            let (discovery, m) = if size == size_of::<APOInitSystemEffects2>() {
                let init = unsafe { &*(pbydata as *const APOInitSystemEffects2) };
                (
                    init.InitializeForDiscoveryOnly.as_bool(),
                    Some(init.AudioProcessingMode),
                )
            } else if size == size_of::<APOInitSystemEffects3>() {
                let init = unsafe { &*(pbydata as *const APOInitSystemEffects3) };
                (
                    init.InitializeForDiscoveryOnly.as_bool(),
                    Some(init.AudioProcessingMode),
                )
            } else {
                (false, None)
            };
            if let Some(m) = m {
                let look = if discovery { ", discovery only" } else { "" };
                mode = format!(", {} mode{look}", mode_name(&m));
            }
            if size >= size_of::<APOInitSystemEffects>() && !discovery {
                let init = unsafe { &*(pbydata as *const APOInitSystemEffects) };
                if let Some(props) = Option::as_ref(&init.pAPOEndpointProperties) {
                    match endpoint_guid(props) {
                        Ok(guid) => setup.endpoint = Some(guid),
                        Err(e) => log(&format!("no endpoint GUID: {e}")),
                    }
                }
            }
        }
        if setup.endpoint.is_some() {
            match openwave_fx_control::config::default_path() {
                Ok(path) => setup.config = Some(path),
                Err(e) => log(&format!("no config path: {e:#}")),
            }
        }
        log(&format!(
            "initialized ({size} bytes{mode}): endpoint {}, config {}",
            setup.endpoint.as_deref().unwrap_or("unknown"),
            setup
                .config
                .as_ref()
                .map_or("none".into(), |p| p.display().to_string())
        ));
        setup.initialized = true;
        Ok(())
    }

    fn IsInputFormatSupported(
        &self,
        poppositeformat: Ref<IAudioMediaType>,
        prequestedinputformat: Ref<IAudioMediaType>,
    ) -> Result<IAudioMediaType> {
        check_format(poppositeformat, prequestedinputformat)
    }

    fn IsOutputFormatSupported(
        &self,
        poppositeformat: Ref<IAudioMediaType>,
        prequestedoutputformat: Ref<IAudioMediaType>,
    ) -> Result<IAudioMediaType> {
        check_format(poppositeformat, prequestedoutputformat)
    }

    fn GetInputChannelCount(&self) -> Result<u32> {
        Ok(self
            .setup()
            .stream
            .as_ref()
            .map_or(0, |s| s.channels as u32))
    }
}

impl IAudioProcessingObjectConfiguration_Impl for Apo_Impl {
    fn LockForProcess(
        &self,
        u32numinputconnections: u32,
        ppinputconnections: *const *const APO_CONNECTION_DESCRIPTOR,
        u32numoutputconnections: u32,
        ppoutputconnections: *const *const APO_CONNECTION_DESCRIPTOR,
    ) -> Result<()> {
        let result = (|| {
            let mut setup = self.setup();
            if !setup.initialized {
                return Err(APOERR_NOT_INITIALIZED.into());
            }
            if setup.stream.is_some() {
                return Err(APOERR_APO_LOCKED.into());
            }
            if u32numinputconnections != 1 || u32numoutputconnections != 1 {
                return Err(APOERR_NUM_CONNECTIONS_INVALID.into());
            }
            if ppinputconnections.is_null() || ppoutputconnections.is_null() {
                return Err(E_POINTER.into());
            }
            let (input, output) = unsafe { (*ppinputconnections, *ppoutputconnections) };
            if input.is_null() || output.is_null() {
                return Err(E_POINTER.into());
            }
            let (input, output) = unsafe { (&*input, &*output) };
            let (Some(fin), Some(fout)) = (
                Option::as_ref(&input.pFormat),
                Option::as_ref(&output.pFormat),
            ) else {
                return Err(APOERR_INVALID_CONNECTION_FORMAT.into());
            };
            let f = float_format(fin)?;
            let o = float_format(fout)?;
            if o.fFramesPerSecond != f.fFramesPerSecond {
                return Err(APOERR_INVALID_CONNECTION_FORMAT.into());
            }

            let stream = Stream {
                endpoint: setup.endpoint.clone().unwrap_or_default(),
                sample_rate: f.fFramesPerSecond,
                channels: f.dwSamplesPerFrame as usize,
            };
            let out_channels = o.dwSamplesPerFrame as usize;
            let scratch = if out_channels == stream.channels {
                Vec::new()
            } else {
                vec![0.0; input.u32MaxFrameCount as usize * stream.channels]
            };
            let Loaded { chain, live } = self.build(&setup, &stream);
            log(&format!(
                "stream {} Hz, {} ch{}, endpoint {}: {}",
                stream.sample_rate,
                stream.channels,
                if out_channels == stream.channels {
                    String::new()
                } else {
                    format!(" (out {out_channels} ch)")
                },
                if stream.endpoint.is_empty() {
                    "unknown"
                } else {
                    &stream.endpoint
                },
                match &chain {
                    Some(c) => format!("{} effects", c.len()),
                    None => "no effects for this mic".into(),
                }
            ));
            {
                let mut rt = self.rt();
                rt.active = chain;
                rt.channels = stream.channels;
                rt.scratch = scratch;
                self.channels.store(stream.channels, Ordering::Relaxed);
                self.out_channels.store(out_channels, Ordering::Relaxed);
                self.reported.store(false, Ordering::Relaxed);
            }
            if let Some(path) = setup.config.clone() {
                match Watcher::start(
                    path,
                    stream.clone(),
                    live,
                    self.handoff.clone(),
                    Box::new(log),
                ) {
                    Ok(w) => setup.watcher = Some(w),
                    Err(e) => log(&format!("cannot watch the config: {e}")),
                }
            }
            setup.stream = Some(stream);
            Ok(())
        })();
        if let Err(e) = &result {
            log(&format!("stream refused: {e}"));
        }
        result
    }

    fn UnlockForProcess(&self) -> Result<()> {
        let mut setup = self.setup();
        if setup.stream.take().is_none() {
            return Err(APOERR_ALREADY_UNLOCKED.into());
        }
        setup.watcher = None;
        self.handoff.clear();
        let mut rt = self.rt();
        log(&format!("stream ended: {}", rt.stats.report()));
        rt.stats = Stats::default();
        rt.active = None;
        rt.channels = 0;
        rt.scratch = Vec::new();
        self.channels.store(0, Ordering::Relaxed);
        self.out_channels.store(0, Ordering::Relaxed);
        Ok(())
    }
}

impl IAudioProcessingObjectRT_Impl for Apo_Impl {
    fn APOProcess(
        &self,
        u32numinputconnections: u32,
        ppinputconnections: *const *const APO_CONNECTION_PROPERTY,
        u32numoutputconnections: u32,
        ppoutputconnections: *mut *mut APO_CONNECTION_PROPERTY,
    ) {
        if u32numinputconnections != 1
            || u32numoutputconnections != 1
            || ppinputconnections.is_null()
            || ppoutputconnections.is_null()
        {
            return;
        }
        let (input, output) = unsafe { (*ppinputconnections, *ppoutputconnections) };
        if input.is_null() || output.is_null() {
            return;
        }
        let (input, output) = unsafe { (&*input, &mut *output) };
        let frames = input.u32ValidFrameCount;
        output.u32ValidFrameCount = frames;
        output.u32BufferFlags = input.u32BufferFlags;

        // Never wait on the audio thread: if setup holds the state, the
        // block passes through unchanged.
        let (in_ch, out_ch) = (
            self.channels.load(Ordering::Relaxed),
            self.out_channels.load(Ordering::Relaxed),
        );
        let n = frames as usize;
        let samples = n * in_ch;
        let Ok(mut guard) = self.rt.try_lock() else {
            pass(input, output, n, in_ch, out_ch);
            return;
        };
        let rt = &mut *guard;
        self.handoff.take(&mut rt.active);
        rt.stats.blocks += 1;
        if !self.reported.swap(true, Ordering::Relaxed) {
            // Once per stream: the one message (and allocation) the audio
            // thread makes, to show the filter is in the path.
            log(&format!(
                "first block: {frames} frames, {}, {}",
                if input.u32BufferFlags == BUFFER_SILENT {
                    "silent"
                } else {
                    "sound"
                },
                if rt.active.is_some() {
                    "effects running"
                } else {
                    "passing through"
                }
            ));
        }
        let Rt {
            active,
            scratch,
            stats,
            ..
        } = rt;
        let (Some(chain), true) = (
            active.as_mut(),
            samples > 0 && input.pBuffer != 0 && output.pBuffer != 0,
        ) else {
            pass(input, output, n, in_ch, out_ch);
            return;
        };
        // The effects run at the input's channels: in the output buffer, or
        // in `scratch` before the remix to the output's.
        let buffer: &mut [f32] = if in_ch == out_ch {
            copy(input, output, samples);
            unsafe { std::slice::from_raw_parts_mut(output.pBuffer as *mut f32, samples) }
        } else if let Some(work) = scratch.get_mut(..samples) {
            work.copy_from_slice(unsafe {
                std::slice::from_raw_parts(input.pBuffer as *const f32, samples)
            });
            work
        } else {
            // More frames than the engine promised: no room to run effects.
            pass(input, output, n, in_ch, out_ch);
            return;
        };
        if input.u32BufferFlags == BUFFER_SILENT {
            // Silence still runs through, so gates and envelopes follow it.
            buffer.fill(0.0);
            output.u32BufferFlags = BUFFER_VALID;
        }
        let sound = input.u32BufferFlags != BUFFER_SILENT;
        let energy = |b: &[f32]| b.iter().map(|&s| f64::from(s) * f64::from(s)).sum::<f64>();
        let before = if sound { energy(buffer) } else { 0.0 };
        if catch_unwind(AssertUnwindSafe(|| chain.process(buffer))).is_err() {
            // A bug in an effect must not take down Windows audio: stop
            // running effects on this stream. (The block may be part-done.)
            *active = None;
            log("an effect failed; effects are off for this stream");
        }
        if in_ch != out_ch {
            let out =
                unsafe { std::slice::from_raw_parts_mut(output.pBuffer as *mut f32, n * out_ch) };
            remix(buffer, in_ch, out, out_ch);
        }
        if sound {
            let after = energy(buffer);

            stats.sound += 1;
            stats.samples += samples as u64;
            stats.before += before;
            stats.after += after;
        }
    }

    fn CalcInputFrames(&self, u32outputframecount: u32) -> u32 {
        u32outputframecount
    }

    fn CalcOutputFrames(&self, u32inputframecount: u32) -> u32 {
        u32inputframecount
    }
}

/// Copies the input samples to the output, unless they share a buffer.
fn copy(input: &APO_CONNECTION_PROPERTY, output: &APO_CONNECTION_PROPERTY, samples: usize) {
    if input.pBuffer != output.pBuffer && input.pBuffer != 0 && output.pBuffer != 0 {
        unsafe {
            std::ptr::copy(
                input.pBuffer as *const f32,
                output.pBuffer as *mut f32,
                samples,
            )
        };
    }
}

impl IAudioSystemEffects_Impl for Apo_Impl {}

impl IAudioSystemEffects2_Impl for Apo_Impl {
    fn GetEffectsList(
        &self,
        ppeffectsids: *mut *mut GUID,
        pceffects: *mut u32,
        _event: HANDLE,
    ) -> Result<()> {
        if ppeffectsids.is_null() || pceffects.is_null() {
            return Err(E_POINTER.into());
        }
        // No Windows-defined effects (echo cancellation, noise suppression...)
        // to report: the filter's effects are its own.
        unsafe {
            *ppeffectsids = std::ptr::null_mut();
            *pceffects = 0;
        }
        Ok(())
    }
}

/// How the filter describes itself to the audio engine; the installer writes
/// the same values to the registry.
pub fn registration() -> APO_REG_PROPERTIES {
    let mut name = [0u16; 256];
    let mut copyright = [0u16; 256];
    for (dst, src) in name.iter_mut().zip(crate::NAME.encode_utf16()) {
        *dst = src;
    }
    for (dst, src) in copyright.iter_mut().zip(crate::COPYRIGHT.encode_utf16()) {
        *dst = src;
    }
    APO_REG_PROPERTIES {
        clsid: CLSID,
        Flags: APO_FLAG(crate::FLAGS as i32),
        szFriendlyName: name,
        szCopyrightInfo: copyright,
        u32MajorVersion: crate::VERSION.0,
        u32MinorVersion: crate::VERSION.1,
        u32MinInputConnections: 1,
        u32MaxInputConnections: 1,
        u32MinOutputConnections: 1,
        u32MaxOutputConnections: 1,
        u32MaxInstances: u32::MAX,
        u32NumAPOInterfaces: 1,
        iidAPOInterfaceList: [<IAudioProcessingObject as windows::core::Interface>::IID],
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::core::Interface;

    #[test]
    fn remix_spreads_mono_and_averages_to_mono() {
        let mut stereo = [9.0; 4];
        remix(&[0.5, -0.25], 1, &mut stereo, 2);
        assert_eq!(stereo, [0.5, 0.5, -0.25, -0.25]);
        let mut mono = [9.0; 2];
        remix(&[0.5, 0.25, -1.0, 0.0], 2, &mut mono, 1);
        assert_eq!(mono, [0.375, -0.5]);
        let mut three = [9.0; 3];
        remix(&[0.1, 0.2], 2, &mut three, 3);
        assert_eq!(three, [0.1, 0.2, 0.0]);
    }

    #[test]
    fn registry_text_matches_the_com_values() {
        assert_eq!(crate::CLSID_TEXT, format!("{{{:?}}}", CLSID));
        assert_eq!(
            crate::INTERFACE_TEXT,
            format!("{{{:?}}}", IAudioProcessingObject::IID)
        );
        assert_eq!(
            crate::FLAGS as i32,
            APO_FLAG_FRAMESPERSECOND_MUST_MATCH.0 | APO_FLAG_BITSPERSAMPLE_MUST_MATCH.0
        );
    }
}
