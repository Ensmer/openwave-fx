//! `owfx serve`: the stage-2 live path for macOS and Linux.
//!
//! Windows needs none of this (the APO does it inside the audio engine), so
//! there is no `serve` there. Off Windows there is no per-microphone FX
//! insertion point, so instead this captures a real microphone, runs the
//! exact same chain the APO would (config file, hot reload, lock-free
//! handoff: see `openwave_fx_apo::engine`) and plays the result to an output
//! device the user selects as their microphone in other apps — a virtual
//! device such as BlackHole on macOS, or a null/PipeWire sink on Linux.
//!
//! This is deliberately a plain, understandable loop rather than a
//! real-time-optimised one: block-rate allocation and a mutex-protected
//! queue (about a second of audio, oldest dropped first). Latency hardening
//! and a proper virtual-device driver come after the basic shape proves out.

use std::collections::VecDeque;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{FromSample, Sample, SampleFormat, SizedSample, StreamConfig};
use openwave_fx_apo::engine::{Handoff, Log, Stream as EngineStream, Watcher, load_chain};
use openwave_fx_control::Mic;
use openwave_fx_dsp::Chain;

/// Audio queued between the capture and playback callbacks, oldest first.
struct Queue {
    buf: VecDeque<f32>,
    /// At most this many samples (all channels); excess drops the oldest,
    /// bounding latency if playback stalls.
    cap: usize,
}

impl Queue {
    fn new(cap: usize) -> Self {
        Queue {
            buf: VecDeque::with_capacity(cap),
            cap: cap.max(1),
        }
    }

    fn push(&mut self, samples: &[f32]) {
        let drop_oldest = (self.buf.len() + samples.len()).saturating_sub(self.cap);
        self.buf.drain(..drop_oldest.min(self.buf.len()));
        self.buf.extend(samples.iter().take(self.cap));
        while self.buf.len() > self.cap {
            self.buf.pop_front();
        }
    }

    /// Fills `out` from the queue, then with silence.
    fn pop_into(&mut self, out: &mut [f32]) {
        for slot in out.iter_mut() {
            *slot = self.buf.pop_front().unwrap_or(0.0);
        }
    }
}

struct Shared {
    queue: Mutex<Queue>,
    /// The chain on the capture thread; swapped via the engine's handoff
    /// whenever the config file changes.
    active: Mutex<Option<Chain>>,
    handoff: Arc<Handoff>,
    /// Output channels (may differ from capture channels for upmix).
    out_channels: usize,
}

fn input_stream<I>(
    device: &cpal::Device,
    config: &StreamConfig,
    shared: Arc<Shared>,
) -> Result<cpal::Stream>
where
    I: SizedSample + Send + 'static,
    f32: FromSample<I>,
{
    let err = |e: cpal::StreamError| eprintln!("owfx serve: capture error: {e}");
    device
        .build_input_stream(
            config,
            move |data: &[I], _| {
                let mut frames: Vec<f32> = data.iter().map(|s| f32::from_sample(*s)).collect();
                let (Ok(mut active), Ok(mut queue)) = (shared.active.lock(), shared.queue.lock())
                else {
                    return;
                };
                shared.handoff.take(&mut active);
                if let Some(chain) = active.as_mut() {
                    chain.process(&mut frames);
                }
                queue.push(&frames);
            },
            err,
            None,
        )
        .context("opening the microphone stream")
}

