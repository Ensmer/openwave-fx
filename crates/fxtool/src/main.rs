//! `fxtool`: try openwave-fx from the command line.

#[cfg(windows)]
mod install;
#[cfg(windows)]
mod log;
mod wav;

use std::path::PathBuf;

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand};
use openwave_fx_control::config::default_path;
use openwave_fx_control::{Config, Mic, list_mics, preset, presets};
use openwave_fx_dsp::Chain;

#[derive(Parser)]
#[command(
    name = "fxtool",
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
    /// List the built-in presets and their effects
    Presets,
    /// Use a preset on a microphone (saved in the config file)
    Use {
        /// A number from `fxtool mics`, an id, or part of the name
        mic: String,
        preset: String,
    },
    /// Remove a microphone's effects from the config file
    Clear {
        /// A number from `fxtool mics`, an id, or part of the name
        mic: String,
    },
    /// Run a WAV file through a preset, to hear what it does
    Render {
        input: PathBuf,
        output: PathBuf,
        #[arg(long)]
        preset: String,
    },
    /// Add the audio filter to a microphone, so Windows runs its effects
    /// (needs an administrator)
    Install {
        /// A number from `fxtool mics`, an id, or part of the name
        mic: String,
        /// Swap the microphone driver's own effects for openwave-fx
        /// (uninstalling puts them back)
        #[arg(long)]
        replace: bool,
        /// The filter DLL to install (default: next to fxtool.exe)
        #[arg(long, value_name = "PATH")]
        dll: Option<PathBuf>,
        #[command(flatten)]
        run: RunArgs,
    },
    /// Take the audio filter off a microphone, putting back its own settings
    /// (needs an administrator)
    Uninstall {
        /// A number from `fxtool mics`, an id, or part of the name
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
    /// Show the audio filter's messages as they happen (needs an
    /// administrator; UTC times)
    Log,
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
                    Some(c) => match (&c.preset, c.effects.len()) {
                        (Some(p), 0) => format!("preset {p}"),
                        (Some(p), n) => format!("preset {p} + {n} effects"),
                        (None, n) => format!("{n} effects"),
                    },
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
                let names: Vec<&str> = p.effects.iter().map(|e| e.name()).collect();
                println!("   {}", names.join(" -> "));
            }
            Ok(())
        }
        Command::Use { mic, preset: key } => {
            let m = pick(&mic)?;
            let mut config = Config::load(&path)?;
            config.set_preset(&m.id, Some(&m.name), Some(&key))?;
            config.save(&path)?;
            println!("{}: preset {key}, saved to {}", m.name, path.display());
            #[cfg(windows)]
            if install::has_filter(&m) {
                println!("The filter applies it within a quarter of a second.");
            } else {
                println!("Add the filter to this microphone with `fxtool install` to hear it.");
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
        } => render(&input, &output, &key),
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
        Command::Log => log::run("openwave-fx:"),
        #[cfg(not(windows))]
        Command::Install { .. } | Command::Uninstall { .. } | Command::Status | Command::Log => {
            bail!("the audio filter is for Windows only")
        }
    }
}

/// The microphone `selector` names: a number from `fxtool mics`, an id, or a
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
        [] => bail!("no microphone matches \"{selector}\"; see `fxtool mics`"),
        _ => {
            let names: Vec<&str> = hits.iter().map(|&i| mics[i].name.as_str()).collect();
            bail!(
                "\"{selector}\" matches {}; use its number from `fxtool mics`",
                names.join(", ")
            )
        }
    }
}

fn render(input: &PathBuf, output: &PathBuf, key: &str) -> Result<()> {
    let p =
        preset(key).with_context(|| format!("unknown preset \"{key}\"; see `fxtool presets`"))?;
    let bytes = std::fs::read(input).with_context(|| format!("reading {}", input.display()))?;
    let mut w = wav::read(&bytes).with_context(|| format!("reading {}", input.display()))?;
    let mut chain = Chain::new(&p.effects)?;
    let channels = usize::from(w.channels);
    chain.prepare(w.sample_rate as f32, channels);
    // Windows' audio engine hands the filter 10 ms at a time; do the same.
    let block = (w.sample_rate as usize / 100).max(1) * channels;
    for chunk in w.samples.chunks_mut(block) {
        chain.process(chunk);
    }
    std::fs::write(output, wav::write(&w))
        .with_context(|| format!("writing {}", output.display()))?;
    let seconds = w.samples.len() as f32 / channels as f32 / w.sample_rate as f32;
    println!(
        "{} -> {}: {} ({} effects, {:.1} s, {} Hz, {} ch, {} frames delay)",
        input.display(),
        output.display(),
        p.name,
        chain.len(),
        seconds,
        w.sample_rate,
        w.channels,
        chain.latency()
    );
    Ok(())
}
