//! Adds the openwave-fx audio filter to a microphone and removes it again.
//!
//! Three parts, all under `HKEY_LOCAL_MACHINE` (administrators only):
//!
//! - the filter's COM class (`SOFTWARE\Classes\CLSID\{...}`), pointing at the
//!   DLL copied to `%ProgramFiles%\openwave-fx`;
//! - its registration with the audio engine
//!   (`SOFTWARE\Classes\AudioEngine\AudioProcessingObjects\{...}`);
//! - the microphone's own effect settings (`FxProperties` under its endpoint
//!   in `MMDevices\Audio\Capture`), where the filter becomes the stream effect.
//!
//! The microphone's settings are saved before the first change, and
//! uninstalling puts back exactly what was there. A microphone whose driver
//! has its own stream effect is left alone unless replacing it is asked for.
//!
//! Everything is planned first ([`Action`]s, printable for a dry run) and
//! then applied, against any [`Registry`]: Windows' own on Windows, an
//! in-memory one in tests.

use std::collections::BTreeMap;
use std::fmt;
use std::io;
use std::path::{Path, PathBuf};

use openwave_fx_apo::{CLSID_TEXT, COPYRIGHT, FLAGS, INTERFACE_TEXT, NAME, VERSION};
use serde::{Deserialize, Serialize};

#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub use windows::{WinRegistry, is_admin, restart_audio};

pub const CLASS_KEY: &str = r"SOFTWARE\Classes\CLSID";
pub const APO_KEY: &str = r"SOFTWARE\Classes\AudioEngine\AudioProcessingObjects";
pub const CAPTURE_KEY: &str = r"SOFTWARE\Microsoft\Windows\CurrentVersion\MMDevices\Audio\Capture";

/// `PKEY_FX_PreMixEffectClsid`: the stream effect, as Windows 7 named it.
pub const PREMIX: &str = "{d04e05a6-594b-4fb6-a80d-01af5eed7d1d},1";
/// `PKEY_FX_StreamEffectClsid`: the stream effect (Windows 8.1 on).
pub const STREAM: &str = "{d04e05a6-594b-4fb6-a80d-01af5eed7d1d},5";
/// `PKEY_CompositeFX_StreamEffectClsid`: a list of stream effects.
pub const COMPOSITE_STREAM: &str = "{d04e05a6-594b-4fb6-a80d-01af5eed7d1d},13";
/// `PKEY_SFX_ProcessingModes_Supported_For_Streaming`.
pub const STREAM_MODES: &str = "{d3993a3f-99c2-4402-b5ec-a92a0367664b},5";
/// `AUDIO_SIGNALPROCESSINGMODE_DEFAULT`: the mode ordinary apps record in.
pub const DEFAULT_MODE: &str = "{C18E2F7E-933D-4965-B7D1-1EEF228D2AF3}";
/// `PKEY_AudioEndpoint_Disable_SysFx`, under `Properties`: the "Audio
/// enhancements" switch in Sound settings, off when non-zero.
pub const DISABLE_SYSFX: &str = "{1da5d803-d492-4edd-8c23-e0c0ffee7f0e},5";

/// The microphone values the installer writes; the backup holds their
/// originals.
pub const MANAGED: [&str; 4] = [PREMIX, STREAM, COMPOSITE_STREAM, STREAM_MODES];

/// What a new config file starts with.
pub const CONFIG_HEADER: &str =
    "# openwave-fx: effects per microphone. See `fxtool mics` for ids.\n";

/// The DLL's file name, next to `fxtool.exe` and once installed.
pub const DLL_NAME: &str = "openwave_fx_apo.dll";

const REG_SZ: u32 = 1;
const REG_EXPAND_SZ: u32 = 2;
const REG_DWORD: u32 = 4;
const REG_MULTI_SZ: u32 = 7;

/// A registry value as stored: its type and raw bytes, so any value can be
/// saved and put back exactly.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Value {
    pub kind: u32,
    #[serde(with = "hex")]
    pub data: Vec<u8>,
}

