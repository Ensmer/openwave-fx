//! VST3 plugin hosting. Not written yet; see docs/design.md.
//!
//! Plan: load 64-bit VST3 plugins with the MIT-licensed `vst3` bindings (not
//! the GPL `vst3-sys`). In the audio filter a plugin runs headless from saved
//! state; in an app the same plugin opens its editor and saves its state.
