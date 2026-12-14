//! Effect settings as written in presets and the config file.
//!
//! ```toml
//! [[effect]]
//! type = "high-pass"
//! frequency = 80        # Hz
//!
//! [[effect]]
//! type = "compressor"
//! threshold = -20       # dB
//! ratio = 3
//! ```
//!
//! Levels and gains are in dB, frequencies in Hz, times in milliseconds.
//! Every field but `type` has a default. Unknown fields are rejected.

use std::fmt;

use serde::{Deserialize, Serialize};

use crate::{Biquad, Compressor, DeEsser, Effect, FilterKind, Gain, Gate, Limiter, RingMod};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "kebab-case", deny_unknown_fields)]
pub enum EffectConfig {
    Gain {
        #[serde(default)]
        gain: f32,
    },
    HighPass {
        #[serde(default = "d::high_pass")]
        frequency: f32,
        #[serde(default = "d::q")]
        q: f32,
    },
    LowPass {
        #[serde(default = "d::low_pass")]
        frequency: f32,
        #[serde(default = "d::q")]
        q: f32,
    },
    Peak {
        frequency: f32,
        gain: f32,
        #[serde(default = "d::peak_q")]
        q: f32,
    },
    LowShelf {
        #[serde(default = "d::low_shelf")]
        frequency: f32,
        gain: f32,
        #[serde(default = "d::q")]
        q: f32,
    },
    HighShelf {
        #[serde(default = "d::high_shelf")]
        frequency: f32,
        gain: f32,
        #[serde(default = "d::q")]
        q: f32,
    },
    Gate {
        #[serde(default = "d::gate_threshold")]
        threshold: f32,
        #[serde(default = "d::gate_attack")]
        attack: f32,
        #[serde(default = "d::gate_hold")]
        hold: f32,
        #[serde(default = "d::gate_release")]
        release: f32,
        #[serde(default = "d::gate_range")]
        range: f32,
    },
    Compressor {
        #[serde(default = "d::comp_threshold")]
        threshold: f32,
        #[serde(default = "d::comp_ratio")]
        ratio: f32,
        #[serde(default = "d::comp_attack")]
        attack: f32,
        #[serde(default = "d::comp_release")]
        release: f32,
        #[serde(default = "d::comp_knee")]
        knee: f32,
        #[serde(default)]
        makeup: f32,
    },
    Limiter {
        #[serde(default = "d::ceiling")]
        ceiling: f32,
        #[serde(default = "d::limiter_release")]
        release: f32,
    },
    DeEsser {
        #[serde(default = "d::de_ess_frequency")]
        frequency: f32,
        #[serde(default = "d::de_ess_threshold")]
        threshold: f32,
        #[serde(default = "d::de_ess_reduction")]
        reduction: f32,
    },
    RingMod {
        #[serde(default = "d::ring_frequency")]
        frequency: f32,
        #[serde(default = "d::ring_mix")]
        mix: f32,
    },
    /// A VST3 plugin. This crate only holds its settings; running it takes a
    /// plugin host (see [`crate::Chain::with_plugins`]).
    Vst3(Vst3Config),
}

/// Which plugin to run, and what it saved.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct Vst3Config {
    /// The `.vst3` file or bundle folder.
    pub path: String,
    /// The effect in that file, 32 hex digits; `None`: its first.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub class: Option<String>,
    /// The plugin's own settings, base64, as its editor saved them; `None`:
    /// its defaults.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<String>,
    /// Its editor's settings, base64.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub controller_state: Option<String>,
}

/// Defaults, tuned for speech.
mod d {
    pub fn q() -> f32 {
        0.707
    }
    pub fn peak_q() -> f32 {
        1.0
    }
    pub fn high_pass() -> f32 {
        80.0
    }
    pub fn low_pass() -> f32 {
        16_000.0
    }
    pub fn low_shelf() -> f32 {
        150.0
    }
    pub fn high_shelf() -> f32 {
        8_000.0
    }
    pub fn gate_threshold() -> f32 {
        -50.0
    }
    pub fn gate_attack() -> f32 {
        1.0
    }
    pub fn gate_hold() -> f32 {
        100.0
    }
    pub fn gate_release() -> f32 {
        150.0
    }
    pub fn gate_range() -> f32 {
        40.0
    }
    pub fn comp_threshold() -> f32 {
        -20.0
    }
    pub fn comp_ratio() -> f32 {
        3.0
    }
    pub fn comp_attack() -> f32 {
        5.0
    }
    pub fn comp_release() -> f32 {
        120.0
    }
    pub fn comp_knee() -> f32 {
        6.0
    }
    pub fn ceiling() -> f32 {
        -1.0
    }
    pub fn limiter_release() -> f32 {
        50.0
    }
    pub fn de_ess_frequency() -> f32 {
        6_000.0
    }
    pub fn de_ess_threshold() -> f32 {
        -30.0
    }
    pub fn de_ess_reduction() -> f32 {
        6.0
    }
    pub fn ring_frequency() -> f32 {
        50.0
    }
    pub fn ring_mix() -> f32 {
        1.0
    }
}

