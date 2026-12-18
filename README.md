# openwave-fx

Voice effects for any Windows microphone, applied inside Windows' own audio
path: apps keep using the microphone they already know and hear it processed,
with no virtual device and no added delay beyond what an effect itself needs.
Written in Rust: a library for apps that offer voice effects, and a command
line, `owfx`.

## Features

- Built-in effects: EQ filters, noise gate, compressor, limiter, de-esser, gain
  and a robot voice, with no added delay.
- Presets, built in or your own, and switching single effects off.
- 64-bit VST3 plugins, with their own editors and live preview, from the system
  folder or folders of yours.
- A plugin that crashes is skipped and restarted, where Windows allows it.
- Changes reach a running microphone within a quarter of a second, without
  restarting apps.
- Installs on the microphones you choose, and uninstalls to their own settings.
- A command line, `owfx`, and Rust libraries for apps that offer the effects.

## How it works

Windows' audio service (`audiodg.exe`) passes every microphone through a chain
of audio filters (APOs) before apps see it. openwave-fx adds one of its own to
the microphones you choose. The filter reads a config file and runs each
microphone's effects from it; `owfx` and other apps only edit that file.

## Effects

| Effect | `type` | Settings (defaults) | Delay |
|--------|--------|---------------------|-------|
| High-pass | `high-pass` | `frequency` 80 Hz, `q` 0.707 | 0 |
| Low-pass | `low-pass` | `frequency` 16000 Hz, `q` 0.707 | 0 |
| Peak EQ | `peak` | `frequency`, `gain` dB (both required), `q` 1 | 0 |
| Low shelf | `low-shelf` | `frequency` 150 Hz, `gain` dB (required), `q` 0.707 | 0 |
| High shelf | `high-shelf` | `frequency` 8000 Hz, `gain` dB (required), `q` 0.707 | 0 |
| Noise gate | `gate` | `threshold` -50 dB, `attack` 1 ms, `hold` 100 ms, `release` 150 ms, `range` 40 dB | 0 |
| Compressor | `compressor` | `threshold` -20 dB, `ratio` 3, `attack` 5 ms, `release` 120 ms, `knee` 6 dB, `makeup` 0 dB | 0 |
| Limiter | `limiter` | `ceiling` -1 dB, `release` 50 ms | 0 |
| De-esser | `de-esser` | `frequency` 6000 Hz, `threshold` -30 dB, `reduction` 6 dB | 0 |
| Gain | `gain` | `gain` 0 dB | 0 |
| Robot (ring modulator) | `ring-mod` | `frequency` 50 Hz, `mix` 1 | 0 |

Values outside an effect's range, unknown effects and misspelled settings are
rejected when a preset or the config file is read.

## VST3 plugins

A microphone's chain can include 64-bit VST3 plugins:

```powershell
owfx plugin list                              # installed plugins, and which are approved
owfx plugin allow rnnoise                     # let the filter load it (administrator, once)
owfx plugin add 1 rnnoise                     # after mic 1's other effects
owfx plugin edit 1 rnnoise                    # its own window; changes are heard as you make them
owfx plugin remove 1 rnnoise
owfx render in.wav out.wav --plugin rnnoise   # hear it, without the filter
```

A plugin is named by part of its file or effect name, or by its file's path.

The filter runs inside Windows' audio service, so it loads a plugin only if:

- it is installed in `%CommonProgramFiles%\VST3`, or in a folder of your own
  that only administrators can change (below);
- an administrator approved it with `owfx plugin allow`;
- it has not been switched off for crashing (`allow` it again to retry).

A plugin it leaves out is named in `owfx log`; the other effects still run.

Plugins kept elsewhere need their folder added, from an administrator terminal:

```powershell
owfx plugin folder add "D:\VSTPlugins"         # look for plugins there too
owfx plugin folder list                        # and `remove` to stop
```

The filter loads from it only what administrators alone can change, since
anything another account could swap would run inside Windows' audio service.
Folders made outside `Program Files` usually let any signed-in user change
them; `folder add` says so and prints the `icacls` commands that lock one
down. `owfx plugin list` names each plugin the filter would refuse, and why.

A plugin starts with its default settings, which for some does nothing (a
compressor or denoiser at zero): set it up with `owfx plugin edit`. While the
editor is open, each change is saved and reaches the running plugin within half
a second; there is no cancel. Plugins that need a licence check online or files
in your user folder may not work in the service.

If a plugin crashes while processing, your voice carries on without it and it
is started again; a second crash within ten minutes switches it off. Some
crashes can't be caught that way and still stop Windows audio until the service
restarts: the plugin is then switched off. A plugin that hangs is not handled.

## Command line

