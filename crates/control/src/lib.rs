//! What apps (a tray, a settings window, `fxtool`) use to drive openwave-fx:
//! list the microphones Windows knows, and read or change the effect chain
//! configured for each.

pub mod config;
pub mod mics;

pub use config::{Choice, Config, Entry, MicConfig, MicEffect};
pub use mics::{Mic, MicState, list_mics};
pub use openwave_fx_dsp::{EffectConfig, Preset, Vst3Config, preset, presets};
