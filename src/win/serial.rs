//! The card's serial port (USB CDC): find it by its USB id and talk in lines.

use anyhow::{Context, Result};
use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
use std::os::windows::io::AsRawHandle;
use windows::core::HSTRING;
use windows::Win32::Devices::Communication::{EscapeCommFunction, SetCommTimeouts, COMMTIMEOUTS, SETDTR, SETRTS};
use windows::Win32::Foundation::{ERROR_NO_MORE_ITEMS, ERROR_SUCCESS, HANDLE};
use windows::Win32::System::Registry::{
    RegCloseKey, RegEnumKeyExW, RegGetValueW, RegOpenKeyExW, HKEY, HKEY_LOCAL_MACHINE, KEY_READ, RRF_RT_REG_SZ,
};

/// Where Windows records the serial interface (the first one, MI_00) of the card,
/// one subkey per physical card / USB port it was ever plugged into.
const ENUM_KEY: &str = r"SYSTEM\CurrentControlSet\Enum\USB\VID_2E8A&PID_000E&MI_00";

pub struct Port {
    file: File,
    name: String,
    pending: Vec<u8>,
}

/// COM port names recorded for the card. Entries of cards that are not plugged in
/// stay in the registry, so the caller has to try them.
fn candidates() -> Vec<String> {
    let mut out = Vec::new();
    unsafe {
        let mut key = HKEY::default();
        if RegOpenKeyExW(HKEY_LOCAL_MACHINE, &HSTRING::from(ENUM_KEY), None, KEY_READ, &mut key) != ERROR_SUCCESS {
            return out;
        }
        for index in 0.. {
            let mut name = [0u16; 256];
            let mut len = name.len() as u32;
            let rc = RegEnumKeyExW(key, index, Some(windows::core::PWSTR(name.as_mut_ptr())), &mut len, None, None, None, None);
            if rc == ERROR_NO_MORE_ITEMS || rc != ERROR_SUCCESS {
                break;
            }
            let instance = String::from_utf16_lossy(&name[..len as usize]);
            let sub = HSTRING::from(format!(r"{instance}\Device Parameters"));
            let mut buf = [0u16; 32];
            let mut size = (buf.len() * 2) as u32;
            let rc = RegGetValueW(
                key,
                &sub,
                &HSTRING::from("PortName"),
                RRF_RT_REG_SZ,
                None,
                Some(buf.as_mut_ptr().cast()),
                Some(&mut size),
            );
            if rc == ERROR_SUCCESS {
                let chars = (size as usize / 2).saturating_sub(1);
                let port = String::from_utf16_lossy(&buf[..chars]);
                if !port.is_empty() && !out.contains(&port) {
                    out.push(port);
                }
            }
        }
        let _ = RegCloseKey(key);
    }
    out
}

/// Open the card: the first recorded port that opens and answers `ver`.
pub fn open_bridge() -> Result<Port> {
    let names = candidates();
    if names.is_empty() {
        anyhow::bail!("no MouseTouch Bridge card has been plugged into this computer");
    }
    let mut last = None;
    for name in names {
        match Port::open(&name).and_then(|mut p| p.probe().map(|_| p)) {
            Ok(p) => return Ok(p),
            Err(e) => last = Some(e.context(name)),
        }
    }
    Err(last.unwrap())
}

impl Port {
    fn open(name: &str) -> Result<Port> {
        let file = OpenOptions::new().read(true).write(true).open(format!(r"\\.\{name}")).context("open")?;
        let handle = HANDLE(file.as_raw_handle());
        unsafe {
            // The card only talks while DTR is up (that is how it knows someone listens).
            EscapeCommFunction(handle, SETDTR).context("DTR")?;
            EscapeCommFunction(handle, SETRTS).context("RTS")?;
            // A read returns what there is, or nothing after 200 ms, so the caller
            // can do its periodic work in between.
            let timeouts = COMMTIMEOUTS {
                ReadIntervalTimeout: u32::MAX,
                ReadTotalTimeoutMultiplier: u32::MAX,
                ReadTotalTimeoutConstant: 200,
                WriteTotalTimeoutMultiplier: 0,
                WriteTotalTimeoutConstant: 500,
            };
            SetCommTimeouts(handle, &timeouts).context("timeouts")?;
        }
        Ok(Port { file, name: name.to_string(), pending: Vec::new() })
    }

    /// Is this really the card, and awake?
    fn probe(&mut self) -> Result<()> {
        self.write_line("ver")?;
        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(1500);
        while std::time::Instant::now() < deadline {
            if let Some(line) = self.read_line()? {
                if line.starts_with("VER ") {
                    return Ok(());
                }
            }
        }
        anyhow::bail!("no answer")
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn write_line(&mut self, line: &str) -> Result<()> {
        self.file.write_all(format!("{line}\n").as_bytes()).context("write")?;
        Ok(())
    }

    /// One complete line, or `None` if none arrived within the read timeout.
    pub fn read_line(&mut self) -> Result<Option<String>> {
        loop {
            if let Some(end) = self.pending.iter().position(|&b| b == b'\n') {
                let raw: Vec<u8> = self.pending.drain(..=end).collect();
                let line = String::from_utf8_lossy(&raw).trim().to_string();
                if line.is_empty() {
                    continue;
                }
                return Ok(Some(line));
            }
            let mut buf = [0u8; 256];
            let n = self.file.read(&mut buf).context("read")?;
            if n == 0 {
                return Ok(None);
            }
            self.pending.extend_from_slice(&buf[..n]);
        }
    }
}
