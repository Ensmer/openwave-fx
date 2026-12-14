//! Real-time voice effects. Everything here runs inside Windows' audio engine
//! (through the openwave-fx audio filter), so [`Effect::process`] must not
//! allocate, lock or block: all memory is set up in [`Effect::prepare`].
//!
//! Audio is interleaved `f32` frames, nominally -1.0 ..= 1.0.

mod config;
mod dynamics;
mod filters;
mod fun;
mod preset;

pub use config::{ChainError, ConfigError, EffectConfig, Vst3Config};
pub use dynamics::{Compressor, DeEsser, Gate, Limiter};
pub use filters::{Biquad, FilterKind};
pub use fun::RingMod;
pub use preset::{Preset, preset, presets};

/// One effect in a chain.
pub trait Effect: Send {
    /// Set up for this format. Called before the first [`Effect::process`] and
    /// whenever the format changes; may allocate. Clears the effect's state.
    fn prepare(&mut self, sample_rate: f32, channels: usize);

    /// Process interleaved frames in place. Real-time: no allocation, no locks.
    fn process(&mut self, frames: &mut [f32]);

    /// Delay the effect adds, in frames.
    fn latency(&self) -> usize {
        0
    }
}

/// Effects run one after another.
pub struct Chain {
    effects: Vec<Box<dyn Effect>>,
}

impl Chain {
    /// Build a chain, checking every effect's settings first. For a chain
    /// with plugins, see [`Chain::with_plugins`].
    pub fn new(configs: &[EffectConfig]) -> Result<Self, ChainError> {
        let effects = configs
            .iter()
            .map(EffectConfig::build)
            .collect::<Result<_, _>>()?;
        Ok(Chain { effects })
    }

    /// Build a chain, loading its plugins with `load`. `Ok(None)` from it
    /// leaves that plugin out.
    pub fn with_plugins(
        configs: &[EffectConfig],
        mut load: impl FnMut(&Vst3Config) -> Result<Option<Box<dyn Effect>>, String>,
    ) -> Result<Self, ChainError> {
        let mut effects = Vec::with_capacity(configs.len());
        for config in configs {
            match config {
                EffectConfig::Vst3(plugin) => {
                    effects.extend(load(plugin).map_err(ChainError::Plugin)?)
                }
                other => effects.push(other.build()?),
            }
        }
        Ok(Chain { effects })
    }

    pub fn prepare(&mut self, sample_rate: f32, channels: usize) {
        for e in &mut self.effects {
            e.prepare(sample_rate, channels);
        }
    }

    pub fn process(&mut self, frames: &mut [f32]) {
        for e in &mut self.effects {
            e.process(frames);
        }
    }

    /// Total delay of the chain, in frames.
    pub fn latency(&self) -> usize {
        self.effects.iter().map(|e| e.latency()).sum()
    }

    pub fn len(&self) -> usize {
        self.effects.len()
    }

    pub fn is_empty(&self) -> bool {
        self.effects.is_empty()
    }
}

/// A fixed gain.
pub struct Gain {
    linear: f32,
}

impl Gain {
    pub fn new(db: f32) -> Self {
        Gain {
            linear: db_to_linear(db),
        }
    }
}

impl Effect for Gain {
    fn prepare(&mut self, _sample_rate: f32, _channels: usize) {}

    fn process(&mut self, frames: &mut [f32]) {
        for s in frames {
            *s *= self.linear;
        }
    }
}

pub fn db_to_linear(db: f32) -> f32 {
    10f32.powf(db / 20.0)
}

pub fn linear_to_db(x: f32) -> f32 {
    20.0 * x.max(1e-9).log10()
}

/// One-pole smoothing coefficient for a time constant in milliseconds.
pub(crate) fn time_coef(ms: f32, sample_rate: f32) -> f32 {
    if ms <= 0.0 {
        0.0
    } else {
        (-1.0 / (ms * 0.001 * sample_rate)).exp()
    }
}

/// The loudest sample of one interleaved frame.
#[inline]
pub(crate) fn frame_peak(frame: &[f32]) -> f32 {
    frame.iter().fold(0.0f32, |m, s| m.max(s.abs()))
}

#[cfg(test)]
pub(crate) mod test_signal {
    use std::f32::consts::TAU;

    pub const RATE: f32 = 48_000.0;

    /// `seconds` of a sine at `freq` Hz and `amplitude`, mono.
    pub fn sine(freq: f32, amplitude: f32, seconds: f32) -> Vec<f32> {
        let n = (RATE * seconds) as usize;
        (0..n)
            .map(|i| amplitude * (TAU * freq * i as f32 / RATE).sin())
            .collect()
    }

    /// RMS of the last `seconds` of `x`. Unlike the peak sample, accurate for
    /// tones with few samples per cycle.
    pub fn tail_rms(x: &[f32], seconds: f32) -> f32 {
        let n = ((RATE * seconds) as usize).min(x.len()).max(1);
        let tail = &x[x.len() - n..];
        (tail.iter().map(|s| s * s).sum::<f32>() / n as f32).sqrt()
    }

    /// Peak of the last `seconds` of `x` (after the effect has settled).
    pub fn tail_peak(x: &[f32], seconds: f32) -> f32 {
        let n = ((RATE * seconds) as usize).min(x.len());
        super::frame_peak(&x[x.len() - n..])
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use test_signal::*;

    #[test]
    fn gain_scales() {
        let mut g = Gain::new(-6.0206);
        g.prepare(RATE, 1);
        let mut x = vec![1.0, -0.5];
        g.process(&mut x);
        assert!((x[0] - 0.5).abs() < 1e-4 && (x[1] + 0.25).abs() < 1e-4);
    }

    #[test]
    fn chain_runs_effects_in_order() {
        let mut c = Chain::new(&[
            EffectConfig::Gain { gain: 6.0206 },
            EffectConfig::Limiter {
                ceiling: -6.0206,
                release: 50.0,
            },
        ])
        .unwrap();
        c.prepare(RATE, 1);
        let mut x = sine(440.0, 0.5, 0.2);
        c.process(&mut x);
        // 0.5 doubled to 1.0, then limited to 0.5.
        assert!(tail_peak(&x, 0.1) <= 0.5 + 1e-4);
        assert_eq!(c.latency(), 0);
    }
}