/// A setting outside what the effect accepts.
#[derive(Clone, Debug, PartialEq)]
pub struct ConfigError {
    pub effect: &'static str,
    pub field: &'static str,
    pub value: f32,
    pub min: f32,
    pub max: f32,
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} {} = {} is outside {} ..= {}",
            self.effect, self.field, self.value, self.min, self.max
        )
    }
}

impl std::error::Error for ConfigError {}

/// Why a chain could not be built.
#[derive(Clone, Debug, PartialEq)]
pub enum ChainError {
    Setting(ConfigError),
    /// A plugin that did not load, or no plugin host.
    Plugin(String),
}

impl fmt::Display for ChainError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ChainError::Setting(e) => e.fmt(f),
            ChainError::Plugin(e) => f.write_str(e),
        }
    }
}

impl std::error::Error for ChainError {}

impl From<ConfigError> for ChainError {
    fn from(e: ConfigError) -> Self {
        ChainError::Setting(e)
    }
}

/// Accepted range per field kind.
const FREQUENCY: (f32, f32) = (10.0, 20_000.0);
const Q: (f32, f32) = (0.1, 10.0);
const EQ_GAIN: (f32, f32) = (-24.0, 24.0);
const LEVEL: (f32, f32) = (-100.0, 0.0);
const TIME: (f32, f32) = (0.0, 5_000.0);

