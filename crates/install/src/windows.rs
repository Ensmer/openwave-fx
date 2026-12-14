//! [`Registry`] on Windows' own registry (`HKEY_LOCAL_MACHINE`, 64-bit view),
//! and the bits of Windows the installer needs.

use std::io;
use std::process::Command;

use windows::Win32::Foundation::{
    ERROR_FILE_NOT_FOUND, ERROR_MORE_DATA, ERROR_NO_MORE_ITEMS, ERROR_SUCCESS, WIN32_ERROR,
};
use windows::Win32::System::Registry::{
    HKEY, HKEY_LOCAL_MACHINE, KEY_READ, KEY_SET_VALUE, KEY_WOW64_64KEY, REG_OPEN_CREATE_OPTIONS,
    REG_SAM_FLAGS, REG_VALUE_TYPE, RegCloseKey, RegCreateKeyExW, RegDeleteTreeW, RegDeleteValueW,
    RegEnumKeyExW, RegEnumValueW, RegOpenKeyExW, RegSetValueExW,
};
use windows::Win32::UI::Shell::IsUserAnAdmin;
use windows::core::{HSTRING, PCWSTR, PWSTR};

use crate::{Registry, Value};

fn check(e: WIN32_ERROR) -> io::Result<()> {
    if e == ERROR_SUCCESS {
        Ok(())
    } else {
        Err(io::Error::from_raw_os_error(e.0 as i32))
    }
}

/// An open key, closed on drop.
struct Key(HKEY);

impl Drop for Key {
    fn drop(&mut self) {
        let _ = unsafe { RegCloseKey(self.0) };
    }
}

impl Key {
    /// `None` if the key doesn't exist.
    fn open(path: &str, access: REG_SAM_FLAGS) -> io::Result<Option<Self>> {
        let mut key = HKEY::default();
        let e = unsafe {
            RegOpenKeyExW(
                HKEY_LOCAL_MACHINE,
                &HSTRING::from(path),
                None,
                access | KEY_WOW64_64KEY,
                &mut key,
            )
        };
        if e == ERROR_FILE_NOT_FOUND {
            return Ok(None);
        }
        check(e)?;
        Ok(Some(Self(key)))
    }

    fn create(path: &str) -> io::Result<Self> {
        let mut key = HKEY::default();
        check(unsafe {
            RegCreateKeyExW(
                HKEY_LOCAL_MACHINE,
                &HSTRING::from(path),
                None,
                PCWSTR::null(),
                REG_OPEN_CREATE_OPTIONS(0),
                KEY_SET_VALUE | KEY_WOW64_64KEY,
                None,
                &mut key,
                None,
            )
        })?;
        Ok(Self(key))
    }
}

/// `HKEY_LOCAL_MACHINE`. Reading works for anyone; changes need an
/// administrator.
#[derive(Default)]
pub struct WinRegistry;

impl Registry for WinRegistry {
    fn values(&self, key: &str) -> io::Result<Option<Vec<(String, Value)>>> {
        let Some(k) = Key::open(key, KEY_READ)? else {
            return Ok(None);
        };
        let mut out = Vec::new();
        let mut name = vec![0u16; 512];
        let mut data = vec![0u8; 1024];
        let mut index = 0;
        loop {
            let mut name_len = name.len() as u32;
            let mut data_len = data.len() as u32;
            let mut kind = 0u32;
            let e = unsafe {
                RegEnumValueW(
                    k.0,
                    index,
                    Some(PWSTR(name.as_mut_ptr())),
                    &mut name_len,
                    None,
                    Some(&mut kind),
                    Some(data.as_mut_ptr()),
                    Some(&mut data_len),
                )
            };
            if e == ERROR_NO_MORE_ITEMS {
                break;
            }
            if e == ERROR_MORE_DATA {
                // Grow and read the same value again.
                name.resize(name.len() * 2, 0);
                data.resize((data_len as usize).max(data.len() * 2), 0);
                continue;
            }
            check(e)?;
            out.push((
                String::from_utf16_lossy(&name[..name_len as usize]),
                Value {
                    kind,
                    data: data[..data_len as usize].to_vec(),
                },
            ));
            index += 1;
        }
        Ok(Some(out))
    }

