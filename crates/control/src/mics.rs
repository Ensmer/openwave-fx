//! The microphones (capture endpoints) Windows knows, with the endpoint IDs the
//! config file uses. Read only.

use anyhow::Result;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Mic {
    /// Windows endpoint ID, e.g. `{0.0.1.00000000}.{9fe3d5ee-...}`.
    pub id: String,
    /// The name Windows shows, e.g. "Microphone (USB Audio Device)".
    pub name: String,
    pub state: MicState,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MicState {
    Active,
    /// Turned off in Windows' sound settings.
    Disabled,
    /// A jack-based input with nothing plugged in.
    Unplugged,
}

impl std::fmt::Display for MicState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            MicState::Active => "active",
            MicState::Disabled => "disabled",
            MicState::Unplugged => "unplugged",
        })
    }
}

/// Every capture endpoint that is active, disabled or unplugged (not ones whose
/// device is gone), active ones first, then by name.
pub fn list_mics() -> Result<Vec<Mic>> {
    let mut mics = imp::list()?;
    mics.sort_by(|a, b| {
        (a.state != MicState::Active, &a.name).cmp(&(b.state != MicState::Active, &b.name))
    });
    Ok(mics)
}

#[cfg(windows)]
mod imp {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;

    use anyhow::{Context, Result};
    use windows::Win32::Devices::DeviceAndDriverInstallation::{
        CM_Get_DevNode_PropertyW, CM_LOCATE_DEVNODE_PHANTOM, CM_Locate_DevNodeW, CR_SUCCESS,
    };
    use windows::Win32::Devices::Properties::{DEVPKEY_Device_FriendlyName, DEVPROPTYPE};
    use windows::Win32::Media::Audio::{
        DEVICE_STATE, DEVICE_STATE_ACTIVE, DEVICE_STATE_DISABLED, DEVICE_STATE_UNPLUGGED,
        IMMDeviceEnumerator, MMDeviceEnumerator, eCapture,
    };
    use windows::Win32::System::Com::{
        CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree,
    };
    use windows::core::PCWSTR;

    use super::{Mic, MicState};

    pub fn list() -> Result<Vec<Mic>> {
        // Fails harmlessly if this thread already chose another COM model.
        let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        let enumerator: IMMDeviceEnumerator =
            unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }
                .context("opening Windows' audio device list")?;
        let mask = DEVICE_STATE(
            DEVICE_STATE_ACTIVE.0 | DEVICE_STATE_DISABLED.0 | DEVICE_STATE_UNPLUGGED.0,
        );
        let collection = unsafe { enumerator.EnumAudioEndpoints(eCapture, mask) }
            .context("listing microphones")?;
        let mut out = Vec::new();
        for i in 0..unsafe { collection.GetCount() }? {
            let device = unsafe { collection.Item(i) }?;
            let id_ptr = unsafe { device.GetId() }?;
            let id = unsafe { id_ptr.to_string() };
            unsafe { CoTaskMemFree(Some(id_ptr.0 as *const _)) };
            let Ok(id) = id else { continue };
            let state = match unsafe { device.GetState() }? {
                DEVICE_STATE_ACTIVE => MicState::Active,
                DEVICE_STATE_DISABLED => MicState::Disabled,
                DEVICE_STATE_UNPLUGGED => MicState::Unplugged,
                _ => continue,
            };
            let name = friendly_name(&id).unwrap_or_else(|| id.clone());
            out.push(Mic { id, name, state });
        }
        Ok(out)
    }

    /// The endpoint's name from its device node (`SWD\MMDEVAPI\<id>`). Windows
    /// removes the node of a disabled endpoint but keeps its properties, so
    /// phantom nodes are looked up too.
    fn friendly_name(endpoint_id: &str) -> Option<String> {
        let wide: Vec<u16> = OsStr::new(&format!("SWD\\MMDEVAPI\\{endpoint_id}"))
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        let mut devinst = 0u32;
        let cr = unsafe {
            CM_Locate_DevNodeW(
                &mut devinst,
                PCWSTR(wide.as_ptr()),
                CM_LOCATE_DEVNODE_PHANTOM,
            )
        };
        if cr != CR_SUCCESS {
            return None;
        }
        let key = &DEVPKEY_Device_FriendlyName;
        let mut kind = DEVPROPTYPE::default();
        let mut size = 0u32;
        unsafe { CM_Get_DevNode_PropertyW(devinst, key, &mut kind, None, &mut size, 0) };
        if size == 0 {
            return None;
        }
        let mut buf = vec![0u8; size as usize];
        let cr = unsafe {
            CM_Get_DevNode_PropertyW(
                devinst,
                key,
                &mut kind,
                Some(buf.as_mut_ptr()),
                &mut size,
                0,
            )
        };
        if cr != CR_SUCCESS {
            return None;
        }
        let units: Vec<u16> = buf
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| u16::from_le_bytes(*c))
            .take_while(|&u| u != 0)
            .collect();
        Some(String::from_utf16_lossy(&units)).filter(|s| !s.is_empty())
    }
}

#[cfg(not(windows))]
mod imp {
    use anyhow::Result;

    use super::Mic;

    pub fn list() -> Result<Vec<Mic>> {
        Ok(Vec::new())
    }
}
