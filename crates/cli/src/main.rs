//! `owfx`: try openwave-fx from the command line.

mod effects;
#[cfg(windows)]
mod install;
#[cfg(windows)]
mod log;
#[cfg(windows)]
mod plugin;
#[cfg(any(target_os = "macos", target_os = "linux"))]
mod serve;
mod wav;

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand};
#[cfg(windows)]
use openwave_fx_control::EffectConfig;
use openwave_fx_control::config::default_path;
use openwave_fx_control::{Config, Mic, list_mics, presets};
use openwave_fx_dsp::Chain;

#[derive(Parser)]
#[command(
    name = "owfx",
    version,
    about = "Voice effects for Windows microphones"
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
    /// Config file to use instead of the default location
    #[arg(long, global = true, value_name = "PATH")]
    config: Option<PathBuf>,
}

#[derive(Subcommand)]
enum Command {
    /// List the microphones Windows knows, with their ids and presets
    Mics,
    /// List the presets, built in and your own, and their effects
    Presets,
    /// Presets of your own: save what a microphone runs, or delete one
    #[command(subcommand)]
    Preset(PresetCommand),
    /// A microphone's effects: list them, or switch one on or off
    #[command(subcommand)]
    Effect(EffectCommand),
    /// Use a preset on a microphone (saved in the config file)
    Use {
        /// A number from `owfx mics`, an id, or part of the name
        mic: String,
        preset: String,
    },
    /// Remove a microphone's effects from the config file
    Clear {
        /// A number from `owfx mics`, an id, or part of the name
        mic: String,
    },
    /// Run a WAV file through a preset or plugins, to hear what they do
    Render {
        input: PathBuf,
        output: PathBuf,
        #[arg(long, required_unless_present = "plugin")]
        preset: Option<String>,
        /// A VST3 plugin, after the preset: its file, or part of its name
        /// (may be given more than once)
        #[arg(long)]
        plugin: Vec<String>,
    },
    /// VST3 plugins: list, approve, put on a microphone, open their editors
    #[command(subcommand)]
    Plugin(PluginCommand),
    /// Add the audio filter to a microphone, so Windows runs its effects
    /// (needs an administrator)
    Install {
        /// A number from `owfx mics`, an id, or part of the name
        mic: String,
        /// Swap the microphone driver's own effects for openwave-fx
        /// (uninstalling puts them back)
        #[arg(long)]
        replace: bool,
        /// The filter DLL to install (default: next to owfx.exe)
        #[arg(long, value_name = "PATH")]
        dll: Option<PathBuf>,
        #[command(flatten)]
        run: RunArgs,
    },
    /// Take the audio filter off a microphone, putting back its own settings
    /// (needs an administrator)
    Uninstall {
        /// A number from `owfx mics`, an id, or part of the name
        #[arg(required_unless_present = "all")]
        mic: Option<String>,
        /// Every microphone, and remove the filter from Windows
        #[arg(long, conflicts_with = "mic")]
        all: bool,
        #[command(flatten)]
        run: RunArgs,
    },
    /// Show which microphones have the audio filter
    Status,
    /// Show the audio filter's log and follow it
    Log,
    /// Run effects live (macOS/Linux): capture a microphone and play it,
    /// processed, to a virtual output device other apps can record from
    Serve {
        /// A microphone: a number from `owfx mics`, an id, or part of its
        /// name (default: the system default input)
        #[arg(long)]
        mic: Option<String>,
        /// The output device to play to, by part of its name (default: a
        /// BlackHole-like virtual device)
        #[arg(long)]
        output: Option<String>,
    },
}

#[derive(Subcommand)]
enum PresetCommand {
    /// Save the effects a microphone runs now as a preset
    Save {
        /// A number from `owfx mics`, an id, or part of the name
        mic: String,
        /// What to call it
        name: String,
    },
    /// Delete a preset of your own
    Delete { name: String },
}

