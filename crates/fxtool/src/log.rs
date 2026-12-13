//! `fxtool log`: shows the audio filter's messages as they happen.
//!
//! The filter runs inside `audiodg.exe` and reports with
//! `OutputDebugString`. With no debugger attached, Windows hands those
//! messages to whoever owns the shared `DBWIN` buffer and events, as
//! DebugView does. The filter runs in session 0, so these are the `Global\`
//! ones: creating them needs an administrator.

use std::time::Duration;

use anyhow::{Context, Result, bail};
use windows::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE, WAIT_OBJECT_0};
use windows::Win32::Security::{
    InitializeSecurityDescriptor, PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES, SECURITY_DESCRIPTOR,
    SetSecurityDescriptorDacl,
};
use windows::Win32::System::Memory::{
    CreateFileMappingW, FILE_MAP_READ, MEMORY_MAPPED_VIEW_ADDRESS, MapViewOfFile, PAGE_READWRITE,
    UnmapViewOfFile,
};
use windows::Win32::System::SystemServices::SECURITY_DESCRIPTOR_REVISION;
use windows::Win32::System::Threading::{CreateEventW, SetEvent, WaitForSingleObject};
use windows::core::w;

const BUFFER_SIZE: usize = 4096;

struct Owned(HANDLE);

impl Drop for Owned {
    fn drop(&mut self) {
        let _ = unsafe { CloseHandle(self.0) };
    }
}

/// Prints messages that contain `filter` until stopped (Ctrl+C).
pub fn run(filter: &str) -> Result<()> {
    // Services (the filter runs as LOCAL SERVICE) must be able to open the
    // buffer and events: give them no DACL, as DebugView does.
    let mut sd = SECURITY_DESCRIPTOR::default();
    let psd = PSECURITY_DESCRIPTOR(&mut sd as *mut _ as *mut _);
    unsafe {
        InitializeSecurityDescriptor(psd, SECURITY_DESCRIPTOR_REVISION)?;
        SetSecurityDescriptorDacl(psd, true, None, false)?;
    }
    let sa = SECURITY_ATTRIBUTES {
        nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: psd.0,
        bInheritHandle: false.into(),
    };
    let open = |e: windows::core::Error| {
        if e.code() == windows::Win32::Foundation::E_ACCESSDENIED {
            anyhow::anyhow!("reading the filter's messages needs an administrator terminal")
        } else {
            e.into()
        }
    };
    let ready = Owned(
        unsafe { CreateEventW(Some(&sa), false, false, w!("Global\\DBWIN_BUFFER_READY")) }
            .map_err(open)?,
    );
    let data = Owned(
        unsafe { CreateEventW(Some(&sa), false, false, w!("Global\\DBWIN_DATA_READY")) }
            .map_err(open)?,
    );
    if unsafe { windows::Win32::Foundation::GetLastError() }
        == windows::Win32::Foundation::ERROR_ALREADY_EXISTS
    {
        bail!("another debug-message reader (DebugView?) is running; close it first");
    }
    let mapping = Owned(
        unsafe {
            CreateFileMappingW(
                INVALID_HANDLE_VALUE,
                Some(&sa),
                PAGE_READWRITE,
                0,
                BUFFER_SIZE as u32,
                w!("Global\\DBWIN_BUFFER"),
            )
        }
        .map_err(open)?,
    );
    let view = unsafe { MapViewOfFile(mapping.0, FILE_MAP_READ, 0, 0, BUFFER_SIZE) };
    if view.Value.is_null() {
        bail!("mapping the debug buffer");
    }
    struct View(MEMORY_MAPPED_VIEW_ADDRESS);
    impl Drop for View {
        fn drop(&mut self) {
            let _ = unsafe { UnmapViewOfFile(self.0) };
        }
    }
    let view = View(view);

    println!("Showing messages with \"{filter}\" (Ctrl+C to stop)...");
    let wait = Duration::from_millis(500).as_millis() as u32;
    loop {
        unsafe { SetEvent(ready.0) }.context("signalling the debug buffer")?;
        if unsafe { WaitForSingleObject(data.0, wait) } != WAIT_OBJECT_0 {
            continue;
        }
        // The buffer holds the sender's process id, then its message (ANSI).
        let bytes = unsafe { std::slice::from_raw_parts(view.0.Value as *const u8, BUFFER_SIZE) };
        let pid = u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
        let text = &bytes[4..];
        let end = text.iter().position(|&b| b == 0).unwrap_or(text.len());
        let message = String::from_utf8_lossy(&text[..end]);
        if message.contains(filter) {
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default();
            let secs = now.as_secs() % 86400;
            println!(
                "{:02}:{:02}:{:02}.{:03}  [{pid}] {}",
                secs / 3600,
                secs / 60 % 60,
                secs % 60,
                now.subsec_millis(),
                message.trim_end()
            );
        }
    }
}
