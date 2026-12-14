//! `fxtool plugin`: list VST3 plugins, approve them for the audio filter, put
//! them on a microphone and open their editors.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow, bail};
use openwave_fx_control::{Config, EffectConfig, Mic, MicEffect, Vst3Config};
use openwave_fx_install::{Registry, Value, WinRegistry, is_admin};
use openwave_fx_vst3_host::{
    APPROVED_KEY, FOLDERS_KEY, PluginClass, Policy, State, approval_name, classes, custom_folders,
    edit_live, is_approved, only_admins_can_change, only_admins_can_change_folder, plugin_folder,
    plugins, resolve,
};

/// The crash markers the filter keeps next to its config.
fn markers(config: &Path) -> PathBuf {
    config.with_file_name("plugins")
}

fn stem(path: &Path) -> String {
    path.file_stem()
        .map_or_else(String::new, |s| s.to_string_lossy().into_owned())
}

/// The effects in a plugin file, errors as `anyhow`'s.
fn effects_in(path: &Path) -> Result<Vec<PluginClass>> {
    classes(path).map_err(|e| anyhow!(e))
}

/// The plugin `selector` names: a `.vst3` file or bundle, or a unique part of
/// an installed plugin's file or effect name (case ignored).
pub fn find(selector: &str) -> Result<PluginClass> {
    let path = Path::new(selector);
    if path.exists() {
        return effects_in(path)?
            .into_iter()
            .next()
            .with_context(|| format!("{selector} has no audio effect"));
    }
    let want = selector.to_lowercase();
    let all = plugins();
    // By file name first, which needs no plugin loaded.
    let mut hits: Vec<PluginClass> = all
        .iter()
        .filter(|p| stem(p).to_lowercase().contains(&want))
        .filter_map(|p| classes(p).ok()?.into_iter().next())
        .collect();
    if hits.is_empty() {
        hits = all
            .iter()
            .flat_map(|p| classes(p).unwrap_or_default())
            .filter(|c| c.name.to_lowercase().contains(&want))
            .collect();
    }
    let exact: Vec<usize> = (0..hits.len())
        .filter(|&i| {
            hits[i].name.to_lowercase() == want || stem(&hits[i].path).to_lowercase() == want
        })
        .collect();
    if let [one] = exact[..] {
        return Ok(hits.swap_remove(one));
    }
    match hits.len() {
        1 => Ok(hits.remove(0)),
        0 => bail!(
            "no plugin matches \"{selector}\"; see `fxtool plugin list` (and `fxtool plugin folder \
             add` for plugins kept elsewhere)"
        ),
        _ => {
            let names: Vec<&str> = hits.iter().map(|c| c.name.as_str()).collect();
            bail!(
                "\"{selector}\" matches {}; be more specific, or give the file",
                names.join(", ")
            )
        }
    }
}

/// How the config names a plugin.
pub fn settings(class: &PluginClass) -> Result<Vst3Config> {
    Ok(Vst3Config {
        path: approval_name(&class.path).map_err(|e| anyhow!(e))?,
        class: Some(class.id.clone()),
        ..Default::default()
    })
}

/// Whether a config entry is this plugin.
fn is_this(effect: &EffectConfig, class: &PluginClass) -> bool {
    let EffectConfig::Vst3(p) = effect else {
        return false;
    };
    let same_file = resolve(Path::new(&p.path)).is_ok_and(|dll| {
        approval_name(&dll)
            .is_ok_and(|a| approval_name(&class.path).is_ok_and(|b| a.eq_ignore_ascii_case(&b)))
    });
    same_file
        && p.class
            .as_ref()
            .is_none_or(|id| id.eq_ignore_ascii_case(&class.id))
}

pub fn list(config: &Path) -> Result<()> {
    let all = plugins();
    if all.is_empty() {
        println!("No VST3 plugins found; see `fxtool plugin folder list` for where.");
    }
    for dll in all {
        let approved = if Policy::crashed(&markers(config), &dll) {
            "off: crashed the audio engine"
        } else if is_approved(&dll) {
            "approved"
        } else {
            "not approved"
        };
        let refused = refusal(&dll);
        match classes(&dll) {
            Ok(found) => {
                for c in found {
                    let by = if c.vendor.is_empty() {
                        String::new()
                    } else {
                        format!("  by {}", c.vendor)
                    };
                    println!("{}{by}  [{approved}]", c.name);
                    println!("   {}", c.path.display());
                    if let Some(why) = &refused {
                        println!("   the filter won't load it: {why}");
                    }
                }
            }
            Err(e) => println!("(unreadable) {e}"),
        }
    }
    Ok(())
}

