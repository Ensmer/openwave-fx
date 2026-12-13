//! The audio filter (an APO, "audio processing object") that Windows' audio
//! engine runs on a microphone's capture stream. Not written yet; see
//! docs/design.md.
//!
//! Plan: a COM DLL implementing `IAudioProcessingObject`,
//! `IAudioProcessingObjectRT`, `IAudioProcessingObjectConfiguration` and
//! `IAudioSystemEffects3`. On `LockForProcess` it reads the microphone's chain
//! from the config and builds an `openwave_fx_dsp::Chain`; `APOProcess` runs it
//! on each 10 ms block. Live changes arrive over a named pipe from an app.
