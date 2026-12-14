//! The config file: which effects run on which microphone.
//!
//! Windows: `%APPDATA%\openwave-fx\config.toml`.
//!
//! ```toml
//! [[mic]]
//! id = "{0.0.1.00000000}.{9fe3d5ee-c1ec-4058-a34c-fa51f3f42f9b}"
//! name = "Microphone (Elgato Wave:1)"   # for people; the id is what counts
//! preset = "broadcast"                  # a built-in preset, then...
//!
//! [[mic.effect]]                        # ...these effects after it
//! type = "gain"
//! gain = 2
//! ```
//!
//! `id` is the Windows endpoint ID (see [`crate::list_mics`]). `enabled = false`
//! keeps the settings but runs nothing.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use openwave_fx_dsp::{EffectConfig, preset};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    #[serde(default, rename = "mic", skip_serializing_if = "Vec::is_empty")]
    pub mics: Vec<MicConfig>,
}

/// What a microphone is set to, as a menu shows it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Choice {
    /// No entry, turned off, or nothing in it.
    Off,
    /// A built-in preset alone (by key).
    Preset(String),
    /// Its own effects, with or without a preset: edited in the file.
    Custom,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MicConfig {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default = "yes", skip_serializing_if = "is_true")]
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preset: Option<String>,
    #[serde(default, rename = "effect", skip_serializing_if = "Vec::is_empty")]
    pub effects: Vec<EffectConfig>,
}

fn yes() -> bool {
    true
}

fn is_true(b: &bool) -> bool {
    *b
}

impl MicConfig {
    pub fn new(id: &str, name: Option<&str>) -> Self {
        MicConfig {
            id: id.to_string(),
            name: name.map(str::to_string),
            enabled: true,
            preset: None,
            effects: Vec::new(),
        }
    }

    /// The effects to run, in order: the preset's, then this mic's own. Empty
    /// when disabled.
    pub fn chain(&self) -> Result<Vec<EffectConfig>> {
        if !self.enabled {
            return Ok(Vec::new());
        }
        let mut out = match &self.preset {
            Some(key) => {
                preset(key)
                    .with_context(|| format!("unknown preset \"{key}\""))?
                    .effects
            }
            None => Vec::new(),
        };
        out.extend(self.effects.iter().cloned());
        Ok(out)
    }
}

impl Config {
    /// Read config text, rejecting typos, unknown presets, out-of-range values
    /// and a microphone listed twice.
    pub fn parse(text: &str) -> Result<Self> {
        let config: Config = toml::from_str(text)?;
        for (i, m) in config.mics.iter().enumerate() {
            if config.mics[..i]
                .iter()
                .any(|o| o.id.eq_ignore_ascii_case(&m.id))
            {
                bail!("microphone {} is listed twice", m.id);
            }
            for e in &m.effects {
                e.validate()
                    .with_context(|| format!("microphone {}", m.id))?;
            }
            if let Some(key) = &m.preset
                && preset(key).is_none()
            {
                bail!("microphone {}: unknown preset \"{key}\"", m.id);
            }
        }
        Ok(config)
    }

    /// The config at `path`; an empty one if there is no file yet.
    pub fn load(path: &Path) -> Result<Self> {
        match std::fs::read_to_string(path) {
            Ok(text) => Self::parse(&text).with_context(|| format!("reading {}", path.display())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Config::default()),
            Err(e) => Err(e).with_context(|| format!("reading {}", path.display())),
        }
    }

