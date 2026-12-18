//! The microphones (capture endpoints) Windows knows, with the endpoint IDs the
//! config file uses. Read only.

use anyhow::Result;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Mic {
    /// The platform's stable device id, as the config file uses it: a Windows
    /// endpoint ID (`{0.0.1.00000000}.{9fe3d5ee-...}`), a macOS device UID, or
    /// a Linux PulseAudio/PipeWire source name.
    pub id: String,
    /// The name the operating system shows, e.g. "Microphone (USB Audio
    /// Device)". On Linux this is the source name itself (`id`).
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

/// Parse `pactl list sources short` output: tab-separated index, name,
/// driver, sample specification and state. Monitor sources (loopback of an
/// output) are not microphones and are left out. Compiled in tests on every
/// platform so the parser is exercised off Linux too.
#[cfg(any(target_os = "linux", test))]
fn parse_pactl_sources(output: &str) -> Vec<Mic> {
    output
        .lines()
        .filter_map(|line| {
            let mut cols = line.split('\t');
            let _index = cols.next()?;
            let name = cols.next()?.trim();
            if name.is_empty() || name.ends_with(".monitor") {
                return None;
            }
            let _driver = cols.next();
            let _spec = cols.next();
            let state = match cols.next().unwrap_or("") {
                "RUNNING" | "IDLE" | "SUSPENDED" => MicState::Active,
                _ => MicState::Disabled,
            };
            Some(Mic {
                id: name.to_string(),
                name: name.to_string(),
                state,
            })
        })
        .collect()
}

#[cfg(target_os = "linux")]
mod imp {
    use std::process::Command;

    use anyhow::{Context, Result, bail};

    use super::{Mic, parse_pactl_sources};

    pub fn list() -> Result<Vec<Mic>> {
        let output = Command::new("pactl")
            .args(["list", "sources", "short"])
            .output()
            .context("running `pactl list sources short` (is PipeWire/PulseAudio installed?)")?;
        if !output.status.success() {
            bail!(
                "pactl failed: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            );
        }
        Ok(parse_pactl_sources(&String::from_utf8_lossy(
            &output.stdout,
        )))
    }
}

#[cfg(target_os = "macos")]
mod imp {
    //! Real input devices through CoreAudio: every audio device with input
    //! streams, identified by its device UID (stable across reboots, unlike
    //! the AudioObjectID) and named by its device name. CoreAudio has no
    //! disabled/unplugged distinction like Windows endpoints, so listed
    //! devices are all `Active`.

    use std::ffi::{c_char, c_void};
    use std::ptr;

    use anyhow::Result;

    use super::{Mic, MicState};

    type AudioObjectID = u32;
    type OSStatus = i32;

    #[repr(C)]
    struct PropertyAddress {
        selector: u32,
        scope: u32,
        element: u32,
    }

    const ELEMENT_MAIN: u32 = 0;
    /// `kAudioObjectSystemObject`.
    const SYSTEM: AudioObjectID = 1;
    const ENCODING_UTF8: u32 = 0x0800_0100; // kCFStringEncodingUTF8

    const fn fourcc(s: &[u8; 4]) -> u32 {
        u32::from_be_bytes(*s)
    }

    const fn addr(selector: u32, scope: u32) -> PropertyAddress {
        PropertyAddress {
            selector,
            scope,
            element: ELEMENT_MAIN,
        }
    }

    #[link(name = "CoreAudio", kind = "framework")]
    unsafe extern "C" {
        fn AudioObjectGetPropertyDataSize(
            object: AudioObjectID,
            address: *const PropertyAddress,
            qualifier_size: u32,
            qualifier: *const c_void,
            out_size: *mut u32,
        ) -> OSStatus;
        fn AudioObjectGetPropertyData(
            object: AudioObjectID,
            address: *const PropertyAddress,
            qualifier_size: u32,
            qualifier: *const c_void,
            in_out_size: *mut u32,
            out_data: *mut c_void,
        ) -> OSStatus;
    }

    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        fn CFStringGetLength(text: *const c_void) -> isize;
        fn CFStringGetCString(
            text: *const c_void,
            buffer: *mut c_char,
            max_size: isize,
            encoding: u32,
        ) -> bool;
        fn CFRelease(text: *const c_void);
    }

    fn property(object: AudioObjectID, address: &PropertyAddress) -> Option<Vec<u8>> {
        let mut size: u32 = 0;
        let status = unsafe {
            AudioObjectGetPropertyDataSize(
                object,
                ptr::addr_of!(*address),
                0,
                ptr::null(),
                &mut size,
            )
        };
        if status != 0 || size == 0 {
            return None;
        }
        let mut buf = vec![0u8; size as usize];
        let status = unsafe {
            AudioObjectGetPropertyData(
                object,
                ptr::addr_of!(*address),
                0,
                ptr::null(),
                &mut size,
                buf.as_mut_ptr().cast::<c_void>(),
            )
        };
        if status != 0 {
            return None;
        }
        buf.truncate(size as usize);
        Some(buf)
    }

    fn ids(object: AudioObjectID, selector: u32, scope: u32) -> Vec<AudioObjectID> {
        property(object, &addr(selector, scope))
            .map(|b| {
                b.as_chunks::<4>()
                    .0
                    .iter()
                    .map(|c| u32::from_ne_bytes(*c))
                    .collect()
            })
            .unwrap_or_default()
    }

    /// A device property holding a `CFStringRef` (retained: released here).
    fn string_property(object: AudioObjectID, selector: u32) -> Option<String> {
        let data = property(object, &addr(selector, fourcc(b"glob")))?;
        if data.len() < size_of::<*const c_void>() {
            return None;
        }
        let text = unsafe { data.as_ptr().cast::<*const c_void>().read_unaligned() };
        if text.is_null() {
            return None;
        }
        let len = unsafe { CFStringGetLength(text) }.max(0) as usize;
        let mut buf = vec![0u8; len.saturating_mul(4) + 1];
        let ok = unsafe {
            CFStringGetCString(
                text,
                buf.as_mut_ptr().cast::<c_char>(),
                buf.len() as isize,
                ENCODING_UTF8,
            )
        };
        unsafe { CFRelease(text) };
        if !ok {
            return None;
        }
        Some(
            String::from_utf8_lossy(&buf)
                .trim_end_matches('\0')
                .to_string(),
        )
    }

    pub fn list() -> Result<Vec<Mic>> {
        // kAudioHardwarePropertyDevices on the system object.
        let devices = ids(SYSTEM, fourcc(b"dev#"), fourcc(b"glob"));
        let mut out = Vec::new();
        for device in devices {
            // kAudioDevicePropertyStreams ('stm#'), input scope: none means
            // the device cannot record (speakers, output-only devices).
            if ids(device, fourcc(b"stm#"), fourcc(b"inpt")).is_empty() {
                continue;
            }
            // kAudioDevicePropertyDeviceUID, falling back to the name
            // (kAudioObjectPropertyName, 'lnam') when there is none.
            let uid = string_property(device, fourcc(b"uid ")).filter(|s| !s.is_empty());
            let name = string_property(device, fourcc(b"lnam"))
                .filter(|s| !s.is_empty())
                .or_else(|| uid.clone());
            let Some(name) = name else { continue };
            let id = uid.unwrap_or_else(|| name.clone());
            out.push(Mic {
                id,
                name,
                state: MicState::Active,
            });
        }
        Ok(out)
    }
}

#[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
mod imp {
    use anyhow::Result;

    use super::Mic;

    pub fn list() -> Result<Vec<Mic>> {
        Ok(Vec::new())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_pactl_sources_short() {
        let text = "\
1\talsa_output.pci-0000_00_1f.3.analog-stereo.monitor\tPipeWire\tfloat32le 2ch 48000Hz\tIDLE
2\talsa_input.pci-0000_00_1f.3.analog-stereo\tPipeWire\tfloat32le 2ch 48000Hz\tSUSPENDED
3\tbluez_input.00_11_22_33_44_55\tPipeWire\tfloat32le 1ch 16000Hz\tRUNNING
4\tbroken\tPipeWire
";
        let mics = parse_pactl_sources(text);
        // The monitor is loopback, not a microphone; the short row still
        // names a source whose state is simply unknown.
        assert_eq!(mics.len(), 3);
        assert_eq!(mics[0].id, "alsa_input.pci-0000_00_1f.3.analog-stereo");
        assert_eq!(mics[0].state, MicState::Active);
        assert_eq!(mics[1].state, MicState::Active);
        assert_eq!(mics[2].id, "broken");
        assert_eq!(mics[2].state, MicState::Disabled);
    }
}
