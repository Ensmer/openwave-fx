//! Second-order (biquad) filters, using the coefficient formulas from Robert
//! Bristow-Johnson's "Audio EQ Cookbook". Minimum phase: no added delay.

use std::f32::consts::TAU;

use crate::{Effect, db_to_linear};

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum FilterKind {
    HighPass,
    LowPass,
    /// Boost or cut around the frequency.
    Peak {
        gain_db: f32,
    },
    LowShelf {
        gain_db: f32,
    },
    HighShelf {
        gain_db: f32,
    },
}

#[derive(Clone, Copy, Default)]
struct Coefs {
    b0: f32,
    b1: f32,
    b2: f32,
    a1: f32,
    a2: f32,
}

impl Coefs {
    fn new(kind: FilterKind, frequency: f32, q: f32, sample_rate: f32) -> Self {
        // Keep the frequency below Nyquist so the formulas stay stable.
        let f = frequency.clamp(1.0, sample_rate * 0.49);
        let w0 = TAU * f / sample_rate;
        let (sin, cos) = w0.sin_cos();
        let alpha = sin / (2.0 * q);
        let (b0, b1, b2, a0, a1, a2) = match kind {
            FilterKind::HighPass => (
                (1.0 + cos) / 2.0,
                -(1.0 + cos),
                (1.0 + cos) / 2.0,
                1.0 + alpha,
                -2.0 * cos,
                1.0 - alpha,
            ),
            FilterKind::LowPass => (
                (1.0 - cos) / 2.0,
                1.0 - cos,
                (1.0 - cos) / 2.0,
                1.0 + alpha,
                -2.0 * cos,
                1.0 - alpha,
            ),
            FilterKind::Peak { gain_db } => {
                let a = db_to_linear(gain_db / 2.0);
                (
                    1.0 + alpha * a,
                    -2.0 * cos,
                    1.0 - alpha * a,
                    1.0 + alpha / a,
                    -2.0 * cos,
                    1.0 - alpha / a,
                )
            }
            FilterKind::LowShelf { gain_db } => {
                let a = db_to_linear(gain_db / 2.0);
                let k = 2.0 * a.sqrt() * alpha;
                (
                    a * ((a + 1.0) - (a - 1.0) * cos + k),
                    2.0 * a * ((a - 1.0) - (a + 1.0) * cos),
                    a * ((a + 1.0) - (a - 1.0) * cos - k),
                    (a + 1.0) + (a - 1.0) * cos + k,
                    -2.0 * ((a - 1.0) + (a + 1.0) * cos),
                    (a + 1.0) + (a - 1.0) * cos - k,
                )
            }
            FilterKind::HighShelf { gain_db } => {
                let a = db_to_linear(gain_db / 2.0);
                let k = 2.0 * a.sqrt() * alpha;
                (
                    a * ((a + 1.0) + (a - 1.0) * cos + k),
                    -2.0 * a * ((a - 1.0) + (a + 1.0) * cos),
                    a * ((a + 1.0) + (a - 1.0) * cos - k),
                    (a + 1.0) - (a - 1.0) * cos + k,
                    2.0 * ((a - 1.0) - (a + 1.0) * cos),
                    (a + 1.0) - (a - 1.0) * cos - k,
                )
            }
        };
        Coefs {
            b0: b0 / a0,
            b1: b1 / a0,
            b2: b2 / a0,
            a1: a1 / a0,
            a2: a2 / a0,
        }
    }
}

/// Filter state for one channel (transposed direct form II).
#[derive(Clone, Copy, Default)]
pub(crate) struct State {
    z1: f32,
    z2: f32,
}

impl State {
    #[inline]
    fn run(&mut self, c: &Coefs, x: f32) -> f32 {
        let y = c.b0 * x + self.z1;
        self.z1 = c.b1 * x - c.a1 * y + self.z2;
        self.z2 = c.b2 * x - c.a2 * y;
        y
    }
}

/// One biquad filter, applied to every channel.
pub struct Biquad {
    kind: FilterKind,
    frequency: f32,
    q: f32,
    coefs: Coefs,
    channels: Vec<State>,
}

