//! Effects for fun rather than clean sound.

use std::f32::consts::TAU;

use crate::Effect;

/// Robot voice: multiplies the signal by a sine at `frequency` (ring
/// modulation), blended with the dry signal by `mix` (0 dry .. 1 wet).
pub struct RingMod {
    frequency: f32,
    mix: f32,
    channels: usize,
    phase: f32,
    step: f32,
}

impl RingMod {
    pub fn new(frequency: f32, mix: f32) -> Self {
        RingMod {
            frequency,
            mix,
            channels: 1,
            phase: 0.0,
            step: 0.0,
        }
    }
}

impl Effect for RingMod {
    fn prepare(&mut self, sample_rate: f32, channels: usize) {
        self.channels = channels.max(1);
        self.phase = 0.0;
        self.step = TAU * self.frequency / sample_rate;
    }

    fn process(&mut self, frames: &mut [f32]) {
        let dry = 1.0 - self.mix;
        for frame in frames.chunks_exact_mut(self.channels) {
            let g = dry + self.mix * self.phase.sin();
            for s in frame {
                *s *= g;
            }
            self.phase += self.step;
            if self.phase >= TAU {
                self.phase -= TAU;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_signal::*;

    #[test]
    fn ring_mod_shifts_energy_and_mix_zero_is_dry() {
        let mut dry = RingMod::new(50.0, 0.0);
        dry.prepare(RATE, 1);
        let mut x = sine(440.0, 0.5, 0.1);
        let orig = x.clone();
        dry.process(&mut x);
        assert_eq!(x, orig);

        let mut wet = RingMod::new(50.0, 1.0);
        wet.prepare(RATE, 1);
        let mut y = vec![0.5; 4800];
        wet.process(&mut y);
        // A constant becomes a 50 Hz sine: it crosses zero.
        assert!(y.iter().any(|s| *s < -0.4) && y.iter().any(|s| *s > 0.4));
    }
}