fn utf16_bytes(s: &str) -> impl Iterator<Item = u8> + '_ {
    s.encode_utf16().flat_map(u16::to_le_bytes)
}

impl Value {
    pub fn sz(s: &str) -> Self {
        Self {
            kind: REG_SZ,
            data: utf16_bytes(s).chain([0, 0]).collect(),
        }
    }

    pub fn multi_sz(items: &[&str]) -> Self {
        let mut data: Vec<u8> = items
            .iter()
            .flat_map(|s| utf16_bytes(s).chain([0, 0]))
            .collect();
        data.extend([0, 0]);
        Self {
            kind: REG_MULTI_SZ,
            data,
        }
    }

    pub fn dword(n: u32) -> Self {
        Self {
            kind: REG_DWORD,
            data: n.to_le_bytes().to_vec(),
        }
    }

    /// The strings in a string or string-list value.
    pub fn strings(&self) -> Vec<String> {
        if ![REG_SZ, REG_EXPAND_SZ, REG_MULTI_SZ].contains(&self.kind) {
            return Vec::new();
        }
        let wide: Vec<u16> = self
            .data
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| u16::from_le_bytes(*c))
            .collect();
        let mut out: Vec<String> = wide
            .split(|&c| c == 0)
            .map(String::from_utf16_lossy)
            .collect();
        while out.last().is_some_and(String::is_empty) {
            out.pop();
        }
        if self.kind != REG_MULTI_SZ {
            out.truncate(1);
        }
        out
    }

    pub fn as_dword(&self) -> Option<u32> {
        (self.kind == REG_DWORD && self.data.len() == 4)
            .then(|| u32::from_le_bytes([self.data[0], self.data[1], self.data[2], self.data[3]]))
    }

    /// Whether this value names `clsid` (alone or in a list).
    pub fn names(&self, clsid: &str) -> bool {
        self.strings().iter().any(|s| s.eq_ignore_ascii_case(clsid))
    }
}

impl fmt::Display for Value {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self.kind {
            REG_SZ | REG_EXPAND_SZ => {
                write!(f, "\"{}\"", self.strings().first().map_or("", |s| s))
            }
            REG_MULTI_SZ => {
                let items: Vec<String> =
                    self.strings().iter().map(|s| format!("\"{s}\"")).collect();
                write!(f, "[{}]", items.join(", "))
            }
            REG_DWORD => write!(f, "{}", self.as_dword().unwrap_or_default()),
            k => write!(f, "type {k}, {} bytes", self.data.len()),
        }
    }
}

mod hex {
    use serde::{Deserialize, Deserializer, Serializer, de::Error};

    pub fn serialize<S: Serializer>(data: &[u8], s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&data.iter().map(|b| format!("{b:02x}")).collect::<String>())
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<u8>, D::Error> {
        let text = String::deserialize(d)?;
        if !text.len().is_multiple_of(2) {
            return Err(D::Error::custom("odd number of hex digits"));
        }
        (0..text.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&text[i..i + 2], 16).map_err(D::Error::custom))
            .collect()
    }
}

/// The part of `HKEY_LOCAL_MACHINE` the installer uses. Value names compare
/// without regard to case, as in Windows.
pub trait Registry {
    /// A key's values; `None` if the key doesn't exist.
    fn values(&self, key: &str) -> io::Result<Option<Vec<(String, Value)>>>;
    /// A key's subkeys (none if it doesn't exist).
    fn subkeys(&self, key: &str) -> io::Result<Vec<String>>;
    /// Sets a value; the key must exist unless `create` says to make it.
    fn set(&mut self, key: &str, name: &str, value: &Value, create: bool) -> io::Result<()>;
    /// Deletes a value; fine if it isn't there.
    fn delete(&mut self, key: &str, name: &str) -> io::Result<()>;
    /// Deletes a key and its subkeys; fine if it isn't there.
    fn delete_key(&mut self, key: &str) -> io::Result<()>;

