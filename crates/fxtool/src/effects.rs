//! `fxtool effect` and `fxtool preset`: switch single effects of a microphone's
//! chain on and off, and save chains as presets.

use std::path::Path;

use anyhow::{Result, bail};
use openwave_fx_control::{Config, EffectConfig, Entry, Mic};

/// An effect as a person knows it: its type, or the plugin's file name.
fn name(effect: &EffectConfig) -> String {
    match effect {
        // The config's paths are Windows ones, wherever this runs.
        EffectConfig::Vst3(p) => {
            let file = p.path.rsplit(['\\', '/']).next().unwrap_or(&p.path);
            file.strip_suffix(".vst3").unwrap_or(file).to_string()
        }
        other => other.name().to_string(),
    }
}

pub fn summary(effects: &[EffectConfig]) -> String {
    effects.iter().map(name).collect::<Vec<_>>().join(" -> ")
}

/// The effect `selector` means: its number in the list, or a unique part of
/// its name (case ignored).
fn pick(entries: &[Entry], selector: &str) -> Result<usize> {
    if let Ok(n) = selector.parse::<usize>()
        && (1..=entries.len()).contains(&n)
    {
        return Ok(n - 1);
    }
    let want = selector.to_lowercase();
    let names: Vec<String> = entries
        .iter()
        .map(|e| name(&e.effect).to_lowercase())
        .collect();
    let mut hits: Vec<usize> = (0..names.len()).filter(|&i| names[i] == want).collect();
    if hits.is_empty() {
        hits = (0..names.len())
            .filter(|&i| names[i].contains(&want))
            .collect();
    }
    match hits[..] {
        [one] => Ok(one),
        [] => bail!("no effect matches \"{selector}\"; see `fxtool effect list`"),
        _ => {
            bail!("\"{selector}\" matches several effects; use a number from `fxtool effect list`")
        }
    }
}

pub fn list(mic: &Mic, path: &Path) -> Result<()> {
    let config = Config::load(path)?;
    let entries = config.effects(&mic.id)?;
    if entries.is_empty() {
        println!("{} has no effects.", mic.name);
        return Ok(());
    }
    if config.mic(&mic.id).is_some_and(|m| !m.enabled) {
        println!("{}: all effects are turned off.", mic.name);
    } else {
        println!("{}:", mic.name);
    }
    for (i, e) in entries.iter().enumerate() {
        let state = if e.enabled { "on " } else { "off" };
        let from = e
            .preset
            .as_ref()
            .map_or_else(String::new, |p| format!("  (preset {p})"));
        println!("{:>3}  {state}  {}{from}", i + 1, name(&e.effect));
    }
    Ok(())
}

pub fn switch(mic: &Mic, selector: &str, on: bool, path: &Path) -> Result<()> {
    let mut config = Config::load(path)?;
    let entries = config.effects(&mic.id)?;
    let index = pick(&entries, selector)?;
    let effect = name(&entries[index].effect);
    let state = if on { "on" } else { "off" };
    if entries[index].enabled == on {
        println!("{}: {effect} is already {state}.", mic.name);
        return Ok(());
    }
    let detached = config.set_effect_enabled(&mic.id, index, on)?;
    config.save(path)?;
    println!("{}: {effect} is {state}.", mic.name);
    if detached {
        println!("The preset's effects are now the microphone's own, so one could be changed.");
    }
    Ok(())
}

pub fn save_preset(mic: &Mic, preset: &str, path: &Path) -> Result<()> {
    let mut config = Config::load(path)?;
    let replaced = config.save_preset(&mic.id, preset)?;
    config.save(path)?;
    let preset = preset.trim();
    let what = if replaced { "replaced" } else { "saved" };
    println!("Preset \"{preset}\" {what}; use it with `fxtool use <mic> \"{preset}\"`.");
    Ok(())
}

pub fn delete_preset(preset: &str, path: &Path) -> Result<()> {
    let mut config = Config::load(path)?;
    config.delete_preset(preset)?;
    config.save(path)?;
    println!("Preset \"{preset}\" deleted.");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use openwave_fx_control::Vst3Config;

    #[test]
    fn picks_by_number_or_name() {
        let entry = |effect| Entry {
            effect,
            enabled: true,
            preset: None,
        };
        let entries = [
            entry(EffectConfig::Gain { gain: 0.0 }),
            entry(EffectConfig::Vst3(Vst3Config {
                path: r"C:\x\RNNoise.vst3".into(),
                ..Default::default()
            })),
            entry(EffectConfig::Gain { gain: 1.0 }),
        ];
        assert_eq!(pick(&entries, "2").unwrap(), 1);
        assert_eq!(pick(&entries, "rnn").unwrap(), 1);
        assert!(pick(&entries, "gain").is_err(), "two of them");
        assert!(pick(&entries, "4").is_err());
        assert!(pick(&entries, "gate").is_err());
    }
}