impl Biquad {
    pub fn new(kind: FilterKind, frequency: f32, q: f32) -> Self {
        Biquad {
            kind,
            frequency,
            q,
            coefs: Coefs::default(),
            channels: Vec::new(),
        }
    }
}

impl Effect for Biquad {
    fn prepare(&mut self, sample_rate: f32, channels: usize) {
        self.coefs = Coefs::new(self.kind, self.frequency, self.q, sample_rate);
        self.channels = vec![State::default(); channels.max(1)];
    }

    fn process(&mut self, frames: &mut [f32]) {
        let n = self.channels.len();
        for frame in frames.chunks_exact_mut(n) {
            for (s, st) in frame.iter_mut().zip(&mut self.channels) {
                *s = st.run(&self.coefs, *s);
            }
        }
    }
}

/// A high-pass filter for a detector path (one channel, no `Effect` wrapper).
pub(crate) struct Detector {
    coefs: Coefs,
    state: State,
}

impl Detector {
    pub(crate) fn high_pass(frequency: f32, sample_rate: f32) -> Self {
        Detector {
            coefs: Coefs::new(FilterKind::HighPass, frequency, 0.707, sample_rate),
            state: State::default(),
        }
    }

    #[inline]
    pub(crate) fn run(&mut self, x: f32) -> f32 {
        self.state.run(&self.coefs, x)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::linear_to_db;
    use crate::test_signal::*;

    fn response_db(kind: FilterKind, frequency: f32, test_freq: f32) -> f32 {
        let mut f = Biquad::new(kind, frequency, 0.707);
        f.prepare(RATE, 1);
        let mut x = sine(test_freq, 0.5, 0.5);
        f.process(&mut x);
        // RMS of a sine of amplitude 0.5 is 0.5 / sqrt(2).
        linear_to_db(tail_rms(&x, 0.2) / (0.5 / 2f32.sqrt()))
    }

    #[test]
    fn high_pass_cuts_lows_and_keeps_highs() {
        assert!(response_db(FilterKind::HighPass, 100.0, 20.0) < -20.0);
        assert!(response_db(FilterKind::HighPass, 100.0, 1000.0).abs() < 0.2);
    }

    #[test]
    fn low_pass_cuts_highs_and_keeps_lows() {
        assert!(response_db(FilterKind::LowPass, 1000.0, 8000.0) < -30.0);
        assert!(response_db(FilterKind::LowPass, 1000.0, 100.0).abs() < 0.2);
    }

    #[test]
    fn peak_and_shelves_reach_their_gain() {
        let peak = response_db(FilterKind::Peak { gain_db: 6.0 }, 1000.0, 1000.0);
        assert!((peak - 6.0).abs() < 0.3, "{peak}");
        let low = response_db(FilterKind::LowShelf { gain_db: -6.0 }, 200.0, 30.0);
        assert!((low + 6.0).abs() < 0.5, "{low}");
        let high = response_db(FilterKind::HighShelf { gain_db: 4.0 }, 4000.0, 16000.0);
        assert!((high - 4.0).abs() < 0.5, "{high}");
        // Far from the shelf: unchanged.
        let flat = response_db(FilterKind::HighShelf { gain_db: 4.0 }, 4000.0, 100.0);
        assert!(flat.abs() < 0.2, "{flat}");
    }

    #[test]
    fn channels_are_filtered_independently() {
        let mut f = Biquad::new(FilterKind::HighPass, 100.0, 0.707);
        f.prepare(RATE, 2);
        // Left: low hum, right: speech-band tone.
        let lo = sine(20.0, 0.5, 0.5);
        let hi = sine(1000.0, 0.5, 0.5);
        let mut x: Vec<f32> = lo.iter().zip(&hi).flat_map(|(a, b)| [*a, *b]).collect();
        f.process(&mut x);
        let left: Vec<f32> = x.iter().step_by(2).copied().collect();
        let right: Vec<f32> = x.iter().skip(1).step_by(2).copied().collect();
        assert!(tail_peak(&left, 0.2) < 0.05);
        assert!(tail_peak(&right, 0.2) > 0.48);
    }
}
