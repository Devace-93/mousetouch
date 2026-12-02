//! "MouseTouch" in the Start menu: opens the settings window.

use anyhow::{Context, Result};
use std::path::PathBuf;
use windows::core::{w, Interface, HSTRING};
use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, IPersistFile, CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED};
use windows::Win32::UI::Shell::{IShellLinkW, ShellLink};

/// Per-user Start menu, no administrator needed.
fn path() -> Result<PathBuf> {
    let base = std::env::var_os("APPDATA").context("APPDATA is not set")?;
    Ok(PathBuf::from(base).join(r"Microsoft\Windows\Start Menu\Programs\MouseTouch.lnk"))
}

/// Point the shortcut at this executable, where it is now.
pub fn create() -> Result<PathBuf> {
    let exe = HSTRING::from(std::env::current_exe().context("own path")?.as_os_str());
    let path = path()?;
    unsafe {
        // Fine to call again on a thread that already did.
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).context("shell link")?;
        link.SetPath(&exe)?;
        link.SetArguments(w!("settings"))?;
        link.SetDescription(w!("MouseTouch settings"))?;
        link.SetIconLocation(&exe, 0)?;
        link.cast::<IPersistFile>()?.Save(&HSTRING::from(path.as_os_str()), true).context("save")?;
    }
    Ok(path)
}

pub fn remove() -> Result<()> {
    match std::fs::remove_file(path()?) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.into()),
        _ => Ok(()),
    }
}