    fn value(&self, key: &str, name: &str) -> io::Result<Option<Value>> {
        Ok(self.values(key)?.and_then(|vs| {
            vs.into_iter()
                .find(|(n, _)| n.eq_ignore_ascii_case(name))
                .map(|(_, v)| v)
        }))
    }
}

/// One change; `Display` is what a dry run prints.
#[derive(Clone, Debug, PartialEq)]
pub enum Action {
    Set {
        key: String,
        name: String,
        value: Value,
        create: bool,
    },
    Delete {
        key: String,
        name: String,
    },
    DeleteKey(String),
    CopyFile {
        from: PathBuf,
        to: PathBuf,
    },
    RemoveFile(PathBuf),
    WriteFile {
        path: PathBuf,
        text: String,
    },
    /// Creates the file with `text` if it is missing, and lets every user
    /// read and write it (not delete it, nor touch the folder).
    ShareFile {
        path: PathBuf,
        text: String,
    },
}

impl fmt::Display for Action {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        let show = |name: &str| {
            if name.is_empty() {
                "(default)".to_string()
            } else {
                name.to_string()
            }
        };
        match self {
            Action::Set {
                key, name, value, ..
            } => write!(f, "set    HKLM\\{key}\n         {} = {value}", show(name)),
            Action::Delete { key, name } => {
                write!(f, "delete HKLM\\{key}\n         {}", show(name))
            }
            Action::DeleteKey(key) => write!(f, "delete HKLM\\{key}"),
            Action::CopyFile { from, to } => {
                write!(f, "copy   {}\n    to   {}", from.display(), to.display())
            }
            Action::RemoveFile(p) => write!(f, "remove {}", p.display()),
            Action::WriteFile { path, .. } => write!(f, "write  {}", path.display()),
            Action::ShareFile { path, .. } => {
                write!(f, "share  {} (any user may edit it)", path.display())
            }
        }
    }
}

/// What a microphone's endpoint looks like to the installer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MicFx {
    /// The filter is its stream effect.
    Installed,
    /// No stream effect: the filter can go there.
    Free,
    /// The driver's own stream effects, by CLSID.
    Taken(Vec<String>),
    /// Windows keeps no effect settings for it (no `FxProperties` key).
    NoSettings,
}

/// The endpoint GUID from a full endpoint ID (`{0.0.1.00000000}.{guid}`).
pub fn endpoint_guid(id: &str) -> &str {
    id.rsplit_once('.').map_or(id, |(_, g)| g)
}

pub fn fx_key(id: &str) -> String {
    format!(r"{CAPTURE_KEY}\{}\FxProperties", endpoint_guid(id))
}

fn props_key(id: &str) -> String {
    format!(r"{CAPTURE_KEY}\{}\Properties", endpoint_guid(id))
}

/// The microphone's stream effect.
pub fn mic_fx(reg: &dyn Registry, id: &str) -> io::Result<MicFx> {
    let Some(values) = reg.values(&fx_key(id))? else {
        return Ok(MicFx::NoSettings);
    };
    let mut others: Vec<String> = Vec::new();
    let mut ours = false;
    for (name, value) in &values {
        if ![PREMIX, STREAM, COMPOSITE_STREAM]
            .iter()
            .any(|n| n.eq_ignore_ascii_case(name))
        {
            continue;
        }
        for clsid in value.strings() {
            if clsid.eq_ignore_ascii_case(CLSID_TEXT) {
                ours = true;
            } else if !clsid.is_empty()
                && clsid != "{00000000-0000-0000-0000-000000000000}"
                && !others.iter().any(|o| o.eq_ignore_ascii_case(&clsid))
            {
                others.push(clsid);
            }
        }
    }
    Ok(if ours {
        MicFx::Installed
    } else if others.is_empty() {
        MicFx::Free
    } else {
        MicFx::Taken(others)
    })
}