#[derive(Subcommand)]
enum EffectCommand {
    /// The microphone's effects, numbered
    List {
        /// A number from `owfx mics`, an id, or part of the name
        mic: String,
    },
    /// Switch an effect off, keeping its settings
    Off {
        /// A number from `owfx mics`, an id, or part of the name
        mic: String,
        /// Its number from `owfx effect list`, or its name
        effect: String,
    },
    /// Switch an effect back on
    On {
        /// A number from `owfx mics`, an id, or part of the name
        mic: String,
        /// Its number from `owfx effect list`, or its name
        effect: String,
    },
}

#[derive(Subcommand)]
enum PluginCommand {
    /// The installed plugins, and which the audio filter may load
    List,
    /// Folders of plugins beside the system VST3 one
    #[command(subcommand)]
    Folder(FolderCommand),
    /// Let the audio filter load a plugin (needs an administrator)
    Allow {
        /// A `.vst3` file, or part of its name
        plugin: String,
    },
    /// Stop the audio filter loading a plugin (needs an administrator)
    Deny {
        /// A `.vst3` file, or part of its name
        plugin: String,
    },
    /// Put a plugin on a microphone, after its other effects
    Add {
        /// A number from `owfx mics`, an id, or part of the name
        mic: String,
        /// A `.vst3` file, or part of its name
        plugin: String,
    },
    /// Take a plugin off a microphone
    Remove {
        /// A number from `owfx mics`, an id, or part of the name
        mic: String,
        /// A `.vst3` file, or part of its name
        plugin: String,
    },
    /// Open the editor of a microphone's plugin; changes are heard as you make them
    Edit {
        /// A number from `owfx mics`, an id, or part of the name
        mic: String,
        /// A `.vst3` file, or part of its name
        plugin: String,
    },
}

#[derive(Subcommand)]
enum FolderCommand {
    /// The folders plugins are looked for in
    List,
    /// Look for plugins in a folder too (needs an administrator)
    Add { folder: PathBuf },
    /// Stop looking in a folder (needs an administrator)
    Remove { folder: PathBuf },
}

#[derive(clap::Args)]
struct RunArgs {
    /// Show what would change, and change nothing
    #[arg(long)]
    dry_run: bool,
    /// Restart Windows Audio afterwards, so the change applies now (every
    /// app's sound stops for a moment)
    #[arg(long)]
    restart_audio: bool,
}

