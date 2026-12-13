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
  `IAudioSystemEffects3`. On `LockForProcess` it reads its microphone's chain
  and builds a `Chain` for the negotiated format (usually 48 kHz float);
  `APOProcess` runs it on each block. A config change is picked up by building
  a new chain off the audio thread and swapping it in.
- **install**: registers the APO's COM class and adds it to the microphone's
  effect properties (`FxProperties` under the endpoint's registry key), saving
  the original values so removing it restores them exactly. Needs admin, so it
  runs as a small elevated helper.
- **vst3-host**: loads VST3 plugins.

## Live changes

The APO runs as `LOCAL SERVICE` inside `audiodg.exe`. It reads the config file
when the stream starts and listens on a named pipe (with an ACL that lets the
user's session write to it) for parameter changes, applied between blocks
through a lock-free queue.

## VST3 plugins

- Only VST3 (MIT-licensed SDK since VST 3.8), through the MIT-licensed `vst3`
  Rust bindings; not `vst3-sys` (GPL-3). VST2 is not supported: its SDK is no
  longer licensed to new hosts.
- Only 64-bit plugins.
- The plugin runs headless in the APO from saved state. Its editor opens in an
  app, which loads the same plugin, shows the editor and saves the state.
- Plugins that need a network licence check, iLok or the user's profile may not
  load under `LOCAL SERVICE`.
- A crashing plugin takes down `audiodg.exe` and with it all Windows audio
  until it restarts. The APO should load plugins only from a list the user
  approved, and disable a plugin that crashed on the previous run.

## To check before building the APO

- How Windows 11 24H2 treats APOs added to an endpoint's `FxProperties`
  outside a driver package (driver updates can reset them, and the "Audio
  enhancements" switch turns them off).
- Whether apps opening the microphone in exclusive or raw mode bypass the APO
  (they do for raw mode; communications apps usually use the default mode).