/// Whether "Audio enhancements" is off for the microphone (effects don't run).
pub fn enhancements_off(reg: &dyn Registry, id: &str) -> io::Result<bool> {
    Ok(reg
        .value(&props_key(id), DISABLE_SYSFX)?
        .is_some_and(|v| v.data.iter().any(|&b| b != 0)))
}

/// The name an effect CLSID is registered under, for messages.
pub fn effect_name(reg: &dyn Registry, clsid: &str) -> String {
    reg.value(&format!(r"{APO_KEY}\{clsid}"), "FriendlyName")
        .ok()
        .flatten()
        .and_then(|v| v.strings().into_iter().next())
        .unwrap_or_else(|| clsid.to_string())
}

/// A microphone's values before the filter was added.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Backup {
    pub endpoint: String,
    /// The [`MANAGED`] values that existed, by name.
    pub values: BTreeMap<String, Value>,
}

impl Backup {
    pub fn path(dir: &Path, id: &str) -> PathBuf {
        dir.join(format!("{}.toml", endpoint_guid(id).to_ascii_lowercase()))
    }

    pub fn load(path: &Path) -> io::Result<Option<Self>> {
        match std::fs::read_to_string(path) {
            Ok(text) => toml::from_str(&text)
                .map(Some)
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e)),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    }

    pub fn to_text(&self) -> String {
        format!(
            "# openwave-fx: this microphone's effect settings before the filter was added.\n\
             # `fxtool uninstall` puts them back.\n\n{}",
            toml::to_string_pretty(self).expect("backup serializes")
        )
    }
}

/// Where the installer keeps things.
#[derive(Clone, Debug)]
pub struct Paths {
    /// The DLL to install (next to `fxtool.exe`).
    pub source_dll: Option<PathBuf>,
    /// Where it goes: `%ProgramFiles%\openwave-fx\openwave_fx_apo.dll`.
    pub dll: PathBuf,
    /// Backups of microphone settings: `%ProgramData%\openwave-fx\backup`.
    pub backups: PathBuf,
    /// The effects config, which the filter reads and any user may edit:
    /// `%ProgramData%\openwave-fx\config.toml`. Its folder stays
    /// administrators' (the backups are written back to the registry).
    pub config: PathBuf,
}

impl Paths {
    /// The standard places: the DLL in `%ProgramFiles%\openwave-fx`, backups
    /// in `%ProgramData%\openwave-fx\backup`. `source_dll` is the DLL to
    /// install, if there is one to hand.
    pub fn system(source_dll: Option<PathBuf>) -> Self {
        let dir = |var: &str, fallback: &str| {
            std::env::var_os(var).map_or_else(|| PathBuf::from(fallback), PathBuf::from)
        };
        Paths {
            source_dll,
            dll: dir("ProgramW6432", r"C:\Program Files")
                .join("openwave-fx")
                .join(DLL_NAME),
            backups: dir("ProgramData", r"C:\ProgramData")
                .join("openwave-fx")
                .join("backup"),
            config: dir("ProgramData", r"C:\ProgramData")
                .join("openwave-fx")
                .join("config.toml"),
        }
    }
}

