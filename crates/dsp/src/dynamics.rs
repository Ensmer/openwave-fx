//! Level-dependent effects: noise gate, compressor, limiter and de-esser.
//! All are linked across channels (one gain for the whole frame) and have no
//! look-ahead, so they add no delay.

use crate::filters::Detector;
use crate::{Effect, db_to_linear, frame_peak, linear_to_db, time_coef};

/// Peak envelope follower with separate attack and release.
#[derive(Default)]
struct Envelope {
    attack: f32,
    release: f32,
    value: f32,
}

impl Envelope {
    fn set(&mut self, attack_ms: f32, release_ms: f32, sample_rate: f32) {
        self.attack = time_coef(attack_ms, sample_rate);
        self.release = time_coef(release_ms, sample_rate);
        self.value = 0.0;
    }

    #[inline]
    fn run(&mut self, x: f32) -> f32 {
        let c = if x > self.value {
            self.attack
        } else {
            self.release
        };
        self.value = c * self.value + (1.0 - c) * x;
        self.value
    }
}

/// Silences the signal (down by `range_db`) while it stays below the threshold,
/// e.g. keyboard and room noise between words.
pub struct Gate {
    threshold_db: f32,
    attack_ms: f32,
    hold_ms: f32,
    release_ms: f32,
    range_db: f32,
    channels: usize,
    detector: Envelope,
    open_coef: f32,
    close_coef: f32,
    hold_frames: u32,
    held: u32,
    floor: f32,
    gain: f32,
}

/// The gate closes this far below its opening threshold, so it does not chatter.
const GATE_HYSTERESIS_DB: f32 = 3.0;

impl Gate {
    pub fn new(
        threshold_db: f32,
        attack_ms: f32,
        hold_ms: f32,
        release_ms: f32,
        range_db: f32,
    ) -> Self {
        Gate {
            threshold_db,
            attack_ms,
            hold_ms,
            release_ms,
            range_db,
            channels: 1,
            detector: Envelope::default(),
            open_coef: 0.0,
            close_coef: 0.0,
            hold_frames: 0,
            held: 0,
            floor: 0.0,
            gain: 0.0,
        }
    }
}

impl Effect for Gate {
    fn prepare(&mut self, sample_rate: f32, channels: usize) {
        self.channels = channels.max(1);
        self.detector.set(0.1, 20.0, sample_rate);
        self.open_coef = time_coef(self.attack_ms, sample_rate);
        self.close_coef = time_coef(self.release_ms, sample_rate);
        self.hold_frames = (self.hold_ms * 0.001 * sample_rate) as u32;
        self.held = 0;
        self.floor = db_to_linear(-self.range_db.abs());
        self.gain = self.floor;
    }

    fn process(&mut self, frames: &mut [f32]) {
        let open_at = db_to_linear(self.threshold_db);
        let close_at = db_to_linear(self.threshold_db - GATE_HYSTERESIS_DB);
        for frame in frames.chunks_exact_mut(self.channels) {
            let level = self.detector.run(frame_peak(frame));
            let open = if level >= open_at {
                self.held = self.hold_frames;
                true
            } else if level >= close_at || self.held > 0 {
                self.held = self.held.saturating_sub(1);
                // Between the thresholds, or holding: stay as it was.
                self.gain > self.floor
            } else {
                false
            };
            let (target, c) = if open {
                (1.0, self.open_coef)
            } else {
                (self.floor, self.close_coef)
            };
            self.gain = c * self.gain + (1.0 - c) * target;
            for s in frame {
                *s *= self.gain;
            }
        }
    }
}

/// Evens out loud and quiet speech: above the threshold, the level rises only
/// 1/ratio as fast. Soft knee of `knee_db`, then `makeup_db` of gain.
pub struct Compressor {
    threshold_db: f32,
    ratio: f32,
    attack_ms: f32,
    release_ms: f32,
    knee_db: f32,
    makeup_db: f32,
    channels: usize,
    attack: f32,
    release: f32,
    /// Current gain reduction in dB (0 or negative).
    reduction_db: f32,
}

impl Compressor {
    pub fn new(
        threshold_db: f32,
        ratio: f32,
        attack_ms: f32,
        release_ms: f32,
        knee_db: f32,
        makeup_db: f32,
    ) -> Self {
        Compressor {
            threshold_db,
            ratio,
            attack_ms,
            release_ms,
            knee_db,
            makeup_db,
            channels: 1,
            attack: 0.0,
            release: 0.0,
            reduction_db: 0.0,
        }
    }

