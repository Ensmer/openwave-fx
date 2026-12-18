//! The config file: which effects run on which microphone.
//!
//! Windows: `%APPDATA%\openwave-fx\config.toml`.
//!
//! ```toml
//! [[mic]]
//! id = "{0.0.1.00000000}.{9fe3d5ee-c1ec-4058-a34c-fa51f3f42f9b}"
//! name = "Microphone (USB Audio Device)"   # for people; the id is what counts
//! preset = "broadcast"                  # a preset, then...
//!
//! [[mic.effect]]                        # ...these effects after it
//! type = "gain"
//! gain = 2
//! enabled = false                       # kept, but not run
//!
//! [[preset]]                            # a preset of your own
//! name = "gaming"
//!
//! [[preset.effect]]
//! type = "high-pass"
//! ```
//!
//! `id` is the platform's device id from [`crate::list_mics`]: a Windows
//! endpoint ID, a macOS device UID, or a Linux source name. `enabled = false`
//! on a microphone keeps its settings but runs nothing. A preset is built in
//! or one of the file's own.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use openwave_fx_dsp::{EffectConfig, Preset, preset, presets};
use serde::{Deserialize, Deserializer, Serialize};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    #[serde(default, rename = "mic", skip_serializing_if = "Vec::is_empty")]
    pub mics: Vec<MicConfig>,
    /// Presets of the user's own, beside the built-in ones; each one's name
    /// is what selects it.
    #[serde(default, rename = "preset", skip_serializing_if = "Vec::is_empty")]
    pub presets: Vec<Preset>,
}

/// What a microphone is set to, as a menu shows it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Choice {
    /// No entry, turned off, or nothing in it.
    Off,
    /// A preset alone: a built-in one's key, or a saved one's name.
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
    pub effects: Vec<MicEffect>,
}

/// One of a microphone's own effects, which can be switched off by itself.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct MicEffect {
    #[serde(flatten)]
    pub effect: EffectConfig,
    #[serde(skip_serializing_if = "is_true")]
    pub enabled: bool,
}

impl From<EffectConfig> for MicEffect {
    fn from(effect: EffectConfig) -> Self {
        MicEffect {
            effect,
            enabled: true,
        }
    }
}

// Not derived with `flatten`: that would let misspelled settings through.
impl<'de> Deserialize<'de> for MicEffect {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        use serde::de::Error;
        let mut table = toml::Table::deserialize(deserializer)?;
        let enabled = match table.remove("enabled") {
            None => true,
            Some(toml::Value::Boolean(b)) => b,
            Some(_) => return Err(D::Error::custom("enabled is true or false")),
        };
        let effect =
            EffectConfig::deserialize(toml::Value::Table(table)).map_err(D::Error::custom)?;
        Ok(MicEffect { effect, enabled })
    }
}

/// An effect of a microphone's chain, as [`Config::effects`] lists it.
#[derive(Clone, Debug, PartialEq)]
pub struct Entry {
    pub effect: EffectConfig,
    pub enabled: bool,
    /// The preset it comes from; `None`: the microphone's own.
    pub preset: Option<String>,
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
}

