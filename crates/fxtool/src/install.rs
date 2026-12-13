//! `fxtool install`, `uninstall` and `status`: add the audio filter to a
//! microphone, take it off again, and show where it is.

use std::path::PathBuf;

use anyhow::{Context, Result, bail};
use openwave_fx_control::Mic;
use openwave_fx_install::{
    Action, DLL_NAME, MicFx, Paths, Registry, WinRegistry, apply, effect_name, enhancements_off,
    installed_mics, is_admin, mic_fx, plan_install, plan_uninstall, plan_unregister, restart_audio,
};

/// How a change is carried out.
pub struct Run {
    pub dry_run: bool,
    pub restart_audio: bool,
}

fn env_dir(var: &str, fallback: &str) -> PathBuf {
    std::env::var_os(var).map_or_else(|| PathBuf::from(fallback), PathBuf::from)
}

pub fn paths(dll: Option<PathBuf>) -> Result<Paths> {
    let source_dll = match dll {
        Some(p) => Some(p),
        None => {
            let exe = std::env::current_exe().context("finding fxtool.exe")?;
            exe.parent()
                .map(|d| d.join(DLL_NAME))
                .filter(|p| p.exists())
        }
    };
    Ok(Paths {
        source_dll,
        dll: env_dir("ProgramW6432", r"C:\Program Files")
            .join("openwave-fx")
            .join(DLL_NAME),
        backups: env_dir("ProgramData", r"C:\ProgramData")
            .join("openwave-fx")
            .join("backup"),
    })
}

/// Prints the plan, then carries it out unless this is a dry run.
fn carry_out(actions: &[Action], run: &Run) -> Result<bool> {
    if actions.is_empty() {
        println!("Nothing to change.");
        return Ok(false);
    }
    println!(
        "{}:",
        if run.dry_run {
            "Would change"
        } else {
            "Changing"
        }
    );
    for a in actions {
        println!("  {a}");
    }
    if run.dry_run {
        println!("Dry run: nothing changed.");
        return Ok(false);
    }
    if !is_admin() {
        bail!("changing these needs an administrator: run fxtool from an administrator terminal");
    }
    apply(&mut WinRegistry, actions)?;
    Ok(true)
}

fn after_change(run: &Run, what: &str) -> Result<()> {
    if run.restart_audio {
        println!("Restarting Windows Audio...");
        restart_audio().context("restarting Windows Audio")?;
        println!("Done: {what}.");
    } else {
        println!(
            "Done. Windows applies it when the audio service restarts: run again with \
             --restart-audio, or restart Windows."
        );
    }
    Ok(())
}

pub fn install(mic: &Mic, dll: Option<PathBuf>, replace: bool, run: &Run) -> Result<()> {
    let paths = paths(dll)?;
    let reg = WinRegistry;
    if paths.source_dll.is_none() && !paths.dll.exists() {
        bail!(
            "{DLL_NAME} isn't next to fxtool.exe; build it (cargo build -p openwave-fx-apo) or \
             pass --dll"
        );
    }
    println!("{}", mic.name);
    let actions = plan_install(&reg, &paths, &mic.id, replace)?;
    let changed = carry_out(&actions, run)?;
    if enhancements_off(&reg, &mic.id)? {
        println!(
            "Note: \"Audio enhancements\" is off for this microphone in Sound settings, so \
             Windows won't run the filter until it's on."
        );
    }
    if changed {
        after_change(run, "the filter runs on this microphone")?;
        println!("Choose its effects with `fxtool use <mic> <preset>`.");
    }
    Ok(())
}

pub fn uninstall(mic: Option<&Mic>, run: &Run) -> Result<()> {
    let paths = paths(None)?;
    let reg = WinRegistry;
    let mut ids: Vec<String> = match mic {
        Some(m) => {
            println!("{}", m.name);
            vec![m.id.clone()]
        }
        None => installed_mics(&reg)?,
    };
    // Mics with a backup but no filter any more (a driver update reset them)
    // only need the backup removed; plan_uninstall handles both.
    ids.dedup();
    let mut actions = Vec::new();
    for id in &ids {
        actions.extend(plan_uninstall(&reg, &paths, id)?);
    }
    let left: Vec<String> = installed_mics(&reg)?
        .into_iter()
        .filter(|id| !ids.contains(id))
        .collect();
    if left.is_empty() {
        actions.extend(plan_unregister(&reg, &paths)?);
    } else {
        println!(
            "The filter stays installed for {} other microphone(s).",
            left.len()
        );
    }
    if carry_out(&actions, run)? {
        after_change(run, "the filter is off")?;
    }
    Ok(())
}

pub fn status(mics: &[Mic]) -> Result<()> {
    let paths = paths(None)?;
    let reg = WinRegistry;
    let class = format!(
        r"{}\{}\InprocServer32",
        openwave_fx_install::CLASS_KEY,
        openwave_fx_apo::CLSID_TEXT
    );
    match reg.value(&class, "")? {
        Some(v) => println!("Filter registered: {v}"),
        None => println!("Filter not registered."),
    }
    if paths.dll.exists() {
        println!("DLL installed: {}", paths.dll.display());
    }
    for (i, m) in mics.iter().enumerate() {
        let fx = match mic_fx(&reg, &m.id)? {
            MicFx::Installed => "openwave-fx".to_string(),
            MicFx::Free => "-".to_string(),
            MicFx::Taken(others) => {
                let names: Vec<String> = others.iter().map(|c| effect_name(&reg, c)).collect();
                format!("driver: {}", names.join(", "))
            }
            MicFx::NoSettings => "no effect settings".to_string(),
        };
        let off = if enhancements_off(&reg, &m.id)? {
            "  (audio enhancements off)"
        } else {
            ""
        };
        println!("{}  {}  [{}]  {fx}{off}", i + 1, m.name, m.state);
    }
    Ok(())
}

/// For `fxtool use`: whether the filter is on the microphone.
pub fn has_filter(mic: &Mic) -> bool {
    matches!(mic_fx(&WinRegistry, &mic.id), Ok(MicFx::Installed))
}