/// The filter's COM class and audio-engine registration, minus what is
/// already in place.
pub fn plan_register(reg: &dyn Registry, paths: &Paths) -> io::Result<Vec<Action>> {
    let class = format!(r"{CLASS_KEY}\{CLSID_TEXT}");
    let server = format!(r"{class}\InprocServer32");
    let apo = format!(r"{APO_KEY}\{CLSID_TEXT}");
    let dll = paths.dll.display().to_string();
    let wanted: Vec<(&str, &str, Value)> = vec![
        (&class, "", Value::sz(NAME)),
        (&server, "", Value::sz(&dll)),
        (&server, "ThreadingModel", Value::sz("Both")),
        (&apo, "FriendlyName", Value::sz(NAME)),
        (&apo, "Copyright", Value::sz(COPYRIGHT)),
        (&apo, "MajorVersion", Value::dword(VERSION.0)),
        (&apo, "MinorVersion", Value::dword(VERSION.1)),
        (&apo, "Flags", Value::dword(FLAGS)),
        (&apo, "MinInputConnections", Value::dword(1)),
        (&apo, "MaxInputConnections", Value::dword(1)),
        (&apo, "MinOutputConnections", Value::dword(1)),
        (&apo, "MaxOutputConnections", Value::dword(1)),
        (&apo, "MaxInstances", Value::dword(u32::MAX)),
        (&apo, "NumAPOInterfaces", Value::dword(1)),
        (&apo, "APOInterface0", Value::sz(INTERFACE_TEXT)),
    ];
    let mut actions = Vec::new();
    if let Some(from) = &paths.source_dll
        && from != &paths.dll
    {
        actions.push(Action::CopyFile {
            from: from.clone(),
            to: paths.dll.clone(),
        });
    }
    for (key, name, value) in wanted {
        if reg.value(key, name)?.as_ref() != Some(&value) {
            actions.push(Action::Set {
                key: key.to_string(),
                name: name.to_string(),
                value,
                create: true,
            });
        }
    }
    Ok(actions)
}

/// Why the filter can't be added to a microphone.
#[derive(Debug, PartialEq)]
pub enum InstallError {
    /// The driver's own stream effects (by name); `replace` would remove them.
    Taken(Vec<String>),
    NoSettings,
}

impl fmt::Display for InstallError {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            InstallError::Taken(names) => write!(
                f,
                "the microphone's driver has its own effects ({}); --replace swaps them for \
                 openwave-fx, and uninstalling puts them back",
                names.join(", ")
            ),
            InstallError::NoSettings => write!(
                f,
                "Windows keeps no effect settings for this microphone, so the filter can't be \
                 added to it"
            ),
        }
    }
}

impl std::error::Error for InstallError {}

/// Adds the filter to the microphone `id` (with [`plan_register`]).
pub fn plan_install(
    reg: &dyn Registry,
    paths: &Paths,
    id: &str,
    replace: bool,
) -> anyhow::Result<Vec<Action>> {
    let mut actions = plan_register(reg, paths)?;
    let key = fx_key(id);
    match mic_fx(reg, id)? {
        MicFx::NoSettings => return Err(InstallError::NoSettings.into()),
        MicFx::Taken(others) if !replace => {
            let names = others.iter().map(|c| effect_name(reg, c)).collect();
            return Err(InstallError::Taken(names).into());
        }
        MicFx::Installed | MicFx::Free | MicFx::Taken(_) => {}
    }
    let backup_path = Backup::path(&paths.backups, id);
    // Keep the first backup: after that the values are partly ours.
    if Backup::load(&backup_path)?.is_none() {
        let mut values = BTreeMap::new();
        for name in MANAGED {
            if let Some(v) = reg.value(&key, name)? {
                values.insert(name.to_string(), v);
            }
        }
        let backup = Backup {
            endpoint: id.to_string(),
            values,
        };
        actions.push(Action::WriteFile {
            path: backup_path,
            text: backup.to_text(),
        });
    }
    let wanted = [
        (PREMIX, Value::sz(CLSID_TEXT)),
        (STREAM, Value::sz(CLSID_TEXT)),
        (STREAM_MODES, Value::multi_sz(&[DEFAULT_MODE])),
    ];
    for (name, value) in wanted {
        if reg.value(&key, name)?.as_ref() != Some(&value) {
            actions.push(Action::Set {
                key: key.clone(),
                name: name.to_string(),
                value,
                create: false,
            });
        }
    }
    // A list of stream effects would run the driver's ones too.
    if reg.value(&key, COMPOSITE_STREAM)?.is_some() {
        actions.push(Action::Delete {
            key: key.clone(),
            name: COMPOSITE_STREAM.into(),
        });
    }
    // So apps and `fxtool use` can change effects without an administrator.
    actions.push(Action::ShareFile {
        path: paths.config.clone(),
        text: CONFIG_HEADER.into(),
    });
    Ok(actions)
}