/// Whether `path` is `folder` or inside it, as Windows compares names.
fn inside(path: &Path, folder: &Path) -> bool {
    let lower = |p: &Path| PathBuf::from(p.to_string_lossy().to_lowercase());
    lower(path).starts_with(lower(folder))
}

/// Why the filter would not load the plugin DLL from where it is.
fn refusal(dll: &Path) -> Option<String> {
    let dll = PathBuf::from(approval_name(dll).ok()?);
    if inside(&dll, &plugin_folder()) {
        return None;
    }
    let Some(folder) = custom_folders().into_iter().find(|f| inside(&dll, f)) else {
        return Some("it is not in a plugin folder; see `fxtool plugin folder add`".into());
    };
    only_admins_can_change(&dll, &folder).err()
}

/// How to leave a folder to administrators alone.
fn lock_help(folder: &Path) -> String {
    let f = folder.display();
    format!(
        "In an administrator terminal, this leaves the folder to administrators (others can \
         still read it):\n  icacls \"{f}\" /setowner \"*S-1-5-32-544\" /t\n  icacls \"{f}\" \
         /inheritance:r /grant:r \"*S-1-5-32-544:(OI)(CI)F\" \"*S-1-5-18:(OI)(CI)F\" \
         \"*S-1-5-32-545:(OI)(CI)RX\"\n  icacls \"{f}\\*\" /reset /t\nIf the path named above \
         is a folder higher up, move the plugins somewhere like C:\\Program Files instead."
    )
}

pub fn list_folders() {
    println!("{}  (the system's)", plugin_folder().display());
    for folder in custom_folders() {
        println!("{}", folder.display());
        if let Err(why) = only_admins_can_change_folder(&folder) {
            println!("   the filter won't load from it: {why}");
        }
    }
}

pub fn add_folder(folder: &Path) -> Result<()> {
    if !folder.is_dir() {
        bail!("{} is not a folder", folder.display());
    }
    let name = approval_name(folder).map_err(|e| anyhow!(e))?;
    let folder = PathBuf::from(&name);
    if folder.parent().is_none() {
        bail!("give the folder the plugins are in, not a whole drive");
    }
    if !is_admin() {
        bail!("this needs an administrator: run fxtool from an administrator terminal");
    }
    WinRegistry.set(FOLDERS_KEY, &name, &Value::dword(1), true)?;
    println!("Plugins are now looked for in {name} too.");
    println!("Approve each one for the filter with `fxtool plugin allow`, as usual.");
    if let Err(why) = only_admins_can_change_folder(&folder) {
        println!(
            "\nThe filter won't load from it yet: {why}. It runs inside Windows' audio service, \
             so it only loads what administrators alone can change.\n{}",
            lock_help(&folder)
        );
    }
    Ok(())
}

pub fn remove_folder(folder: &Path) -> Result<()> {
    // It may be gone by now, so it need not resolve.
    let name = match approval_name(folder) {
        Ok(name) => name,
        Err(_) => std::path::absolute(folder)?.to_string_lossy().into_owned(),
    };
    let name = name.trim_end_matches('\\');
    if !custom_folders()
        .iter()
        .any(|f| f.to_string_lossy().eq_ignore_ascii_case(name))
    {
        bail!("{name} is not one of the added folders; see `fxtool plugin folder list`");
    }
    if !is_admin() {
        bail!("this needs an administrator: run fxtool from an administrator terminal");
    }
    WinRegistry.delete(FOLDERS_KEY, name)?;
    println!("No longer looking in {name}.");
    Ok(())
}

pub fn allow(selector: &str, config: &Path, allow: bool) -> Result<()> {
    let class = find(selector)?;
    let name = approval_name(&class.path).map_err(|e| anyhow!(e))?;
    if !is_admin() {
        bail!("this needs an administrator: run fxtool from an administrator terminal");
    }
    if allow {
        WinRegistry.set(APPROVED_KEY, &name, &Value::dword(1), true)?;
        Policy::forgive(&markers(config), &class.path).map_err(|e| anyhow!(e))?;
        println!("Approved for the audio filter: {name}");
        if let Some(why) = refusal(Path::new(&name)) {
            println!("Note: the filter won't load it yet: {why}");
        }
    } else {
        WinRegistry.delete(APPROVED_KEY, &name)?;
        println!("No longer approved: {name}");
    }
    Ok(())
}

