# openwave-fx

Voice effects for any Windows microphone, applied inside Windows' own audio
path: apps keep using the microphone they already know and hear it processed,
with no virtual device and no added delay beyond what an effect itself needs.
Written in Rust: a library for apps that offer voice effects, and a command
line, `fxtool`.

## Status

| Part | State |
|------|-------|
| Built-in effects (`crates/dsp`) | Done: high-pass, low-pass, peak, low/high shelf, noise gate, compressor, limiter, de-esser, gain, ring modulator (robot) |
| Presets | Done: `clean`, `broadcast`, `quiet-room`, `robot` |
| Config and microphone list (`crates/control`) | Done |
| `fxtool` command line | Done: list mics and presets, set a mic's preset, render a WAV file through a preset |
| Audio filter that Windows runs on the mic (`crates/apo`) | Done: runs each mic's effects from the config and follows changes to it; tested by loading the DLL the way Windows does, not yet on a real mic |
| Installer for the filter (`crates/install`) | Done: adds the filter to a mic and takes it off again, putting back the mic's own settings; dry runs on a real PC, not yet run for real |
| VST3 hosting (`crates/vst3-host`) | Not written yet |

Nothing has run inside Windows' audio service yet: the first real
`fxtool install` is the test. See [docs/design.md](docs/design.md) for how it
fits together.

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

## Command line

```powershell
fxtool mics                                   # microphones, their ids and effects
fxtool presets                                # built-in presets
fxtool use 1 broadcast                        # use a preset on mic 1 (or an id, or part of its name)
fxtool clear 1                                # remove mic 1's effects
fxtool render in.wav out.wav --preset robot   # hear what a preset does
```

Adding the filter to a microphone needs an administrator terminal:

```powershell
fxtool status                                 # which mics have the filter
fxtool install 1 --dry-run                    # show every change, make none
fxtool install 1 --restart-audio              # add it; restarting Windows Audio applies it now
fxtool uninstall 1 --restart-audio            # take it off, putting back the mic's own settings
fxtool uninstall --all                        # every mic, and remove the filter from Windows
```

`install` copies the DLL to `%ProgramFiles%\openwave-fx`, registers it, and
makes it the microphone's stream effect. It saves the microphone's previous
settings in `%ProgramData%\openwave-fx\backup` first. A microphone whose
driver has its own effects is left alone unless you pass `--replace`. The
"Audio enhancements" switch in Sound settings must be on for the mic.

## Config file

`%ProgramData%\openwave-fx\config.toml` (machine-wide: the filter runs in
Windows' audio service, which can't read your user folders;
`OPENWAVE_FX_CONFIG` points elsewhere):

```toml
[[mic]]
id = "{0.0.1.00000000}.{9fe3d5ee-c1ec-4058-a34c-fa51f3f42f9b}"   # from `fxtool mics`
name = "Microphone (Elgato Wave:1)"
preset = "broadcast"

[[mic.effect]]          # extra effects after the preset
type = "gain"
gain = 2
```

`enabled = false` keeps a microphone's settings but runs nothing. Changes apply to a
running stream within a quarter of a second.

## Build

```powershell
cargo build --release
cargo test
```

Rust stable (edition 2024); `mise.toml` pins the toolchain for
[mise](https://mise.jdx.dev).

## Layout

```
crates/dsp        effects, chains, presets (no I/O)
crates/control    config file and microphone list; what apps use to drive it
crates/fxtool     command line
crates/apo        the audio filter Windows runs on a mic (a COM DLL)
crates/install    adds the filter to a mic and removes it
crates/vst3-host  VST3 plugins (to do)
docs/design.md    how it fits together
```

## License

MIT, see [LICENSE](LICENSE).