/// Removes the filter from the microphone `id`, putting back its saved
/// values. Nothing to do if it isn't there.
pub fn plan_uninstall(reg: &dyn Registry, paths: &Paths, id: &str) -> io::Result<Vec<Action>> {
    let key = fx_key(id);
    let backup_path = Backup::path(&paths.backups, id);
    let backup = Backup::load(&backup_path)?;
    let mut actions = Vec::new();
    if reg.values(&key)?.is_some() {
        match &backup {
            Some(b) => {
                for name in MANAGED {
                    let now = reg.value(&key, name)?;
                    let was = b
                        .values
                        .iter()
                        .find(|(n, _)| n.eq_ignore_ascii_case(name))
                        .map(|(_, v)| v);
                    match (was, now) {
                        (Some(was), now) if now.as_ref() != Some(was) => {
                            actions.push(Action::Set {
                                key: key.clone(),
                                name: name.into(),
                                value: was.clone(),
                                create: false,
                            })
                        }
                        (None, Some(_)) => actions.push(Action::Delete {
                            key: key.clone(),
                            name: name.into(),
                        }),
                        _ => {}
                    }
                }
            }
            // No backup: take out only what names the filter.
            None => {
                for name in [PREMIX, STREAM] {
                    if reg.value(&key, name)?.is_some_and(|v| v.names(CLSID_TEXT)) {
                        actions.push(Action::Delete {
                            key: key.clone(),
                            name: name.into(),
                        });
                    }
                }
            }
        }
    }
    if backup.is_some() {
        actions.push(Action::RemoveFile(backup_path));
    }
    Ok(actions)
}

/// Removes the COM class, the audio-engine registration and the DLL.
pub fn plan_unregister(reg: &dyn Registry, paths: &Paths) -> io::Result<Vec<Action>> {
    let mut actions = Vec::new();
    for key in [
        format!(r"{CLASS_KEY}\{CLSID_TEXT}"),
        format!(r"{APO_KEY}\{CLSID_TEXT}"),
    ] {
        if reg.values(&key)?.is_some() {
            actions.push(Action::DeleteKey(key));
        }
    }
    if paths.dll.exists() {
        actions.push(Action::RemoveFile(paths.dll.clone()));
    }
    Ok(actions)
}

/// Takes the filter off the microphone `id` (every microphone with `None`),
/// and out of Windows when no microphone is left with it. Also returns the
/// microphones that keep it.
pub fn plan_remove(
    reg: &dyn Registry,
    paths: &Paths,
    id: Option<&str>,
) -> io::Result<(Vec<Action>, Vec<String>)> {
    let installed = installed_mics(reg)?;
    let ids: Vec<String> = match id {
        Some(id) => vec![id.to_string()],
        None => installed.clone(),
    };
    let mut actions = Vec::new();
    for id in &ids {
        actions.extend(plan_uninstall(reg, paths, id)?);
    }
    let left: Vec<String> = installed
        .into_iter()
        .filter(|i| {
            !ids.iter()
                .any(|d| endpoint_guid(d).eq_ignore_ascii_case(endpoint_guid(i)))
        })
        .collect();
    if left.is_empty() {
        actions.extend(plan_unregister(reg, paths)?);
    }
    Ok((actions, left))
}

/// The capture endpoints (full IDs) that have the filter.
pub fn installed_mics(reg: &dyn Registry) -> io::Result<Vec<String>> {
    let mut out = Vec::new();
    for guid in reg.subkeys(CAPTURE_KEY)? {
        let id = format!("{{0.0.1.00000000}}.{guid}");
        if mic_fx(reg, &id)? == MicFx::Installed {
            out.push(id);
        }
    }
    Ok(out)
}

