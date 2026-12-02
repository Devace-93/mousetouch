//! The log of `run`, kept in a file: `%LOCALAPPDATA%\MouseTouch\mousetouch.log`.
//!
//! Small on purpose. When it passes 256 KB at startup the old one is kept as
//! `mousetouch.log.old` and a new one begins.

use anyhow::{Context, Result};
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::PathBuf;

const MAX_BYTES: u64 = 256 * 1024;

pub fn path() -> Result<PathBuf> {
    let base = std::env::var_os("LOCALAPPDATA").context("LOCALAPPDATA is not set")?;
    Ok(PathBuf::from(base).join("MouseTouch").join("mousetouch.log"))
}

pub fn open() -> Result<File> {
    let path = path()?;
    std::fs::create_dir_all(path.parent().unwrap()).context("log folder")?;
    if std::fs::metadata(&path).map(|m| m.len() > MAX_BYTES).unwrap_or(false) {
        let _ = std::fs::rename(&path, path.with_extension("log.old"));
    }
    OpenOptions::new().create(true).append(true).open(&path).with_context(|| path.display().to_string())
}

/// Writes to the file and, when there is one, to the terminal too.
pub struct Tee(pub File);

impl Write for Tee {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let _ = std::io::stderr().write_all(buf);
        self.0.write_all(buf)?;
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        let _ = std::io::stderr().flush();
        self.0.flush()
    }
}