/// A plugin inside the microphone's preset can only be changed once the preset
/// is the microphone's own effects. Does that if so, and says so.
fn detach_for(config: &mut Config, mic: &Mic, class: &PluginClass) -> Result<bool> {
    let all = config.effects(&mic.id)?;
    let ours = |from_preset: bool| {
        all.iter()
            .any(|e| e.preset.is_some() == from_preset && is_this(&e.effect, class))
    };
    if ours(false) || !ours(true) {
        return Ok(false);
    }
    config.detach_preset(&mic.id)?;
    println!(
        "{} is part of {}'s preset, which is now the microphone's own effects.",
        class.name, mic.name
    );
    Ok(true)
}

pub fn add(mic: &Mic, selector: &str, path: &Path) -> Result<()> {
    let class = find(selector)?;
    let mut config = Config::load(path)?;
    let entry = config.mic_mut(&mic.id, Some(&mic.name));
    entry.enabled = true;
    entry
        .effects
        .push(EffectConfig::Vst3(settings(&class)?).into());
    config.save(path)?;
    println!(
        "{}: added {}, saved to {}",
        mic.name,
        class.name,
        path.display()
    );
    if !is_approved(&class.path) {
        println!(
            "The filter leaves it out until an administrator runs `fxtool plugin allow \
             \"{selector}\"`."
        );
    }
    println!("It has its default settings; change them with `fxtool plugin edit`.");
    Ok(())
}

pub fn remove(mic: &Mic, selector: &str, path: &Path) -> Result<()> {
    let class = find(selector)?;
    let mut config = Config::load(path)?;
    detach_for(&mut config, mic, &class)?;
    let entry = config.mic_mut(&mic.id, Some(&mic.name));
    let before = entry.effects.len();
    entry
        .effects
        .retain(|e: &MicEffect| !is_this(&e.effect, &class));
    if entry.effects.len() == before {
        bail!("{} doesn't have {}", mic.name, class.name);
    }
    config.save(path)?;
    println!("{}: removed {}", mic.name, class.name);
    Ok(())
}

/// Opens the editor of the microphone's plugin, saving what it is set to as
/// it changes.
pub fn editor(mic: &Mic, selector: &str, path: &Path) -> Result<()> {
    let class = find(selector)?;
    let mut config = Config::load(path)?;
    if detach_for(&mut config, mic, &class)? {
        config.save(path)?;
    }
    let (index, current) = config
        .mic(&mic.id)
        .and_then(|m| {
            m.effects
                .iter()
                .enumerate()
                .find_map(|(i, e)| match &e.effect {
                    EffectConfig::Vst3(p) if is_this(&e.effect, &class) => Some((i, p.clone())),
                    _ => None,
                })
        })
        .with_context(|| {
            format!(
                "{} doesn't have {}; add it with `fxtool plugin add` first",
                mic.name, class.name
            )
        })?;
    println!(
        "Editing {} for {}: changes are saved, and heard, as you make them. Close its window \
         when done.",
        class.name, mic.name
    );
    // Writes a change to this plugin's entry, reading the file again each
    // time: it may have changed while the editor was open.
    let save = |change: &dyn Fn(&mut Vst3Config)| -> Result<()> {
        let mut config = Config::load(path)?;
        let entry = config.mic_mut(&mic.id, None).effects.get_mut(index);
        match entry.map(|e| &mut e.effect) {
            Some(EffectConfig::Vst3(p)) if p.path == current.path => change(p),
            _ => bail!("the microphone's effects changed while the editor was open; not saved"),
        }
        config.save(path)
    };
    let mut failed = false;
    let state = edit_live(
        &current,
        &format!("{} - {}", class.name, mic.name),
        |component| {
            let state = State {
                component: Some(component.to_vec()),
                controller: None,
            };
            let result = save(&|p| {
                let mut new = p.clone();
                state.write_to(&mut new);
                p.state = new.state;
            });
            // Say so once, not at every move of a knob.
            if let Err(e) = result
                && !std::mem::replace(&mut failed, true)
            {
                eprintln!("{e:#}");
            }
        },
    )
    .map_err(|e| anyhow!(e))?;
    save(&|p| state.write_to(p))?;
    println!("Saved to {}.", path.display());
    Ok(())
}
