//! VST3 plugin hosting (64-bit Windows plugins), through the MIT-licensed
//! `vst3` bindings.
//!
//! - [`Plugin`] runs one plugin headless, from its saved state, as an
//!   [`openwave_fx_dsp::Effect`].
//! - [`Policy`] is what the audio filter loads through: only approved plugins
//!   from the system VST3 folder, and not one that keeps crashing.
//! - [`edit`] opens a plugin's own editor window and returns the state to
//!   save.

#![cfg(windows)]

mod com;
mod crash;
mod editor;
mod module;
mod plugin;
mod policy;

pub use editor::{edit, edit_live};
pub use module::{PluginClass, classes, installed, plugin_folder, resolve};
pub use plugin::{Plugin, Remote, State, take_errors};
pub use policy::{APPROVED_KEY, Policy, approval_name, is_approved};

#[cfg(test)]
mod tests;