    /// Write to `path` (through a temporary file, so a reader never sees half).
    pub fn save(&self, path: &Path) -> Result<()> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
        }
        let text = format!(
            "# openwave-fx: effects per microphone. See `fxtool mics` for ids.\n\n{}",
            toml::to_string_pretty(self)?
        );
        // A whole new file, so the filter never reads half of one, put in
        // place keeping the old one's permissions (the installer lets every
        // user edit the installed config). Where only the file itself may be
        // written (that config's folder is administrators'), it is rewritten
        // in place; the filter keeps its effects through a half-written read
        // and takes the next one.
        let tmp = path.with_extension("toml.tmp");
        let replaced = std::fs::write(&tmp, &text).and_then(|()| {
            replace(&tmp, path).inspect_err(|_| {
                let _ = std::fs::remove_file(&tmp);
            })
        });
        match replaced {
            Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
                std::fs::write(path, &text).with_context(|| format!("writing {}", path.display()))
            }
            r => r.with_context(|| format!("replacing {}", path.display())),
        }
    }

    pub fn mic(&self, id: &str) -> Option<&MicConfig> {
        self.mics.iter().find(|m| m.id.eq_ignore_ascii_case(id))
    }

    /// The entry for `id`, added if missing. `name` is updated when given.
    pub fn mic_mut(&mut self, id: &str, name: Option<&str>) -> &mut MicConfig {
        let i = match self.mics.iter().position(|m| m.id.eq_ignore_ascii_case(id)) {
            Some(i) => i,
            None => {
                self.mics.push(MicConfig::new(id, name));
                self.mics.len() - 1
            }
        };
        let m = &mut self.mics[i];
        if let Some(n) = name {
            m.name = Some(n.to_string());
        }
        m
    }

    /// Use `key` (a built-in preset) on a microphone, or no preset with `None`.
    pub fn set_preset(&mut self, id: &str, name: Option<&str>, key: Option<&str>) -> Result<()> {
        if let Some(k) = key
            && preset(k).is_none()
        {
            bail!("unknown preset \"{k}\"");
        }
        let m = self.mic_mut(id, name);
        m.preset = key.map(str::to_string);
        m.enabled = true;
        Ok(())
    }

    /// What a microphone is set to.
    pub fn choice(&self, id: &str) -> Choice {
        match self.mic(id) {
            None => Choice::Off,
            Some(m) if !m.enabled => Choice::Off,
            Some(m) => match (&m.preset, m.effects.is_empty()) {
                (None, true) => Choice::Off,
                (Some(p), true) => Choice::Preset(p.clone()),
                _ => Choice::Custom,
            },
        }
    }

    /// Stop a microphone's effects, keeping its settings for later. Returns
    /// whether it had an entry.
    pub fn turn_off(&mut self, id: &str) -> bool {
        match self.mics.iter_mut().find(|m| m.id.eq_ignore_ascii_case(id)) {
            Some(m) => {
                m.enabled = false;
                true
            }
            None => false,
        }
    }

    /// Forget a microphone's settings. Returns whether it had any.
    pub fn remove(&mut self, id: &str) -> bool {
        let before = self.mics.len();
        self.mics.retain(|m| !m.id.eq_ignore_ascii_case(id));
        self.mics.len() != before
    }
}

/// Environment variable that overrides [`default_path`].
pub const CONFIG_ENV: &str = "OPENWAVE_FX_CONFIG";

/// `%ProgramData%\openwave-fx\config.toml` on Windows, `$XDG_CONFIG_HOME`
/// (or `~/.config`) elsewhere; [`CONFIG_ENV`] overrides it.
/// Puts `new` in place of `path`. On Windows an existing file's permissions
/// stay: a rename would give it the folder's instead.
fn replace(new: &Path, path: &Path) -> std::io::Result<()> {
    #[cfg(windows)]
    if path.exists() {
        use windows::Win32::Storage::FileSystem::{REPLACE_FILE_FLAGS, ReplaceFileW};
        use windows::core::{HSTRING, PCWSTR};
        let (old, new) = (HSTRING::from(path), HSTRING::from(new));
        return unsafe {
            ReplaceFileW(
                &old,
                &new,
                PCWSTR::null(),
                REPLACE_FILE_FLAGS(0),
                None,
                None,
            )
        }
        .map_err(|e| std::io::Error::from_raw_os_error(e.code().0 & 0xffff));
    }
    std::fs::rename(new, path)
}

/// The audio filter's log, next to the config: the filter's account (LOCAL
/// SERVICE) can create files there, and anyone can read them.
pub fn log_path() -> Result<PathBuf> {
    Ok(default_path()?.with_file_name("openwave-fx.log"))
}

