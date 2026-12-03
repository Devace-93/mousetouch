//! Companion to a MouseTouch Bridge card (a Raspberry Pi Pico 2 W that pairs
//! the mouse over Bluetooth and shows up over USB as a mouse, a keyboard, a
//! touchpad and a serial port).
//!
//! The card recognises the gestures itself and works with no program on the
//! computer. What it cannot do is look at the desktop: on GNOME the shortcut
//! that shows the applications does not close them again, and the card can
//! only guess whether they are open; the shortcut of the overview is Super on
//! GNOME and Super+W on COSMIC; and the side a workspace swipe goes to follows
//! the desktop's "natural scrolling" switch for touchpads. While this daemon
//! runs it tells the card to hand the taps over and which way the swipe goes
//! (`host <mask>`, repeated as a heartbeat); the card then reports the taps
//! (`EV tap3`, `EV dtap2`) and the same actions as with a mouse paired
//! straight to the computer run here. When the daemon stops, the heartbeat
//! stops and the card goes back to deciding by itself.
//!
//! A card with firmware older than 0.18.7 knows only the three-finger tap and
//! ignores the rest of the mask.
//!
//! No serial crate (the release is a static musl binary): the port is a plain
//! fd set up with termios, with DTR asserted — the card neither talks nor
//! listens until it is.

