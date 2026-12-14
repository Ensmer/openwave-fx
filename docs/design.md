# Design

How openwave-fx puts effects on a microphone, and what is still to be built.

## Where the effects run

Windows' audio engine (`audiodg.exe`) passes every capture stream through a
chain of audio processing objects (APOs) before apps see it. openwave-fx adds
its own APO to a chosen microphone, so:

- apps keep using the microphone they already use, and hear it processed;
- no virtual audio device and no second capture/playback hop are needed, so the
  only delay is what an effect itself needs (0 for all built-in effects so far);
- the effects apply to every app at once.

The alternatives were driving Equalizer APO (a separate install with fewer
built-in effects) and a virtual microphone fed by an app (needs a third-party
virtual cable and adds 10 to 30 ms).

## Parts

```
apps / CLI (fxtool)
   |  control: config file, mic list, live changes
   v
config.toml  ------------------------------->  APO in audiodg.exe
   ^                                          (reads its mic's chain,
   |  install: register / remove the APO       runs dsp::Chain per 10 ms)
   |  on a mic endpoint (admin)                      ^
   |                                                 |  named pipe:
app   ----------------------------------------------+  live parameter changes
```

- **dsp**: the effects. `Effect::process` is real time: no allocation, locks or
  I/O. All memory is set up in `prepare`.
- **control**: the config file and the list of microphones (endpoint IDs from
  Windows' MMDevice API). Apps that offer the effects need only this crate.
- **apo**: a COM DLL implementing `IAudioProcessingObject`,
  `IAudioProcessingObjectRT`, `IAudioProcessingObjectConfiguration` and
  `IAudioSystemEffects2`. `Initialize` gets the microphone's endpoint GUID
  from its property store; `LockForProcess` builds its chain for the
  negotiated format (float only, as the audio engine uses; usually 48 kHz);
  `APOProcess` runs it on each block. The output may have other channels
  than the input: an app recording in stereo from a mono mic makes Windows
  ask the filter for stereo out, and a filter that refuses is left out of
  that app's sound. The effects run at the input's channels, then mono is
  copied to each output channel. A microphone with no entry passes through.
  A panic in an effect stops effects on that stream instead of taking down
  `audiodg.exe`. Messages go to `openwave-fx.log` next to the config
  (`fxtool log`).
- **install**: copies the DLL to `%ProgramFiles%\openwave-fx`, registers its
  COM class and its audio-engine entry
  (`HKLM\SOFTWARE\Classes\AudioEngine\AudioProcessingObjects`), and makes it
  the microphone's stream effect in `FxProperties` under the endpoint's key:
  `PKEY_FX_StreamEffectClsid` and the older `PKEY_FX_PreMixEffectClsid`, with
  the default processing mode. It saves the previous values to
  `%ProgramData%\openwave-fx\backup` first and puts them back on uninstall.
  It creates `%ProgramData%\openwave-fx\config.toml` if missing and lets
  every user read and write that file (not its folder, whose backups an
  administrator's uninstall writes back to the registry), so apps and
  `fxtool use` change effects without elevation; saving rewrites it in place
  when a new file cannot be made next to it.
  It refuses a microphone whose driver has its own stream effect unless told
  to replace it, and one without an `FxProperties` key (administrators may
  set values there but not create keys). Every change is planned first and
  printable as a dry run; the plan logic runs against an in-memory registry
  in tests. Windows picks up the change when the audio service restarts.
- **vst3-host**: loads VST3 plugins, runs them as effects, shows their
  editors, and decides which the filter may load.

## Config and live changes

The APO runs as `LOCAL SERVICE` inside `audiodg.exe`, so the config lives in
`%ProgramData%\openwave-fx\config.toml`, not in the user's profile. A thread
checks the file 4 times a second; on a change it builds the new chain off the
audio thread and offers it. The audio thread only *tries* a lock to swap it
in (it never waits) and leaves the old chain to be freed by that thread. A
broken file keeps the running chain.

A microphone's chain is its preset's effects, then its own, less those with
`enabled = false`; the filter only ever sees that list. Presets of the user's
own are in the same file, so the filter can read them and any user can change
them.

When only plugins' settings changed, the chain is not rebuilt: the thread
gives each running plugin its new state (`setState`, which VST3 lets a host
call while the plugin processes), so there is no gap and nothing is reloaded.
This is how a plugin is heard while its editor is open, which saves the
processor's state at most 5 times a second.

If dragging a knob in an app needs faster updates than that, a named pipe
(with an ACL that lets the user's session write to it) can carry single
parameter changes into the same handoff.

## VST3 plugins

- Only VST3 (MIT-licensed SDK since VST 3.8), through the MIT-licensed `vst3`
  Rust bindings; not `vst3-sys` (GPL-3). VST2 is not supported: its SDK is no
  longer licensed to new hosts. Only 64-bit plugins.
- `dsp` only holds a plugin's settings (path, class, saved state);
  `Chain::with_plugins` takes the loader, so `dsp` stays free of I/O.
- The filter runs a plugin headless from its saved state. Its editor opens in
  `fxtool` (`vst3-host::edit`), which passes what changes on to the plugin's
  processor and saves as it changes; the editor's own state is saved when the
  window closes.
- A mono stream is processed as stereo and averaged back: some plugins accept
  a mono layout and then crash in it.
- The config is any user's to edit and the filter runs as `LOCAL SERVICE`, so
  naming a plugin there is not enough: it must be in
  `%CommonProgramFiles%\VST3` (administrators' to write) or a folder listed
  under `HKLM\SOFTWARE\openwave-fx\Folders`, and approved under
  `HKLM\SOFTWARE\openwave-fx\Plugins`. In an added folder the plugin's file,
  the files beside it and every folder above must also be changeable by
  SYSTEM, Administrators and TrustedInstaller only, on a local drive: owners
  and allowing ACEs are checked at load. A plugin's saved state still comes from
  that file, so approving one trusts its handling of any state.
- A plugin shares `audiodg.exe`, so a crash is contained only as far as that
  allows. Calls into it (loading, processing, state, closing) run under
  structured exception handling (`microseh`): after a fault the plugin is never
  called or destroyed again (its objects are leaked), audio passes it dry, and
  the watcher builds a new chain, which starts a fresh instance. A second fault
  within ten minutes, or one while loading, switches it off with a `.crashed`
  marker in `%ProgramData%\openwave-fx\plugins`, until approved again.
- A fault nothing catches (on a thread of the plugin's own) still ends
  `audiodg.exe` and with it all Windows audio until it restarts. An unhandled
  exception filter writes the marker first if the fault is in the plugin's
  DLL, so it does not load again. A `.loading` marker, written before a plugin
  loads and removed once it has processed 2 s or closed, covers a new plugin
  whatever kills the process.
- Not covered: a plugin that hangs; one that corrupts memory and leaves the
  engine to fail somewhere else; a process ended outright (`abort`, fail-fast)
  after those 2 s. Only hosting plugins in a process of their own would cover
  these.
- Plugins stay loaded once loaded; a config change makes new instances.
- A plugin that needs a network licence check, iLok or the user's profile may
  not load under `LOCAL SERVICE`.

## Known limits

- Apps that open the microphone in raw mode (asking Windows for unprocessed
  sound) or in exclusive mode get it without the effects: Windows runs no
  stream effects there.
- A driver update can reset the microphone's `FxProperties`, taking the
  filter off; `fxtool install` puts it back. The "Audio enhancements" switch
  in Sound settings turns it off.