fn output_stream<O>(
    device: &cpal::Device,
    config: &StreamConfig,
    shared: Arc<Shared>,
) -> Result<cpal::Stream>
where
    O: SizedSample + FromSample<f32> + Send + 'static,
{
    let err = |e: cpal::StreamError| eprintln!("owfx serve: playback error: {e}");
    let in_ch = 1usize.max(config.channels as usize / shared.out_channels.max(1));
    device
        .build_output_stream(
            config,
            move |data: &mut [O], _| {
                let Ok(mut queue) = shared.queue.lock() else {
                    data.fill(O::from_sample(0.0f32));
                    return;
                };
                // Pull one captured frame at a time and fan it out to as
                // many output channels as needed (mono → stereo upmix etc).
                let out_ch = shared.out_channels;
                let frames_out = data.len() / out_ch.max(1);
                let mut mono = vec![0.0f32; frames_out * in_ch];
                queue.pop_into(&mut mono);
                for (frame_i, out_frame) in data.chunks_mut(out_ch).enumerate() {
                    // Average the captured channels to one value, then
                    // duplicate it across all output channels.
                    let start = frame_i * in_ch;
                    let sum: f32 = mono[start..start + in_ch].iter().sum();
                    let v = sum / in_ch as f32;
                    for slot in out_frame.iter_mut() {
                        *slot = O::from_sample(v);
                    }
                }
            },
            err,
            None,
        )
        .context("opening the playback stream")
}

macro_rules! by_format {
    ($format:expr, $build:ident, $device:expr, $config:expr, $shared:expr) => {
        match $format {
            SampleFormat::F32 => $build::<f32>($device, $config, $shared),
            SampleFormat::F64 => $build::<f64>($device, $config, $shared),
            SampleFormat::I8 => $build::<i8>($device, $config, $shared),
            SampleFormat::I16 => $build::<i16>($device, $config, $shared),
            SampleFormat::I32 => $build::<i32>($device, $config, $shared),
            SampleFormat::I64 => $build::<i64>($device, $config, $shared),
            SampleFormat::U8 => $build::<u8>($device, $config, $shared),
            SampleFormat::U16 => $build::<u16>($device, $config, $shared),
            SampleFormat::U32 => $build::<u32>($device, $config, $shared),
            SampleFormat::U64 => $build::<u64>($device, $config, $shared),
            other => bail!("unsupported sample format {other}"),
        }
    };
}

fn find_output(host: &cpal::Host, wanted: Option<&str>) -> Result<(cpal::Device, String)> {
    let mut all: Vec<(cpal::Device, String)> = Vec::new();
    if let Ok(devices) = host.output_devices() {
        for device in devices {
            if let Ok(name) = device.name() {
                all.push((device, name));
            }
        }
    }
    let names = all
        .iter()
        .map(|(_, n)| n.as_str())
        .collect::<Vec<_>>()
        .join(", ");
    let found = match wanted {
        Some(want) => all
            .into_iter()
            .find(|(_, name)| name.to_lowercase().contains(&want.to_lowercase())),
        // The expected virtual device on macOS; on Linux pick a plausible
        // null/virtual sink if one happens to be using such a name.
        None => all
            .into_iter()
            .find(|(_, name)| name.to_lowercase().contains("blackhole")),
    };
    match found {
        Some(pair) => Ok(pair),
        None => bail!(
            "no suitable output device \
             ({hint}); pass --output NAME. On macOS, install a virtual \
             device such as BlackHole and select it here; other apps \
             then record from it. Available outputs: {names}",
            hint = match wanted {
                Some(w) => format!("matching \"{w}\""),
                None => "no BlackHole-like output".to_string(),
            }
        ),
    }
}