/// Carries out `actions` in order; stops at the first failure.
pub fn apply(reg: &mut dyn Registry, actions: &[Action]) -> anyhow::Result<()> {
    use anyhow::Context;
    for action in actions {
        let done = match action {
            Action::Set {
                key,
                name,
                value,
                create,
            } => reg.set(key, name, value, *create),
            Action::Delete { key, name } => reg.delete(key, name),
            Action::DeleteKey(key) => reg.delete_key(key),
            Action::CopyFile { from, to } => copy_dll(from, to),
            Action::RemoveFile(path) => match std::fs::remove_file(path) {
                Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
                r => r,
            },
            Action::WriteFile { path, text } => path
                .parent()
                .map_or(Ok(()), std::fs::create_dir_all)
                .and_then(|()| std::fs::write(path, text)),
            Action::ShareFile { path, text } => share_file(path, text),
        };
        done.with_context(|| action.to_string())?;
    }
    Ok(())
}

/// See [`Action::ShareFile`].
fn share_file(path: &Path, text: &str) -> io::Result<()> {
    if !path.exists() {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        std::fs::write(path, text)?;
    }
    #[cfg(windows)]
    windows::let_users_edit(path)?;
    Ok(())
}

/// Copies the DLL into place. If the old one is loaded (the audio engine
/// keeps it until it restarts), it is moved aside first: Windows lets a
/// loaded DLL be renamed, not replaced.
fn copy_dll(from: &Path, to: &Path) -> io::Result<()> {
    if let Some(dir) = to.parent() {
        std::fs::create_dir_all(dir)?;
    }
    match std::fs::copy(from, to) {
        Ok(_) => Ok(()),
        Err(_) if to.exists() => {
            let old = to.with_extension("dll.old");
            let _ = std::fs::remove_file(&old);
            std::fs::rename(to, &old)?;
            std::fs::copy(from, to).map(|_| ())
        }
        Err(e) => Err(e),
    }
}

/// An in-memory registry, for tests.
#[derive(Clone, Debug, Default)]
pub struct MemRegistry {
    /// Lower-cased key -> lower-cased value name -> (name, value).
    pub keys: BTreeMap<String, BTreeMap<String, (String, Value)>>,
}

impl MemRegistry {
    pub fn add_key(&mut self, key: &str) {
        self.keys.entry(key.to_ascii_lowercase()).or_default();
    }
}

impl Registry for MemRegistry {
    fn values(&self, key: &str) -> io::Result<Option<Vec<(String, Value)>>> {
        Ok(self
            .keys
            .get(&key.to_ascii_lowercase())
            .map(|vs| vs.values().cloned().collect()))
    }

    fn subkeys(&self, key: &str) -> io::Result<Vec<String>> {
        let prefix = format!("{}\\", key.to_ascii_lowercase());
        let mut out: Vec<String> = self
            .keys
            .keys()
            .filter_map(|k| k.strip_prefix(&prefix))
            .map(|rest| rest.split('\\').next().unwrap_or(rest).to_string())
            .collect();
        out.dedup();
        Ok(out)
    }

    fn set(&mut self, key: &str, name: &str, value: &Value, create: bool) -> io::Result<()> {
        let k = key.to_ascii_lowercase();
        if !create && !self.keys.contains_key(&k) {
            return Err(io::Error::new(io::ErrorKind::NotFound, key.to_string()));
        }
        self.keys
            .entry(k)
            .or_default()
            .insert(name.to_ascii_lowercase(), (name.to_string(), value.clone()));
        Ok(())
    }

    fn delete(&mut self, key: &str, name: &str) -> io::Result<()> {
        if let Some(vs) = self.keys.get_mut(&key.to_ascii_lowercase()) {
            vs.remove(&name.to_ascii_lowercase());
        }
        Ok(())
    }

    fn delete_key(&mut self, key: &str) -> io::Result<()> {
        let k = key.to_ascii_lowercase();
        let prefix = format!("{k}\\");
        self.keys
            .retain(|name, _| name != &k && !name.starts_with(&prefix));
        Ok(())
    }
}

#[cfg(test)]
mod tests;