impl EffectConfig {
    /// The `type` name, as written in TOML.
    pub fn name(&self) -> &'static str {
        match self {
            EffectConfig::Gain { .. } => "gain",
            EffectConfig::HighPass { .. } => "high-pass",
            EffectConfig::LowPass { .. } => "low-pass",
            EffectConfig::Peak { .. } => "peak",
            EffectConfig::LowShelf { .. } => "low-shelf",
            EffectConfig::HighShelf { .. } => "high-shelf",
            EffectConfig::Gate { .. } => "gate",
            EffectConfig::Compressor { .. } => "compressor",
            EffectConfig::Limiter { .. } => "limiter",
            EffectConfig::DeEsser { .. } => "de-esser",
            EffectConfig::RingMod { .. } => "ring-mod",
            EffectConfig::Vst3(_) => "vst3",
        }
    }

    /// Check every field against its range.
    pub fn validate(&self) -> Result<(), ConfigError> {
        let effect = self.name();
        let check = |field: &'static str, value: f32, (min, max): (f32, f32)| {
            if value.is_finite() && (min..=max).contains(&value) {
                Ok(())
            } else {
                Err(ConfigError {
                    effect,
                    field,
                    value,
                    min,
                    max,
                })
            }
        };
        match *self {
            // The plugin says what it accepts.
            EffectConfig::Vst3(_) => Ok(()),
            EffectConfig::Gain { gain } => check("gain", gain, (-60.0, 24.0)),
            EffectConfig::HighPass { frequency, q } | EffectConfig::LowPass { frequency, q } => {
                check("frequency", frequency, FREQUENCY)?;
                check("q", q, Q)
            }
            EffectConfig::Peak { frequency, gain, q }
            | EffectConfig::LowShelf { frequency, gain, q }
            | EffectConfig::HighShelf { frequency, gain, q } => {
                check("frequency", frequency, FREQUENCY)?;
                check("gain", gain, EQ_GAIN)?;
                check("q", q, Q)
            }
            EffectConfig::Gate {
                threshold,
                attack,
                hold,
                release,
                range,
            } => {
                check("threshold", threshold, LEVEL)?;
                check("attack", attack, TIME)?;
                check("hold", hold, TIME)?;
                check("release", release, TIME)?;
                check("range", range, (0.0, 100.0))
            }
            EffectConfig::Compressor {
                threshold,
                ratio,
                attack,
                release,
                knee,
                makeup,
            } => {
                check("threshold", threshold, LEVEL)?;
                check("ratio", ratio, (1.0, 30.0))?;
                check("attack", attack, TIME)?;
                check("release", release, TIME)?;
                check("knee", knee, (0.0, 24.0))?;
                check("makeup", makeup, (0.0, 24.0))
            }
            EffectConfig::Limiter { ceiling, release } => {
                check("ceiling", ceiling, (-30.0, 0.0))?;
                check("release", release, TIME)
            }
            EffectConfig::DeEsser {
                frequency,
                threshold,
                reduction,
            } => {
                check("frequency", frequency, (2_000.0, 16_000.0))?;
                check("threshold", threshold, LEVEL)?;
                check("reduction", reduction, (0.0, 24.0))
            }
            EffectConfig::RingMod { frequency, mix } => {
                check("frequency", frequency, (1.0, 2_000.0))?;
                check("mix", mix, (0.0, 1.0))
            }
        }
    }

    /// The effect, after checking its settings. Plugins need a host:
    /// [`crate::Chain::with_plugins`].
    pub fn build(&self) -> Result<Box<dyn Effect>, ChainError> {
        self.validate()?;
        Ok(match *self {
            EffectConfig::Vst3(ref p) => {
                return Err(ChainError::Plugin(format!(
                    "{}: VST3 plugins don't run here",
                    p.path
                )));
            }
            EffectConfig::Gain { gain } => Box::new(Gain::new(gain)),
            EffectConfig::HighPass { frequency, q } => {
                Box::new(Biquad::new(FilterKind::HighPass, frequency, q))
            }
            EffectConfig::LowPass { frequency, q } => {
                Box::new(Biquad::new(FilterKind::LowPass, frequency, q))
            }
            EffectConfig::Peak { frequency, gain, q } => Box::new(Biquad::new(
                FilterKind::Peak { gain_db: gain },
                frequency,
                q,
            )),
            EffectConfig::LowShelf { frequency, gain, q } => Box::new(Biquad::new(
                FilterKind::LowShelf { gain_db: gain },
                frequency,
                q,
            )),
            EffectConfig::HighShelf { frequency, gain, q } => Box::new(Biquad::new(
                FilterKind::HighShelf { gain_db: gain },
                frequency,
                q,
            )),
            EffectConfig::Gate {
                threshold,
                attack,
                hold,
                release,
                range,
            } => Box::new(Gate::new(threshold, attack, hold, release, range)),
            EffectConfig::Compressor {
                threshold,
                ratio,
                attack,
                release,
                knee,
                makeup,
            } => Box::new(Compressor::new(
                threshold, ratio, attack, release, knee, makeup,
            )),
            EffectConfig::Limiter { ceiling, release } => Box::new(Limiter::new(ceiling, release)),
            EffectConfig::DeEsser {
                frequency,
                threshold,
                reduction,
            } => Box::new(DeEsser::new(frequency, threshold, reduction)),
            EffectConfig::RingMod { frequency, mix } => Box::new(RingMod::new(frequency, mix)),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Deserialize)]
    struct Effects {
        effect: Vec<EffectConfig>,
    }

    fn parse(text: &str) -> Result<Vec<EffectConfig>, toml::de::Error> {
        toml::from_str::<Effects>(text).map(|e| e.effect)
    }

    #[test]
    fn reads_effects_with_defaults() {
        let e = parse(
            "[[effect]]\ntype = \"high-pass\"\n\n[[effect]]\ntype = \"compressor\"\nratio = 4\n",
        )
        .unwrap();
        assert_eq!(
            e[0],
            EffectConfig::HighPass {
                frequency: 80.0,
                q: 0.707
            }
        );
        let EffectConfig::Compressor {
            ratio, threshold, ..
        } = e[1]
        else {
            panic!("{:?}", e[1]);
        };
        assert_eq!((ratio, threshold), (4.0, -20.0));
    }

    #[test]
    fn rejects_unknown_types_and_missing_required_fields() {
        assert!(parse("[[effect]]\ntype = \"chorus\"\n").is_err());
        assert!(parse("[[effect]]\ntype = \"peak\"\nfrequency = 3000\n").is_err());
        // A typo in a field name.
        assert!(parse("[[effect]]\ntype = \"gate\"\nthreshhold = -40\n").is_err());
    }

    #[test]
    fn rejects_out_of_range_values() {
        let e = parse("[[effect]]\ntype = \"high-pass\"\nfrequency = 5\n").unwrap();
        let err = e[0].build().err().unwrap();
        let ChainError::Setting(err) = err else {
            panic!("{err}");
        };
        assert_eq!((err.effect, err.field), ("high-pass", "frequency"));
        let nan = EffectConfig::Gain { gain: f32::NAN };
        assert!(nan.validate().is_err());
    }

    #[test]
    fn reads_plugins() {
        let text =
            "[[effect]]\ntype = \"vst3\"\npath = 'C:\\x.vst3'\ncontroller-state = \"AAA=\"\n";
        let e = parse(text).unwrap();
        assert_eq!(
            e[0],
            EffectConfig::Vst3(Vst3Config {
                path: r"C:\x.vst3".into(),
                controller_state: Some("AAA=".into()),
                ..Default::default()
            })
        );
        assert_eq!(e[0].name(), "vst3");
        assert!(matches!(e[0].build(), Err(ChainError::Plugin(_))));
        assert!(parse("[[effect]]\ntype = \"vst3\"\n").is_err(), "no path");
        assert!(parse(&format!("{text}stat = \"x\"\n")).is_err(), "a typo");
    }

    #[test]
    fn writes_back_the_same() {
        let e = vec![
            EffectConfig::Gate {
                threshold: -45.0,
                attack: 1.0,
                hold: 100.0,
                release: 150.0,
                range: 40.0,
            },
            EffectConfig::RingMod {
                frequency: 40.0,
                mix: 0.8,
            },
        ];
        #[derive(Serialize)]
        struct Out<'a> {
            effect: &'a [EffectConfig],
        }
        let text = toml::to_string(&Out { effect: &e }).unwrap();
        assert_eq!(parse(&text).unwrap(), e);
        assert!(text.contains("type = \"ring-mod\""), "{text}");
    }
}
