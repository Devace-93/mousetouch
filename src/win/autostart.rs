//! Start with Windows, and the console plumbing that goes with it.
//!
//! The program is built without a console so that nothing flashes on screen
//! when Windows starts it at sign-in. Run from a terminal it borrows that
//! terminal instead, so `status` and friends still print.

use anyhow::{Context, Result};
use windows::core::w;
use std::os::windows::io::IntoRawHandle;
use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS, HANDLE};
use windows::Win32::System::Console::{
    AttachConsole, GetStdHandle, SetStdHandle, ATTACH_PARENT_PROCESS, STD_ERROR_HANDLE, STD_OUTPUT_HANDLE,
};
use windows::Win32::System::Registry::{
    RegDeleteKeyValueW, RegGetValueW, RegSetKeyValueW, HKEY_CURRENT_USER, REG_SZ, RRF_RT_REG_SZ,
};

/// Per-user programs Windows starts at sign-in.
const RUN_KEY: windows::core::PCWSTR = w!(r"Software\Microsoft\Windows\CurrentVersion\Run");
const VALUE: windows::core::PCWSTR = w!("MouseTouch");

/// Print to the terminal we were started from, if any. Output that is already
/// redirected (a pipe, a file) is left alone.
pub fn attach_console() {
    unsafe {
        let has_out = GetStdHandle(STD_OUTPUT_HANDLE).map(|h| !h.is_invalid() && !h.0.is_null()).unwrap_or(false);
        let has_err = GetStdHandle(STD_ERROR_HANDLE).map(|h| !h.is_invalid() && !h.0.is_null()).unwrap_or(false);
        if (has_out && has_err) || AttachConsole(ATTACH_PARENT_PROCESS).is_err() {
            return;
        }
        let Ok(file) = std::fs::OpenOptions::new().read(true).write(true).open("CONOUT$") else {
            return;
        };
        let console = HANDLE(file.into_raw_handle()); // kept open for the life of the process
        if !has_out {
            let _ = SetStdHandle(STD_OUTPUT_HANDLE, console);
        }
        if !has_err {
            let _ = SetStdHandle(STD_ERROR_HANDLE, console);
        }
    }
}

/// Register this executable, where it is now, to run at sign-in. Returns the command.
pub fn enable() -> Result<String> {
    let exe = std::env::current_exe().context("own path")?;
    let command = format!("\"{}\" run", exe.display());
    let wide: Vec<u16> = command.encode_utf16().chain(std::iter::once(0)).collect();
    let rc = unsafe {
        RegSetKeyValueW(HKEY_CURRENT_USER, RUN_KEY, VALUE, REG_SZ.0, Some(wide.as_ptr().cast()), (wide.len() * 2) as u32)
    };
    anyhow::ensure!(rc == ERROR_SUCCESS, "registry: {rc:?}");
    Ok(command)
}

pub fn disable() -> Result<()> {
    let rc = unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, RUN_KEY, VALUE) };
    anyhow::ensure!(rc == ERROR_SUCCESS || rc == ERROR_FILE_NOT_FOUND, "registry: {rc:?}");
    Ok(())
}

pub fn is_enabled() -> bool {
    unsafe { RegGetValueW(HKEY_CURRENT_USER, RUN_KEY, VALUE, RRF_RT_REG_SZ, None, None, None) == ERROR_SUCCESS }
}