impl Config {
    /// Read config text, rejecting typos, unknown presets, out-of-range values
    /// and a microphone listed twice.
    pub fn parse(text: &str) -> Result<Self> {
        let config: Config = toml::from_str(text)?;
        for (i, p) in config.presets.iter().enumerate() {
            check_name(&p.name)?;
            if config.presets[..i]
                .iter()
                .any(|o| o.name.eq_ignore_ascii_case(&p.name))
            {
                bail!("preset \"{}\" is there twice", p.name);
            }
            for e in &p.effects {
                e.validate().with_context(|| format!("preset {}", p.name))?;
            }
        }
        for (i, m) in config.mics.iter().enumerate() {
            if config.mics[..i]
                .iter()
                .any(|o| o.id.eq_ignore_ascii_case(&m.id))
            {
                bail!("microphone {} is listed twice", m.id);
            }
            for e in &m.effects {
                e.effect
                    .validate()
                    .with_context(|| format!("microphone {}", m.id))?;
            }
            if let Some(key) = &m.preset
                && config.find_preset(key).is_none()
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
            "# openwave-fx: effects per microphone. See `owfx mics` for ids.\n\n{}",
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

    /// The preset `key` names, built in or saved (case ignored), with the key
    /// as it is written.
    pub fn find_preset(&self, key: &str) -> Option<(String, Preset)> {
        let key_is = |k: &str| k.eq_ignore_ascii_case(key);
        presets()
            .into_iter()
            .find(|(k, _)| key_is(k))
            .map(|(k, p)| (k.to_string(), p))
            .or_else(|| {
                let p = self.presets.iter().find(|p| key_is(&p.name))?;
                Some((p.name.clone(), p.clone()))
            })
    }

    /// Use a preset on a microphone, or none with `None`. A built-in one goes
    /// before the microphone's own effects; a saved one is a whole chain, and
    /// takes their place. Returns the effects it replaced.
    pub fn set_preset(
        &mut self,
        id: &str,
        name: Option<&str>,
        key: Option<&str>,
    ) -> Result<Vec<MicEffect>> {
        let found = match key {
            Some(k) => Some(
                self.find_preset(k)
                    .with_context(|| format!("unknown preset \"{k}\""))?
                    .0,
            ),
            None => None,
        };
        let saved = found.as_deref().is_some_and(|k| preset(k).is_none());
        let m = self.mic_mut(id, name);
        m.preset = found;
        m.enabled = true;
        Ok(if saved {
            std::mem::take(&mut m.effects)
        } else {
            Vec::new()
        })
    }

    /// A microphone's whole chain, in order: its preset's effects, then its
    /// own, on or off. Empty without an entry.
    pub fn effects(&self, id: &str) -> Result<Vec<Entry>> {
        let Some(m) = self.mic(id) else {
            return Ok(Vec::new());
        };
        let mut out = Vec::new();
        if let Some(key) = &m.preset {
            let (key, p) = self
                .find_preset(key)
                .with_context(|| format!("unknown preset \"{key}\""))?;
            out.extend(p.effects.into_iter().map(|effect| Entry {
                effect,
                enabled: true,
                preset: Some(key.clone()),
            }));
        }
        out.extend(m.effects.iter().map(|e| Entry {
            effect: e.effect.clone(),
            enabled: e.enabled,
            preset: None,
        }));
        Ok(out)
    }

    /// The effects to run for a microphone: those of [`Config::effects`] that
    /// are on; none if it is turned off.
    pub fn chain(&self, id: &str) -> Result<Vec<EffectConfig>> {
        if !self.mic(id).is_some_and(|m| m.enabled) {
            return Ok(Vec::new());
        }
        Ok(self
            .effects(id)?
            .into_iter()
            .filter(|e| e.enabled)
            .map(|e| e.effect)
            .collect())
    }

    /// Turns a microphone's preset into effects of its own, which can then be
    /// changed one by one. The chain stays as it was.
    pub fn detach_preset(&mut self, id: &str) -> Result<()> {
        let all = self.effects(id)?;
        if let Some(m) = self.mics.iter_mut().find(|m| m.id.eq_ignore_ascii_case(id))
            && m.preset.take().is_some()
        {
            m.effects = all
                .into_iter()
                .map(|e| MicEffect {
                    effect: e.effect,
                    enabled: e.enabled,
                })
                .collect();
        }
        Ok(())
    }

    /// Switches one effect of a microphone's chain on or off, by its place in
    /// [`Config::effects`]. A preset's effect cannot be changed where it is,
    /// so switching one off detaches the preset first ([`true`] then).
    pub fn set_effect_enabled(&mut self, id: &str, index: usize, enabled: bool) -> Result<bool> {
        let all = self.effects(id)?;
        let Some(entry) = all.get(index) else {
            bail!("there is no effect {}", index + 1);
        };
        if entry.enabled == enabled {
            return Ok(false);
        }
        let detach = entry.preset.is_some();
        if detach {
            self.detach_preset(id)?;
        }
        let from_preset = all.iter().filter(|e| e.preset.is_some()).count();
        let own = if detach { index } else { index - from_preset };
        self.mic_mut(id, None).effects[own].enabled = enabled;
        Ok(detach)
    }

    /// Saves what a microphone runs now (its effects that are on) as a preset
    /// called `name`, in place of a saved one of that name. Returns whether
    /// there was one.
    pub fn save_preset(&mut self, id: &str, name: &str) -> Result<bool> {
        let name = name.trim();
        check_name(name)?;
        let effects: Vec<EffectConfig> = self
            .effects(id)?
            .into_iter()
            .filter(|e| e.enabled)
            .map(|e| e.effect)
            .collect();
        if effects.is_empty() {
            bail!("the microphone has no effects on to save");
        }
        let new = Preset {
            name: name.to_string(),
            description: String::new(),
            effects,
        };
        let old = self
            .presets
            .iter()
            .position(|p| p.name.eq_ignore_ascii_case(name));
        match old {
            Some(i) => self.presets[i] = new,
            None => self.presets.push(new),
        }
        // Saved over the preset this microphone uses: its own effects that
        // are on are in the preset now, and would otherwise run twice.
        let m = self.mic_mut(id, None);
        if m.preset
            .as_deref()
            .is_some_and(|p| p.eq_ignore_ascii_case(name))
        {
            m.effects.retain(|e| !e.enabled);
        }
        Ok(old.is_some())
    }

    /// Deletes a saved preset, unless a microphone uses it.
    pub fn delete_preset(&mut self, name: &str) -> Result<()> {
        let Some(i) = self
            .presets
            .iter()
            .position(|p| p.name.eq_ignore_ascii_case(name))
        else {
            bail!("there is no saved preset \"{name}\"");
        };
        let users: Vec<&str> = self
            .mics
            .iter()
            .filter(|m| {
                m.preset
                    .as_deref()
                    .is_some_and(|p| p.eq_ignore_ascii_case(name))
            })
            .map(|m| m.name.as_deref().unwrap_or(&m.id))
            .collect();
        if !users.is_empty() {
            bail!(
                "\"{name}\" is in use by {}; give it another preset first",
                users.join(", ")
            );
        }
        self.presets.remove(i);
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

/// A saved preset's name: something to type, and not a built-in one's.
fn check_name(name: &str) -> Result<()> {
    if name.trim().is_empty() || name.trim() != name || name.chars().any(char::is_control) {
        bail!("\"{name}\" is not a name for a preset");
    }
    if presets().iter().any(|(k, _)| k.eq_ignore_ascii_case(name)) {
        bail!("\"{name}\" is a built-in preset; choose another name");
    }
    Ok(())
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
            "[[mic]]\nid = \"{ID}\"\nname = \"Microphone (USB Audio Device)\"\npreset = \"broadcast\"\n\n\
             [[mic.effect]]\ntype = \"gain\"\ngain = 2\n"
        );
        let c = Config::parse(&text).unwrap();
        let m = c.mic(&ID.to_uppercase()).unwrap();
        assert!(m.enabled);
        let chain = c.chain(ID).unwrap();
        let broadcast = preset("broadcast").unwrap().effects;
        assert_eq!(chain.len(), broadcast.len() + 1);
        assert_eq!(chain.last(), Some(&EffectConfig::Gain { gain: 2.0 }));
    }

    #[test]
    fn disabled_runs_nothing() {
        let text = format!("[[mic]]\nid = \"{ID}\"\nenabled = false\npreset = \"clean\"\n");
        assert!(Config::parse(&text).unwrap().chain(ID).unwrap().is_empty());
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
            .push(EffectConfig::Gain { gain: -3.0 }.into());
        let text = toml::to_string_pretty(&c).unwrap();
        assert_eq!(Config::parse(&text).unwrap(), c);
        assert!(c.remove(&ID.to_uppercase()));
        assert!(c.mics.is_empty());
    }

    #[test]
    fn saves_and_loads() {
        let dir = std::env::temp_dir().join(format!("openwave-fx-test-{}", std::process::id()));
        let path = dir.join("config.toml");
        let _ = std::fs::remove_dir_all(&dir);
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
            .push(EffectConfig::Gain { gain: 3.0 }.into());
        assert_eq!(c.choice(id), Choice::Custom);
        c.set_preset(id, None, None).unwrap();
        assert_eq!(c.choice(id), Choice::Custom, "own effects alone");
    }

    fn names(entries: &[EffectConfig]) -> Vec<&'static str> {
        entries.iter().map(EffectConfig::name).collect()
    }

    #[test]
    fn an_effect_switched_off_is_kept_but_not_run() {
        let text = format!(
            "[[mic]]\nid = \"{ID}\"\n[[mic.effect]]\ntype = \"gain\"\ngain = 2\nenabled = false\n\
             [[mic.effect]]\ntype = \"vst3\"\npath = 'C:\\x.vst3'\n"
        );
        let c = Config::parse(&text).unwrap();
        assert_eq!(names(&c.chain(ID).unwrap()), ["vst3"]);
        assert_eq!(c.effects(ID).unwrap().len(), 2);
        let written = toml::to_string_pretty(&c).unwrap();
        assert_eq!(Config::parse(&written).unwrap(), c, "{written}");
        // Misspelled settings are still refused.
        for bad in ["gian = 2", "enabled = 1", "enabld = false"] {
            let text = format!("[[mic]]\nid = \"{ID}\"\n[[mic.effect]]\ntype = \"gain\"\n{bad}\n");
            assert!(Config::parse(&text).is_err(), "{bad}");
        }
    }

    #[test]
    fn switching_off_a_presets_effect_detaches_the_preset() {
        let mut c = Config::default();
        c.set_preset(ID, None, Some("clean")).unwrap();
        c.mic_mut(ID, None)
            .effects
            .push(EffectConfig::Gain { gain: 3.0 }.into());
        let whole = c.chain(ID).unwrap();
        // Its own effect: the preset stays.
        assert!(!c.set_effect_enabled(ID, 4, false).unwrap());
        assert_eq!(c.mic(ID).unwrap().preset.as_deref(), Some("clean"));
        assert_eq!(c.chain(ID).unwrap(), whole[..4]);
        assert!(!c.set_effect_enabled(ID, 4, true).unwrap());
        assert!(!c.set_effect_enabled(ID, 1, true).unwrap(), "already on");
        assert!(c.set_effect_enabled(ID, 1, false).unwrap());
        assert_eq!(c.mic(ID).unwrap().preset, None);
        assert_eq!(
            names(&c.chain(ID).unwrap()),
            ["high-pass", "compressor", "limiter", "gain"]
        );
        assert!(!c.set_effect_enabled(ID, 1, true).unwrap());
        assert_eq!(c.chain(ID).unwrap(), whole);
        assert!(c.set_effect_enabled(ID, 9, false).is_err());
    }

    #[test]
    fn saves_uses_and_deletes_presets() {
        let mut c = Config::default();
        assert!(c.save_preset(ID, "gaming").is_err(), "nothing to save");
        c.set_preset(ID, None, Some("robot")).unwrap();
        c.mic_mut(ID, None)
            .effects
            .push(EffectConfig::Gain { gain: 3.0 }.into());
        let sound = c.chain(ID).unwrap();
        for bad in ["", "  ", "Clean", "a\nb"] {
            assert!(c.save_preset(ID, bad).is_err(), "{bad:?}");
        }
        assert!(!c.save_preset(ID, "Gaming").unwrap());
        assert_eq!(c.chain(ID).unwrap(), sound, "saving changes nothing");
        // Using it takes the place of the microphone's own effects.
        assert_eq!(c.set_preset(ID, None, Some("gaming")).unwrap().len(), 1);
        assert_eq!(c.chain(ID).unwrap(), sound);
        assert_eq!(c.choice(ID), Choice::Preset("Gaming".into()));
        let written = toml::to_string_pretty(&c).unwrap();
        assert_eq!(Config::parse(&written).unwrap(), c, "{written}");
        // Saving over the preset in use does not run anything twice.
        c.mic_mut(ID, None)
            .effects
            .push(EffectConfig::Gain { gain: -3.0 }.into());
        let longer = c.chain(ID).unwrap();
        assert!(c.save_preset(ID, "gaming").unwrap());
        assert_eq!(c.chain(ID).unwrap(), longer);
        assert_eq!(c.presets.len(), 1);
        assert!(c.delete_preset("gaming").is_err(), "in use");
        c.set_preset(ID, None, Some("clean")).unwrap();
        c.delete_preset("GAMING").unwrap();
        assert!(c.presets.is_empty());
        assert!(c.delete_preset("gaming").is_err());
    }
}