pub fn default_path() -> Result<PathBuf> {
    if let Some(path) = std::env::var_os(CONFIG_ENV) {
        return Ok(PathBuf::from(path));
    }
    let base = if cfg!(windows) {
        // Machine-wide: the audio filter runs as LOCAL SERVICE inside
        // audiodg.exe and cannot read the user's own folders.
        Some(
            std::env::var_os("ProgramData")
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from(r"C:\ProgramData")),
        )
    } else {
        std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
    };
    Ok(base
        .context("cannot find the user's config folder")?
        .join("openwave-fx")
        .join("config.toml"))
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID: &str = "{0.0.1.00000000}.{9fe3d5ee-c1ec-4058-a34c-fa51f3f42f9b}";

    #[test]
    fn reads_the_documented_format() {
        let text = format!(
            "[[mic]]\nid = \"{ID}\"\nname = \"Microphone (Elgato Wave:1)\"\npreset = \"broadcast\"\n\n\
             [[mic.effect]]\ntype = \"gain\"\ngain = 2\n"
        );
        let c = Config::parse(&text).unwrap();
        let m = c.mic(&ID.to_uppercase()).unwrap();
        assert!(m.enabled);
        let chain = m.chain().unwrap();
        let broadcast = preset("broadcast").unwrap().effects;
        assert_eq!(chain.len(), broadcast.len() + 1);
        assert_eq!(chain.last(), Some(&EffectConfig::Gain { gain: 2.0 }));
    }

    #[test]
    fn disabled_runs_nothing() {
        let text = format!("[[mic]]\nid = \"{ID}\"\nenabled = false\npreset = \"clean\"\n");
        assert!(
            Config::parse(&text).unwrap().mics[0]
                .chain()
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn rejects_typos_unknown_presets_and_duplicates() {
        assert!(Config::parse(&format!("[[mic]]\nid = \"{ID}\"\npresett = \"clean\"\n")).is_err());
        assert!(Config::parse(&format!("[[mic]]\nid = \"{ID}\"\npreset = \"nope\"\n")).is_err());
        let twice = format!(
            "[[mic]]\nid = \"{ID}\"\n\n[[mic]]\nid = \"{}\"\n",
            ID.to_uppercase()
        );
        assert!(Config::parse(&twice).is_err());
        let range = format!("[[mic]]\nid = \"{ID}\"\n[[mic.effect]]\ntype = \"gain\"\ngain = 90\n");
        assert!(Config::parse(&range).is_err());
    }

    #[test]
    fn edits_and_writes_back() {
        let mut c = Config::default();
        c.set_preset(ID, Some("Mic"), Some("robot")).unwrap();
        assert!(c.set_preset(ID, None, Some("nope")).is_err());
        c.mic_mut(ID, None)
            .effects
            .push(EffectConfig::Gain { gain: -3.0 });
        let text = toml::to_string_pretty(&c).unwrap();
        assert_eq!(Config::parse(&text).unwrap(), c);
        assert!(c.remove(&ID.to_uppercase()));
        assert!(c.mics.is_empty());
    }

    #[test]
    fn saves_and_loads() {
        let dir = std::env::temp_dir().join(format!("openwave-fx-test-{}", std::process::id()));
        let path = dir.join("config.toml");
        assert_eq!(Config::load(&path).unwrap(), Config::default());
        let mut c = Config::default();
        c.set_preset(ID, Some("Mic"), Some("clean")).unwrap();
        c.save(&path).unwrap();
        assert_eq!(Config::load(&path).unwrap(), c);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The installer lets every user edit the config; a save by anyone must
    /// keep that.
    #[cfg(windows)]
    #[test]
    fn saving_keeps_the_files_permissions() {
        let dir = std::env::temp_dir().join(format!("openwave-fx-acl-{}", std::process::id()));
        let path = dir.join("config.toml");
        let mut c = Config::default();
        c.save(&path).unwrap();
        let icacls = |args: &[&str]| {
            let out = std::process::Command::new("icacls")
                .arg(&path)
                .args(args)
                .output()
                .unwrap();
            assert!(out.status.success());
            String::from_utf8_lossy(&out.stdout).into_owned()
        };
        // An explicit grant (not inherited: no "(I)") to BUILTIN\Users.
        icacls(&["/grant", "*S-1-5-32-545:(R,W)"]);
        assert!(icacls(&[]).contains(":(R,W)"));
        c.set_preset(ID, Some("Mic"), Some("robot")).unwrap();
        c.save(&path).unwrap();
        assert_eq!(Config::load(&path).unwrap(), c);
        assert!(icacls(&[]).contains(":(R,W)"), "the grant survives a save");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn choice_follows_the_entry() {
        let id = "{0.0.1.00000000}.{a}";
        let mut c = Config::default();
        assert_eq!(c.choice(id), Choice::Off);
        assert!(!c.turn_off(id), "nothing to turn off");
        c.set_preset(id, Some("Mic"), Some("robot")).unwrap();
        assert_eq!(c.choice(id), Choice::Preset("robot".into()));
        assert!(c.turn_off(id));
        assert_eq!(c.choice(id), Choice::Off);
        assert_eq!(c.mic(id).unwrap().preset.as_deref(), Some("robot"), "kept");
        c.set_preset(id, None, Some("clean")).unwrap();
        assert_eq!(c.choice(id), Choice::Preset("clean".into()), "back on");
        c.mic_mut(id, None)
            .effects
            .push(EffectConfig::Gain { gain: 3.0 });
        assert_eq!(c.choice(id), Choice::Custom);
        c.set_preset(id, None, None).unwrap();
        assert_eq!(c.choice(id), Choice::Custom, "own effects alone");
    }
}