#[cfg(windows)]
impl RunArgs {
    fn run(&self) -> install::Run {
        install::Run {
            dry_run: self.dry_run,
            restart_audio: self.restart_audio,
        }
    }
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    let path = match cli.config {
        Some(p) => p,
        None => default_path()?,
    };
    match cli.command {
        Command::Mics => {
            let config = Config::load(&path)?;
            let mics = list_mics()?;
            if mics.is_empty() {
                println!("No microphones found.");
            }
            for (i, m) in mics.iter().enumerate() {
                let fx = match config.mic(&m.id) {
                    Some(c) if !c.enabled => "effects off".to_string(),
                    Some(c) => {
                        let off = c.effects.iter().filter(|e| !e.enabled).count();
                        let off = match off {
                            0 => String::new(),
                            n => format!(" ({n} off)"),
                        };
                        match (&c.preset, c.effects.len()) {
                            (Some(p), 0) => format!("preset {p}"),
                            (Some(p), n) => format!("preset {p} + {n} effects{off}"),
                            (None, n) => format!("{n} effects{off}"),
                        }
                    }
                    None => "no effects".to_string(),
                };
                let name = if m.name == m.id {
                    "(no name)"
                } else {
                    m.name.as_str()
                };
                println!("{}  {name}  [{}]  {fx}", i + 1, m.state);
                println!("   {}", m.id);
            }
            Ok(())
        }
        Command::Presets => {
            for (key, p) in presets() {
                println!("{key}  {}: {}", p.name, p.description);
                println!("   {}", effects::summary(&p.effects));
            }
            for p in Config::load(&path)?.presets {
                println!("{}  (yours)", p.name);
                println!("   {}", effects::summary(&p.effects));
            }
            Ok(())
        }
        Command::Preset(command) => match command {
            PresetCommand::Save { mic, name } => effects::save_preset(&pick(&mic)?, &name, &path),
            PresetCommand::Delete { name } => effects::delete_preset(&name, &path),
        },
        Command::Effect(command) => match command {
            EffectCommand::List { mic } => effects::list(&pick(&mic)?, &path),
            EffectCommand::Off { mic, effect } => {
                effects::switch(&pick(&mic)?, &effect, false, &path)
            }
            EffectCommand::On { mic, effect } => {
                effects::switch(&pick(&mic)?, &effect, true, &path)
            }
        },
        Command::Use { mic, preset: key } => {
            let m = pick(&mic)?;
            let mut config = Config::load(&path)?;
            let replaced = config.set_preset(&m.id, Some(&m.name), Some(&key))?;
            config.save(&path)?;
            println!("{}: preset {key}, saved to {}", m.name, path.display());
            if !replaced.is_empty() {
                let all: Vec<_> = replaced.into_iter().map(|e| e.effect).collect();
                println!(
                    "It took the place of the microphone's own effects: {}",
                    effects::summary(&all)
                );
            }
            #[cfg(windows)]
            if install::has_filter(&m) {
                println!("The filter applies it within a quarter of a second.");
            } else {
                println!("Add the filter to this microphone with `owfx install` to hear it.");
            }
            Ok(())
        }
        Command::Clear { mic } => {
            let m = pick(&mic)?;
            let mut config = Config::load(&path)?;
            if config.remove(&m.id) {
                config.save(&path)?;
                println!("{}: effects removed from {}", m.name, path.display());
            } else {
                println!("{}: had no effects", m.name);
            }
            Ok(())
        }
        Command::Render {
            input,
            output,
            preset: key,
            plugin,
        } => render(&input, &output, key.as_deref(), &plugin, &path),
        #[cfg(windows)]
        Command::Plugin(command) => match command {
            PluginCommand::List => plugin::list(&path),
            PluginCommand::Folder(FolderCommand::List) => {
                plugin::list_folders();
                Ok(())
            }
            PluginCommand::Folder(FolderCommand::Add { folder }) => plugin::add_folder(&folder),
            PluginCommand::Folder(FolderCommand::Remove { folder }) => {
                plugin::remove_folder(&folder)
            }
            PluginCommand::Allow { plugin: p } => plugin::allow(&p, &path, true),
            PluginCommand::Deny { plugin: p } => plugin::allow(&p, &path, false),
            PluginCommand::Add { mic, plugin: p } => plugin::add(&pick(&mic)?, &p, &path),
            PluginCommand::Remove { mic, plugin: p } => plugin::remove(&pick(&mic)?, &p, &path),
            PluginCommand::Edit { mic, plugin: p } => plugin::editor(&pick(&mic)?, &p, &path),
        },
        #[cfg(not(windows))]
        Command::Plugin(_) => bail!("VST3 plugins are for Windows only"),
        #[cfg(windows)]
        Command::Install {
            mic,
            replace,
            dll,
            run,
        } => install::install(&pick(&mic)?, dll, replace, &run.run()),
        #[cfg(windows)]
        Command::Uninstall { mic, run, .. } => {
            let m = mic.as_deref().map(pick).transpose()?;
            install::uninstall(m.as_ref(), &run.run())
        }
        #[cfg(windows)]
        Command::Status => install::status(&list_mics()?),
        #[cfg(windows)]
        Command::Log => log::run(),
        #[cfg(not(windows))]
        Command::Install { .. } | Command::Uninstall { .. } | Command::Status | Command::Log => {
            bail!("the audio filter is for Windows only")
        }
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        Command::Serve { mic, output } => serve::run(&path, mic.as_deref(), output.as_deref()),
        #[cfg(not(any(target_os = "macos", target_os = "linux")))]
        Command::Serve { .. } => {
            bail!("`serve` is for macOS/Linux; on Windows the audio filter does this in-process")
        }
    }
}