```powershell
owfx mics                                     # microphones, their ids and effects
owfx presets                                  # presets, built in and yours
owfx use 1 broadcast                          # use a preset on mic 1 (or an id, or part of its name)
owfx clear 1                                  # remove mic 1's effects
owfx effect list 1                            # mic 1's effects, numbered
owfx effect off 1 gate                        # switch one off (by name or number), and `on` again
owfx preset save 1 gaming                     # save what mic 1 runs now as a preset
owfx use 1 gaming                             # use it
owfx preset delete gaming
owfx render in.wav out.wav --preset robot     # hear what a preset does
owfx log                                       # the filter's log, followed as it grows
```

Adding the filter to a microphone needs an administrator terminal:

```powershell
owfx status                                   # which mics have the filter
owfx install 1 --dry-run                      # show every change, make none
owfx install 1 --restart-audio                # add it; restarting Windows Audio applies it now
owfx uninstall 1 --restart-audio              # take it off, putting back the mic's own settings
owfx uninstall --all                          # every mic, and remove the filter from Windows
```

`install` copies the DLL to `%ProgramFiles%\openwave-fx`, registers it, and
makes it the microphone's stream effect. It saves the microphone's previous
settings in `%ProgramData%\openwave-fx\backup` first. A microphone whose
driver has its own effects is left alone unless you pass `--replace`. The
"Audio enhancements" switch in Sound settings must be on for the mic.

## Config file

`%ProgramData%\openwave-fx\config.toml` (machine-wide: the filter runs in
Windows' audio service, which can't read your user folders;
`OPENWAVE_FX_CONFIG` points elsewhere). Any user can edit it once the filter is
installed:

```toml
[[mic]]
id = "{0.0.1.00000000}.{9fe3d5ee-c1ec-4058-a34c-fa51f3f42f9b}"   # from `owfx mics`
name = "Microphone (USB Audio Device)"
preset = "broadcast"

[[mic.effect]]          # extra effects after the preset
type = "gain"
gain = 2
enabled = false         # switched off: kept, not run

[[preset]]              # one of your own; `preset = "gaming"` selects it
name = "gaming"

[[preset.effect]]
type = "high-pass"
```

A built-in preset goes before the microphone's own effects. One of yours is a
whole chain: `owfx use` puts it in place of them. Switching off an effect
that is part of a preset first copies the preset's effects to the microphone,
which then no longer follows the preset.

A plugin is an effect too; `owfx plugin add` and `edit` write it:

```toml
[[mic.effect]]
type = "vst3"
path = 'C:\Program Files\Common Files\VST3\RNNoise\rnnoise.vst3'
# class = "..."            which effect, in a file that has several
# state = "..."            the plugin's saved settings (base64)
# controller-state = "..." its editor's
```

`enabled = false` keeps a microphone's settings but runs nothing. Changes apply to a
running stream within a quarter of a second.

## Known limits

- Apps that open the microphone in raw mode (asking Windows for unprocessed
  sound) or in exclusive mode get it without the effects.
- A driver update can take the filter off a microphone; `owfx install` puts
  it back.
- Plugins run inside Windows' audio service. One that hangs, or corrupts
  memory, can stop all Windows audio.
- Changing a plugin in its editor can leave a rare short gap in the sound.

## macOS and Linux

The effects, presets, config file and the offline commands (`render`,
`presets`, `use`, `effect`) work here too, and `owfx mics` lists real
devices: macOS device UIDs through CoreAudio, Linux source names through
`pactl`. The config file lives at `~/.config/openwave-fx/config.toml`
(`$XDG_CONFIG_HOME` respected, `OPENWAVE_FX_CONFIG` overrides).

Live effects run through `owfx serve`, a foreground process: it captures a
microphone, runs the same chain from the same config (changes still apply
within a quarter of a second), and plays the result to an output device:

```sh
owfx serve                                   # default mic -> BlackHole-like output
owfx serve --mic "MacBook Pro" --output BlackHole
```

On macOS, install a virtual audio device such as
[BlackHole](https://github.com/ExistentialAudio/BlackHole) and select it as
the microphone in your apps while `serve` runs. On Linux, capture rides the
ALSA/PipeWire stack (building there needs the ALSA headers, e.g.
`libasound2-dev`); exposing the processed stream as a selectable PipeWire
source is the next step.

Limits today: built-in effects only (VST3 hosting is Windows-only for now),
and no resampling — the output device must accept the microphone's sample
rate.

## Build

```powershell
cargo build --release
cargo test
```

This puts `owfx.exe` and the filter's DLL in `target\release`. There is no
packaged release yet.

Rust stable (edition 2024); `mise.toml` pins the toolchain for
[mise](https://mise.jdx.dev).

## Layout

```
crates/dsp          effects, chains, presets (no I/O)
crates/control      config file and microphone list; what apps use to drive it
crates/cli          command line
crates/apo          the audio filter Windows runs on a mic (a COM DLL)
crates/install      adds the filter to a mic and removes it
crates/vst3-host    runs VST3 plugins and shows their editors
crates/test-plugin  a tiny plugin the tests load
```

## License

MIT, see [LICENSE](LICENSE).