    fn subkeys(&self, key: &str) -> io::Result<Vec<String>> {
        let Some(k) = Key::open(key, KEY_READ)? else {
            return Ok(Vec::new());
        };
        let mut out = Vec::new();
        let mut name = [0u16; 256];
        for index in 0.. {
            let mut len = name.len() as u32;
            let e = unsafe {
                RegEnumKeyExW(
                    k.0,
                    index,
                    Some(PWSTR(name.as_mut_ptr())),
                    &mut len,
                    None,
                    None,
                    None,
                    None,
                )
            };
            if e == ERROR_NO_MORE_ITEMS {
                break;
            }
            check(e)?;
            out.push(String::from_utf16_lossy(&name[..len as usize]));
        }
        Ok(out)
    }

    fn set(&mut self, key: &str, name: &str, value: &Value, create: bool) -> io::Result<()> {
        let k = if create {
            Key::create(key)?
        } else {
            Key::open(key, KEY_SET_VALUE)?.ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::NotFound,
                    format!("HKLM\\{key} doesn't exist"),
                )
            })?
        };
        check(unsafe {
            RegSetValueExW(
                k.0,
                &HSTRING::from(name),
                None,
                REG_VALUE_TYPE(value.kind),
                Some(&value.data),
            )
        })
    }

    fn delete(&mut self, key: &str, name: &str) -> io::Result<()> {
        let Some(k) = Key::open(key, KEY_SET_VALUE)? else {
            return Ok(());
        };
        let e = unsafe { RegDeleteValueW(k.0, &HSTRING::from(name)) };
        if e == ERROR_FILE_NOT_FOUND {
            return Ok(());
        }
        check(e)
    }

    fn delete_key(&mut self, key: &str) -> io::Result<()> {
        // RegDeleteTreeW needs the parent open with delete rights; the
        // 64-bit view is the default for a 64-bit process.
        let (parent, leaf) = key.rsplit_once('\\').unwrap_or(("", key));
        let Some(p) = Key::open(parent, KEY_READ | KEY_SET_VALUE | REG_SAM_FLAGS(0x10000))? else {
            return Ok(());
        };
        let e = unsafe { RegDeleteTreeW(p.0, &HSTRING::from(leaf)) };
        if e == ERROR_FILE_NOT_FOUND {
            return Ok(());
        }
        check(e)
    }
}

/// Whether this process runs as an administrator (elevated).
pub fn is_admin() -> bool {
    unsafe { IsUserAnAdmin() }.as_bool()
}

/// Restarts Windows Audio and Windows Audio Endpoint Builder, so microphones
/// pick up changed effects: the endpoint builder reads each endpoint's
/// `FxProperties` once and keeps them, so restarting Windows Audio alone
/// is not enough. Every app's sound stops for a moment.
pub fn restart_audio() -> io::Result<()> {
    // Stopping the endpoint builder stops Windows Audio (which depends on it)
    // too; starting Windows Audio starts the endpoint builder first.
    let _ = Command::new("net")
        .args(["stop", "AudioEndpointBuilder", "/y"])
        .status()?;
    let status = Command::new("net").args(["start", "Audiosrv"]).status()?;
    if !status.success() {
        return Err(io::Error::other("net start Audiosrv failed"));
    }
    Ok(())
}

/// Lets every user (`BUILTIN\Users`) read and write `path`, without the
/// right to delete it or to change its permissions.
pub fn let_users_edit(path: &std::path::Path) -> io::Result<()> {
    let system = std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into());
    let icacls = std::path::Path::new(&system)
        .join("System32")
        .join("icacls.exe");
    let out = Command::new(icacls)
        .arg(path)
        .args(["/grant", "*S-1-5-32-545:(R,W)"])
        .output()?;
    if !out.status.success() {
        return Err(io::Error::other(format!(
            "icacls: {}",
            String::from_utf8_lossy(&out.stdout).trim()
        )));
    }
    Ok(())
}