/// The microphone `selector` names: a number from `owfx mics`, an id, or a
/// unique part of the name (case ignored).
fn pick(selector: &str) -> Result<Mic> {
    let mut mics = list_mics()?;
    if let Ok(n) = selector.parse::<usize>()
        && (1..=mics.len()).contains(&n)
    {
        return Ok(mics.swap_remove(n - 1));
    }
    let s = selector.to_lowercase();
    let hits: Vec<usize> = (0..mics.len())
        .filter(|&i| mics[i].id.to_lowercase() == s || mics[i].name.to_lowercase().contains(&s))
        .collect();
    match hits[..] {
        [one] => Ok(mics.swap_remove(one)),
        [] => bail!("no microphone matches \"{selector}\"; see `owfx mics`"),
        _ => {
            let names: Vec<&str> = hits.iter().map(|&i| mics[i].name.as_str()).collect();
            bail!(
                "\"{selector}\" matches {}; use its number from `owfx mics`",
                names.join(", ")
            )
        }
    }
}

/// The preset's effects, then the plugins.
fn chain(key: Option<&str>, plugins: &[String], config: &Path) -> Result<(String, Chain)> {
    let mut names = Vec::new();
    let mut effects = Vec::new();
    if let Some(key) = key {
        let (_, p) = Config::load(config)?
            .find_preset(key)
            .with_context(|| format!("unknown preset \"{key}\"; see `owfx presets`"))?;
        names.push(p.name);
        effects = p.effects;
    }
    #[cfg(windows)]
    {
        for selector in plugins {
            let class = plugin::find(selector)?;
            names.push(class.name.clone());
            effects.push(EffectConfig::Vst3(plugin::settings(&class)?));
        }
    }
    #[cfg(not(windows))]
    if !plugins.is_empty() {
        bail!("VST3 plugins are for Windows only");
    }
    #[cfg(windows)]
    let chain = Chain::with_plugins(&effects, |p| {
        let plugin = openwave_fx_vst3_host::Plugin::load(p)?;
        Ok(Some(Box::new(plugin) as Box<dyn openwave_fx_dsp::Effect>))
    })?;
    #[cfg(not(windows))]
    let chain = Chain::new(&effects)?;
    Ok((names.join(" + "), chain))
}

fn render(
    input: &PathBuf,
    output: &PathBuf,
    key: Option<&str>,
    plugins: &[String],
    config: &Path,
) -> Result<()> {
    let (name, mut chain) = chain(key, plugins, config)?;
    let bytes = std::fs::read(input).with_context(|| format!("reading {}", input.display()))?;
    let mut w = wav::read(&bytes).with_context(|| format!("reading {}", input.display()))?;
    let channels = usize::from(w.channels);
    chain.prepare(w.sample_rate as f32, channels);
    #[cfg(windows)]
    if let Some(e) = openwave_fx_vst3_host::take_errors().first() {
        bail!("a plugin cannot run on this file: {e}");
    }
    // Windows' audio engine hands the filter 10 ms at a time; do the same.
    let block = (w.sample_rate as usize / 100).max(1) * channels;
    for chunk in w.samples.chunks_mut(block) {
        chain.process(chunk);
    }
    // Dropping the chain tells of a plugin that crashed on the way.
    let (effects, delay) = (chain.len(), chain.latency());
    drop(chain);
    #[cfg(windows)]
    if let Some(e) = openwave_fx_vst3_host::take_errors().first() {
        bail!("a plugin failed on this file: {e}");
    }
    std::fs::write(output, wav::write(&w))
        .with_context(|| format!("writing {}", output.display()))?;
    let seconds = w.samples.len() as f32 / channels as f32 / w.sample_rate as f32;
    println!(
        "{} -> {}: {name} ({} effects, {:.1} s, {} Hz, {} ch, {} frames delay)",
        input.display(),
        output.display(),
        effects,
        seconds,
        w.sample_rate,
        w.channels,
        delay
    );
    Ok(())
}