    /// Static gain reduction in dB for an input level in dB.
    fn curve(&self, level_db: f32) -> f32 {
        let over = level_db - self.threshold_db;
        let slope = 1.0 / self.ratio - 1.0;
        let knee = self.knee_db;
        if 2.0 * over <= -knee {
            0.0
        } else if knee > 0.0 && 2.0 * over.abs() <= knee {
            slope * (over + knee / 2.0).powi(2) / (2.0 * knee)
        } else {
            slope * over
        }
    }
}

impl Effect for Compressor {
    fn prepare(&mut self, sample_rate: f32, channels: usize) {
        self.channels = channels.max(1);
        self.attack = time_coef(self.attack_ms, sample_rate);
        self.release = time_coef(self.release_ms, sample_rate);
        self.reduction_db = 0.0;
    }

    fn process(&mut self, frames: &mut [f32]) {
        let makeup = self.makeup_db;
        for frame in frames.chunks_exact_mut(self.channels) {
            let want = self.curve(linear_to_db(frame_peak(frame)));
            // More reduction: attack. Less: release.
            let c = if want < self.reduction_db {
                self.attack
            } else {
                self.release
            };
            self.reduction_db = c * self.reduction_db + (1.0 - c) * want;
            let g = db_to_linear(self.reduction_db + makeup);
            for s in frame {
                *s *= g;
            }
        }
    }
}

/// Keeps peaks under the ceiling. Without look-ahead it reacts within the
/// sample, then recovers over `release_ms`; a final clamp catches the rest.
pub struct Limiter {
    ceiling_db: f32,
    release_ms: f32,
    channels: usize,
    ceiling: f32,
    release: f32,
    gain: f32,
}

impl Limiter {
    pub fn new(ceiling_db: f32, release_ms: f32) -> Self {
        Limiter {
            ceiling_db,
            release_ms,
            channels: 1,
            ceiling: 1.0,
            release: 0.0,
            gain: 1.0,
        }
    }
}

impl Effect for Limiter {
    fn prepare(&mut self, sample_rate: f32, channels: usize) {
        self.channels = channels.max(1);
        self.ceiling = db_to_linear(self.ceiling_db);
        self.release = time_coef(self.release_ms, sample_rate);
        self.gain = 1.0;
    }

    fn process(&mut self, frames: &mut [f32]) {
        let ceiling = self.ceiling;
        for frame in frames.chunks_exact_mut(self.channels) {
            let peak = frame_peak(frame);
            let needed = if peak > ceiling { ceiling / peak } else { 1.0 };
            let recovered = self.release * self.gain + (1.0 - self.release);
            self.gain = needed.min(recovered);
            for s in frame {
                *s = (*s * self.gain).clamp(-ceiling, ceiling);
            }
        }
    }
}

/// Turns the voice down while sibilance ("s", "sh") is loud: a high-passed
/// copy of the signal drives the gain reduction, up to `max_reduction_db`.
pub struct DeEsser {
    frequency: f32,
    threshold_db: f32,
    max_reduction_db: f32,
    channels: usize,
    detector: Option<Detector>,
    envelope: Envelope,
    smooth: f32,
    reduction_db: f32,
}

/// How strongly sibilance above the threshold is pushed back (4:1).
const DE_ESS_RATIO: f32 = 4.0;

impl DeEsser {
    pub fn new(frequency: f32, threshold_db: f32, max_reduction_db: f32) -> Self {
        DeEsser {
            frequency,
            threshold_db,
            max_reduction_db,
            channels: 1,
            detector: None,
            envelope: Envelope::default(),
            smooth: 0.0,
            reduction_db: 0.0,
        }
    }
}

impl Effect for DeEsser {
    fn prepare(&mut self, sample_rate: f32, channels: usize) {
        self.channels = channels.max(1);
        self.detector = Some(Detector::high_pass(self.frequency, sample_rate));
        self.envelope.set(1.0, 60.0, sample_rate);
        self.smooth = time_coef(2.0, sample_rate);
        self.reduction_db = 0.0;
    }