use anyhow::{Context, Result};
use std::fs;
use std::io::{Read, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::io::FromRawFd;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use crate::config::{Config, Direction};
use crate::desktop_settings;
use crate::engine::{self, Shared};

const VID: &str = "2e8a";
const PID: &str = "000e";
/// Gestures taken over from the card (bits of `host <mask>`).
const HOST_TAP3: u32 = 0x01;
/// The two-finger double tap (`EV dtap2`); bit 1 is the Windows live view.
const HOST_DTAP2: u32 = 0x04;
/// Not a gesture: the card's workspace swipe goes the other way.
const HOST_SWIPE_REV: u32 = 0x08;
/// The card forgets the mask a few seconds after the last `host` line.
const HEARTBEAT: Duration = Duration::from_secs(2);
const RETRY: Duration = Duration::from_secs(1);
/// Failed attempts in a row before a card that cannot be opened is worth a warning.
const OPEN_PATIENCE: u32 = 4;

/// The `/dev/ttyACMx` of a plugged-in card.
pub fn find_port() -> Option<PathBuf> {
    for entry in fs::read_dir("/sys/class/tty").ok()?.flatten() {
        let name = entry.file_name();
        let name = name.to_str().unwrap_or("");
        if !name.starts_with("ttyACM") {
            continue;
        }
        // .../ttyACMx/device is the serial interface; the ids are on the USB
        // device above it.
        let dev = entry.path().join("device");
        if usb_attr(&dev, "idVendor").as_deref() == Some(VID) && usb_attr(&dev, "idProduct").as_deref() == Some(PID) {
            return Some(PathBuf::from("/dev").join(name));
        }
    }
    None
}

fn usb_attr(iface: &Path, attr: &str) -> Option<String> {
    let mut dir = fs::canonicalize(iface).ok()?;
    for _ in 0..4 {
        if let Ok(s) = fs::read_to_string(dir.join(attr)) {
            return Some(s.trim().to_ascii_lowercase());
        }
        dir = dir.parent()?.to_path_buf();
    }
    None
}

struct Port {
    file: fs::File,
    buf: Vec<u8>,
}

impl Port {
    fn open(path: &Path) -> Result<Port> {
        let cpath = std::ffi::CString::new(path.as_os_str().as_bytes())?;
        // SAFETY: plain open + termios on a character device; the fd is owned
        // by the File from here on.
        let file = unsafe {
            let fd = libc::open(cpath.as_ptr(), libc::O_RDWR | libc::O_NOCTTY | libc::O_CLOEXEC);
            if fd < 0 {
                return Err(std::io::Error::last_os_error()).with_context(|| format!("opening {}", path.display()));
            }
            let file = fs::File::from_raw_fd(fd);
            let mut tio: libc::termios = std::mem::zeroed();
            if libc::tcgetattr(fd, &mut tio) != 0 {
                return Err(std::io::Error::last_os_error()).with_context(|| format!("reading the settings of {}", path.display()));
            }
            libc::cfmakeraw(&mut tio);
            libc::cfsetispeed(&mut tio, libc::B115200);
            libc::cfsetospeed(&mut tio, libc::B115200);
            tio.c_cflag |= libc::CLOCAL | libc::CREAD;
            tio.c_cc[libc::VMIN] = 0;
            tio.c_cc[libc::VTIME] = 2; // reads give up after 0.2 s
            if libc::tcsetattr(fd, libc::TCSANOW, &tio) != 0 {
                return Err(std::io::Error::last_os_error()).with_context(|| format!("setting up {}", path.display()));
            }
            let mut lines: libc::c_int = 0;
            if libc::ioctl(fd, libc::TIOCMGET, &mut lines) == 0 {
                lines |= libc::TIOCM_DTR | libc::TIOCM_RTS;
                libc::ioctl(fd, libc::TIOCMSET, &lines);
            }
            file
        };
        Ok(Port { file, buf: Vec::new() })
    }

    fn send(&mut self, line: &str) -> Result<()> {
        self.file.write_all(line.as_bytes())?;
        self.file.write_all(b"\n")?;
        Ok(())
    }

    /// The next complete line, or `None` if none arrived within one read
    /// timeout. An error means the card is gone.
    fn line(&mut self) -> Result<Option<String>> {
        if let Some(line) = take_line(&mut self.buf) {
            return Ok(Some(line));
        }
        let mut tmp = [0u8; 256];
        let n = self.file.read(&mut tmp)?;
        self.buf.extend_from_slice(&tmp[..n]);
        Ok(take_line(&mut self.buf))
    }
}

fn take_line(buf: &mut Vec<u8>) -> Option<String> {
    let end = buf.iter().position(|b| *b == b'\n')?;
    let line: Vec<u8> = buf.drain(..=end).collect();
    Some(String::from_utf8_lossy(&line).trim().to_string())
}

/// `os=linux` out of a `STATUS ...` line.
fn status_os(line: &str) -> Option<&str> {
    line.strip_prefix("STATUS ")?.split_whitespace().find_map(|t| t.strip_prefix("os="))
}

/// What to ask of the card. Its swipe moves the contacts with the fingers,
/// which a desktop with natural scrolling on follows and one with it off
/// takes the other way: the same rule as the engine's own swipe.
fn host_mask(config: &RwLock<Config>, desktop: &desktop_settings::Shared) -> u32 {
    let ws = config.read().unwrap().workspace_swipe.clone();
    let compositor_natural = ws.compositor_natural_scroll.unwrap_or(desktop.read().unwrap().natural_scroll);
    swipe_mask(ws.direction == Direction::Natural, compositor_natural)
}

fn swipe_mask(natural: bool, compositor_natural: bool) -> u32 {
    HOST_TAP3 | HOST_DTAP2 | if natural != compositor_natural { HOST_SWIPE_REV } else { 0 }
}

/// Look for a card for as long as the daemon runs and attend to it.
pub fn spawn(shared: Arc<Mutex<Shared>>, desktop: desktop_settings::Shared, config: Arc<RwLock<Config>>) {
    std::thread::spawn(move || {
        // A card that cannot be opened is reported once, and not at the first
        // failures: right after it is plugged in the port exists before udev
        // has let the user open it.
        let mut failures = 0u32;
        loop {
            if let Some(path) = find_port() {
                match serve(&path, &shared, &desktop, &config) {
                    Ok(()) => failures = 0,
                    Err(e) => {
                        failures += 1;
                        if failures == OPEN_PATIENCE {
                            log::warn!("bridge card on {}: {e:#}", path.display());
                        } else {
                            log::debug!("bridge card on {}: {e:#}", path.display());
                        }
                    }
                }
            } else {
                failures = 0;
            }
            std::thread::sleep(RETRY);
        }
    });
}

/// Returns `Ok` when the card went away after having been attended.
fn serve(path: &Path, shared: &Mutex<Shared>, desktop: &desktop_settings::Shared, config: &RwLock<Config>) -> Result<()> {
    let mut port = Port::open(path)?;
    log::info!("bridge card on {}", path.display());
    port.send("status")?;
    let mut beat = Instant::now() - HEARTBEAT;
    let mut sent = 0;
    loop {
        // Also at once when it changes (the swipe direction, from the
        // settings of the desktop or our own).
        let mask = host_mask(config, desktop);
        if mask != sent || beat.elapsed() >= HEARTBEAT {
            if port.send(&format!("host {mask}")).is_err() {
                break;
            }
            beat = Instant::now();
            sent = mask;
        }
        let line = match port.line() {
            Ok(Some(line)) => line,
            Ok(None) => {
                // Unplugged cards read as end-of-file forever instead of failing.
                if !path.exists() {
                    break;
                }
                continue;
            }
            Err(_) => break,
        };
        if line == "EV tap3" {
            log::info!("bridge card: 3-finger tap -> apps");
            engine::desktop_action(shared, desktop, true);
        } else if line == "EV dtap2" {
            log::info!("bridge card: 2-finger double tap -> workspaces");
            engine::desktop_action(shared, desktop, false);
        } else if let Some(os) = status_os(&line) {
            // Set up for Windows (it was last plugged in there, and no udev
            // rule switched it): the card leaves the bus and comes back as
            // what Linux expects, so this port goes away.
            if os != "linux" {
                log::info!("bridge card was set up for {os}: switching it to Linux (it re-plugs its USB side)");
                port.send("os linux")?;
            }
        } else if let Some(text) = line.strip_prefix("ERR ") {
            log::debug!("bridge card: {text}");
        }
    }
    log::info!("bridge card gone");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines_are_split_and_trimmed() {
        let mut buf = b"EV tap3\r\nSTATUS ver=0.18.6 os=windows up=5\npart".to_vec();
        assert_eq!(take_line(&mut buf).as_deref(), Some("EV tap3"));
        let status = take_line(&mut buf).unwrap();
        assert_eq!(status_os(&status), Some("windows"));
        assert_eq!(take_line(&mut buf), None);
        assert_eq!(buf, b"part");
    }

    #[test]
    fn swipe_is_reversed_when_the_desktop_would_take_it_the_other_way() {
        // COSMIC out of the box: natural scrolling off for touchpads.
        assert_eq!(swipe_mask(true, false), 0x0d);
        assert_eq!(swipe_mask(true, true), 0x05);
        assert_eq!(swipe_mask(false, true), 0x0d);
        assert_eq!(swipe_mask(false, false), 0x05);
    }

    #[test]
    fn other_lines_have_no_os() {
        assert_eq!(status_os("HOST 1"), None);
        assert_eq!(status_os("STATUS ver=0.16.0 mode=hid"), None);
    }
}