pub fn run(path: &Path, mic: Option<&str>, output: Option<&str>) -> Result<()> {
    let host = cpal::default_host();

    // The microphone: picked like the other commands, else the system
    // default input. The config entry is matched by the picked id.
    let (endpoint, picked_name): (String, Option<String>) = match mic {
        Some(selector) => {
            let m: Mic = crate::pick(selector)?;
            (m.id.clone(), Some(m.name.clone()))
        }
        None => match host.default_input_device() {
            Some(device) => match device.name() {
                Ok(name) => {
                    let id = openwave_fx_control::list_mics()
                        .ok()
                        .and_then(|mics| mics.into_iter().find(|m| m.name == name))
                        .map_or_else(|| name.clone(), |m| m.id);
                    (id, Some(name))
                }
                Err(_) => (String::new(), None),
            },
            None => bail!("no default input device"),
        },
    };

    let input_device = match &picked_name {
        Some(want) => {
            let by_name = host
                .input_devices()
                .ok()
                .and_then(|mut ds| ds.by_ref().find(|d| d.name().is_ok_and(|n| &n == want)));
            match by_name {
                Some(device) => device,
                // Names from the OS listing and from cpal can differ (Linux
                // ALSA vs PipeWire names): fall back to the default input.
                None => {
                    eprintln!(
                        "owfx serve: no capture device named \"{want}\"; using the default input"
                    );
                    host.default_input_device()
                        .context("no default input device")?
                }
            }
        }
        None => host
            .default_input_device()
            .context("no default input device")?,
    };
    let input_name = input_device.name().unwrap_or_default();

    let (output_device, output_name) = find_output(&host, output)?;

    let supported = input_device
        .default_input_config()
        .context("the microphone has no default input format")?;
    let in_config = supported.config();
    let in_format = supported.sample_format();
    let rate = in_config.sample_rate.0;
    let in_channels = in_config.channels as usize;

    // Use the output device's preferred config. The only constraint is that
    // the sample rates must match (no resampling yet); channel counts are
    // handled by upmix/downmix in the output callback.
    let out_supported = output_device
        .default_output_config()
        .context("the output device has no default config")?;
    let out_format = out_supported.sample_format();
    let out_config = {
        let mut c = out_supported.config();
        // Lock to the capture rate; if the output can't do it, say so.
        if c.sample_rate != in_config.sample_rate {
            // Try to find a range that accepts the capture rate.
            let matched = output_device
                .supported_output_configs()
                .context("listing playback formats")?
                .find_map(|range| {
                    (range.channels() == out_supported.channels())
                        .then(|| range.try_with_sample_rate(in_config.sample_rate))
                        .flatten()
                });
            match matched {
                Some(cfg) => c = cfg.config(),
                None => bail!(
                    "\"{output_name}\" cannot play back at {rate} Hz; \
                     resampling is not supported yet"
                ),
            }
        }
        c
    };
    let out_channels = out_config.channels as usize;

    // The chain for this microphone from the config, hot-reloaded by the
    // engine's watcher exactly as for the Windows filter.
    let stream = EngineStream {
        endpoint: endpoint.clone(),
        sample_rate: rate as f32,
        channels: in_channels,
    };
    let log: Log = Box::new(|m| eprintln!("owfx: {m}"));
    let loaded = load_chain(path, &stream, &*log).map_err(|e| anyhow::anyhow!(e))?;
    let handoff = Arc::new(Handoff::default());
    handoff.offer(loaded.chain);
    let _watcher = Watcher::start(
        path.to_path_buf(),
        stream,
        loaded.live,
        handoff.clone(),
        log,
    )
    .context("starting the config watcher")?;

    let shared = Arc::new(Shared {
        queue: Mutex::new(Queue::new((rate as usize * in_channels).max(1))),
        active: Mutex::new(None),
        handoff,
        out_channels,
    });

    let input = by_format!(
        in_format,
        input_stream,
        &input_device,
        &in_config,
        shared.clone()
    )?;
    let output = by_format!(
        out_format,
        output_stream,
        &output_device,
        &out_config,
        shared
    )?;
    input.play().context("starting capture")?;
    output.play().context("starting playback")?;

    println!(
        "owfx serve: \"{input_name}\" ({rate} Hz, {in_channels} ch) -> \
         \"{output_name}\" ({out_channels} ch), \
         config {}; Ctrl-C to stop",
        path.display()
    );
    loop {
        std::thread::park_timeout(Duration::from_secs(3600));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn queue_drops_oldest_and_pads_silence() {
        let mut q = Queue::new(4);
        q.push(&[1.0, 2.0, 3.0]);
        q.push(&[4.0, 5.0, 6.0]);
        let mut out = [0.0f32; 6];
        q.pop_into(&mut out);
        assert_eq!(out, [3.0, 4.0, 5.0, 6.0, 0.0, 0.0]);
    }
}