    fn process(&mut self, frames: &mut [f32]) {
        let Some(detector) = self.detector.as_mut() else {
            return;
        };
        let n = self.channels as f32;
        for frame in frames.chunks_exact_mut(self.channels) {
            let mono = frame.iter().sum::<f32>() / n;
            let level = linear_to_db(self.envelope.run(detector.run(mono).abs()));
            let over = (level - self.threshold_db).max(0.0);
            let want = (over * (1.0 - 1.0 / DE_ESS_RATIO)).min(self.max_reduction_db);
            self.reduction_db = self.smooth * self.reduction_db + (1.0 - self.smooth) * want;
            let g = db_to_linear(-self.reduction_db);
            for s in frame {
                *s *= g;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_signal::*;

    fn run(e: &mut dyn Effect, mut x: Vec<f32>) -> Vec<f32> {
        e.prepare(RATE, 1);
        e.process(&mut x);
        x
    }

    #[test]
    fn gate_mutes_quiet_and_passes_loud() {
        let quiet = run(
            &mut Gate::new(-40.0, 1.0, 50.0, 50.0, 60.0),
            sine(300.0, 0.003, 0.5),
        );
        assert!(tail_peak(&quiet, 0.2) < 0.003 * 0.01);
        let loud = run(
            &mut Gate::new(-40.0, 1.0, 50.0, 50.0, 60.0),
            sine(300.0, 0.3, 0.5),
        );
        assert!(tail_peak(&loud, 0.2) > 0.29);
    }

    #[test]
    fn gate_range_limits_the_cut() {
        let x = run(
            &mut Gate::new(-20.0, 1.0, 0.0, 10.0, 12.0),
            sine(300.0, 0.01, 0.5),
        );
        let db = linear_to_db(tail_peak(&x, 0.2) / 0.01);
        assert!((db + 12.0).abs() < 0.5, "{db}");
    }

    #[test]
    fn compressor_follows_its_curve() {
        // 0 dBFS peak, threshold -20, 4:1, hard knee: 20 dB over -> 15 dB less.
        let x = run(
            &mut Compressor::new(-20.0, 4.0, 1.0, 50.0, 0.0, 0.0),
            sine(1000.0, 1.0, 0.5),
        );
        let db = linear_to_db(tail_peak(&x, 0.1));
        assert!((db + 15.0).abs() < 1.0, "{db}");
        // Below the threshold: untouched, makeup applied.
        let y = run(
            &mut Compressor::new(-20.0, 4.0, 1.0, 50.0, 6.0, 3.0),
            sine(1000.0, 0.01, 0.5),
        );
        let db = linear_to_db(tail_peak(&y, 0.1) / 0.01);
        assert!((db - 3.0).abs() < 0.3, "{db}");
    }

    #[test]
    fn compressor_knee_is_continuous() {
        let c = Compressor::new(-20.0, 4.0, 1.0, 50.0, 6.0, 0.0);
        for (a, b) in [(-23.001, -22.999), (-17.001, -16.999)] {
            assert!((c.curve(a) - c.curve(b)).abs() < 0.01);
        }
        assert_eq!(c.curve(-40.0), 0.0);
        assert!((c.curve(0.0) + 15.0).abs() < 1e-4);
    }

    #[test]
    fn limiter_never_exceeds_the_ceiling() {
        let ceiling = db_to_linear(-3.0);
        let x = run(&mut Limiter::new(-3.0, 50.0), sine(200.0, 2.0, 0.3));
        assert!(frame_peak(&x) <= ceiling + 1e-6);
        let quiet = run(&mut Limiter::new(-3.0, 50.0), sine(200.0, 0.1, 0.3));
        assert!((tail_peak(&quiet, 0.1) - 0.1).abs() < 1e-3);
    }

    #[test]
    fn de_esser_cuts_sibilance_not_voice() {
        let voice = run(&mut DeEsser::new(6000.0, -30.0, 8.0), sine(200.0, 0.5, 0.5));
        assert!(tail_peak(&voice, 0.2) > 0.49);
        let ess = run(
            &mut DeEsser::new(6000.0, -30.0, 8.0),
            sine(8000.0, 0.5, 0.5),
        );
        let db = linear_to_db(tail_rms(&ess, 0.2) / (0.5 / 2f32.sqrt()));
        assert!((db + 8.0).abs() < 0.5, "{db}");
    }
}
