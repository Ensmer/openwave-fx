//! Whether only administrators can change a plugin that is outside the system
//! VST3 folder.
//!
//! The filter runs as LOCAL SERVICE, so a plugin file, or a folder on the way
//! to it, that another account may write to would let that account run its own
//! code there.

use std::ffi::c_void;
use std::path::Path;

use windows::Win32::Foundation::{HLOCAL, LocalFree};
use windows::Win32::Security::Authorization::{
    ConvertSidToStringSidW, GetNamedSecurityInfoW, SE_FILE_OBJECT,
};
use windows::Win32::Security::{
    ACE_HEADER, ACL, DACL_SECURITY_INFORMATION, GetAce, INHERIT_ONLY_ACE, LookupAccountSidW,
    OWNER_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID, SID_NAME_USE,
};
use windows::Win32::Storage::FileSystem::GetDriveTypeW;
use windows::core::{HSTRING, PCWSTR, PWSTR};

const WRITE_DATA: u32 = 0x2; // in a folder: add a file
const APPEND_DATA: u32 = 0x4; // in a folder: add a folder
const DELETE_CHILD: u32 = 0x40;
const DELETE: u32 = 0x1_0000;
const WRITE_DAC: u32 = 0x4_0000;
const WRITE_OWNER: u32 = 0x8_0000;
const GENERIC_ALL: u32 = 0x1000_0000;
const GENERIC_WRITE: u32 = 0x4000_0000;

/// What nobody else may do to a plugin's files.
const FILE: u32 = WRITE_DATA | APPEND_DATA | DELETE | WRITE_DAC | WRITE_OWNER;
/// To the folders from the plugin up to the registered one: also adding, say,
/// a DLL the plugin would load.
const INSIDE: u32 = WRITE_DATA | APPEND_DATA | DELETE_CHILD | DELETE | WRITE_DAC | WRITE_OWNER;
/// To the folders above: replacing what is below them.
const ABOVE: u32 = DELETE_CHILD | DELETE | WRITE_DAC | WRITE_OWNER;
/// To the drive's root, which cannot itself be deleted or renamed.
const ROOT: u32 = DELETE_CHILD | WRITE_DAC | WRITE_OWNER;

/// SYSTEM, Administrators and TrustedInstaller.
const TRUSTED: [&str; 3] = [
    "S-1-5-18",
    "S-1-5-32-544",
    "S-1-5-80-956008885-3418522649-1831038044-1853292631-2271478464",
];

/// Whether only administrators can change the plugin DLL: it, the files beside
/// it, and every folder on the way. `folder` is the registered one it is in.
/// Both paths are full, ordinary ones.
pub fn only_admins_can_change(dll: &Path, folder: &Path) -> Result<(), String> {
    let beside = dll.parent().ok_or("not a file")?;
    let entries = std::fs::read_dir(beside).map_err(|e| format!("{}: {e}", beside.display()))?;
    for file in entries.flatten().map(|e| e.path()).filter(|p| p.is_file()) {
        check(&file, FILE)?;
    }
    folders(beside, folder)
}

/// The same of a folder and those above it, for one with nothing in it yet.
pub fn only_admins_can_change_folder(folder: &Path) -> Result<(), String> {
    folders(folder, folder)
}

fn folders(from: &Path, registered: &Path) -> Result<(), String> {
    let root = from.ancestors().last().unwrap_or(from);
    let text = root.to_string_lossy();
    // Only a local drive: a share's permissions are its server's business.
    let fixed = text.as_bytes().get(1) == Some(&b':')
        && unsafe { GetDriveTypeW(&HSTRING::from(root.as_os_str())) } == 3; // DRIVE_FIXED
    if !fixed {
        return Err(format!("{}: not on a local drive", from.display()));
    }
    for dir in from.ancestors() {
        let rights = if dir.starts_with(registered) {
            INSIDE
        } else if dir == root {
            ROOT
        } else {
            ABOVE
        };
        check(dir, rights)?;
    }
    Ok(())
}

/// The security descriptor's memory.
struct Local(*mut c_void);

impl Drop for Local {
    fn drop(&mut self) {
        unsafe { LocalFree(Some(HLOCAL(self.0))) };
    }
}

/// Refuses `path` if anyone but the trusted owns it or has one of `rights`.
fn check(path: &Path, rights: u32) -> Result<(), String> {
    let mut owner = PSID::default();
    let mut dacl: *mut ACL = std::ptr::null_mut();
    let mut descriptor = PSECURITY_DESCRIPTOR::default();
    let result = unsafe {
        GetNamedSecurityInfoW(
            &HSTRING::from(path.as_os_str()),
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
            Some(&mut owner),
            None,
            Some(&mut dacl),
            None,
            &mut descriptor,
        )
    };
    if result.is_err() {
        return Err(format!(
            "{}: cannot read its permissions (error {})",
            path.display(),
            result.0
        ));
    }
    let _memory = Local(descriptor.0);
    let refuse = |who: PSID| format!("{} can be changed by {}", path.display(), account(who));
    // An owner can give itself any right.
    if !trusted(owner) {
        return Err(refuse(owner));
    }
    // No list at all lets everyone do anything.
    if dacl.is_null() {
        return Err(format!("{} can be changed by everyone", path.display()));
    }
    for i in 0..u32::from(unsafe { (*dacl).AceCount }) {
        let mut ace: *mut c_void = std::ptr::null_mut();
        unsafe { GetAce(dacl, i, &mut ace) }.map_err(|e| format!("{}: {e}", path.display()))?;
        let header = unsafe { *ace.cast::<ACE_HEADER>() };
        if u32::from(header.AceFlags) & INHERIT_ONLY_ACE.0 != 0 {
            continue;
        }
        match header.AceType {
            // Denying only takes away.
            1 | 6 | 10 | 12 => continue,
            // Allowed, plain or conditional: the mask, then the account.
            0 | 9 => {}
            _ => {
                return Err(format!(
                    "{}: has permissions it cannot read",
                    path.display()
                ));
            }
        }
        let after = unsafe { ace.cast::<u8>().add(size_of::<ACE_HEADER>()) };
        let mut mask = unsafe { after.cast::<u32>().read_unaligned() };
        if mask & GENERIC_ALL != 0 {
            mask |= INSIDE;
        }
        if mask & GENERIC_WRITE != 0 {
            mask |= WRITE_DATA | APPEND_DATA;
        }
        let who = PSID(unsafe { after.add(size_of::<u32>()) }.cast());
        if mask & rights != 0 && !trusted(who) {
            return Err(refuse(who));
        }
    }
    Ok(())
}

fn trusted(sid: PSID) -> bool {
    let mut text = PWSTR::null();
    if unsafe { ConvertSidToStringSidW(sid, &mut text) }.is_err() {
        return false;
    }
    let _memory = Local(text.0.cast());
    unsafe { text.to_string() }.is_ok_and(|t| TRUSTED.contains(&t.as_str()))
}

/// The account's name, for a message.
fn account(sid: PSID) -> String {
    let (mut name, mut domain) = ([0u16; 256], [0u16; 256]);
    let (mut name_len, mut domain_len) = (256, 256);
    let mut kind = SID_NAME_USE::default();
    let found = unsafe {
        LookupAccountSidW(
            PCWSTR::null(),
            sid,
            Some(PWSTR(name.as_mut_ptr())),
            &mut name_len,
            Some(PWSTR(domain.as_mut_ptr())),
            &mut domain_len,
            &mut kind,
        )
    };
    if found.is_err() {
        return "another account".into();
    }
    String::from_utf16_lossy(&name[..name_len as usize])
}
