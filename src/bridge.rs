//! Companion to a MouseTouch Bridge card (a Raspberry Pi Pico 2 W that pairs
//! the mouse over Bluetooth and shows up over USB as a mouse, a keyboard, a
//! touchpad and a serial port).
//!
//! The card recognises the gestures itself and works with no program on the
//! computer, but what a gesture should do depends on the desktop: the
//! shortcut of the overview, whether the applications are already shown, how
//! many fingers and how much travel switch a workspace, and to which side.
//! So while this daemon runs the card only says what happened and the daemon
//! does it, the same way as for a mouse paired straight to the computer:
//!
//! - `EV tap3`, `EV dtap2`: the three-finger tap and the two-finger double tap
//!   run the matching `[[gesture]]` rule of the configuration;
//! - `EV swipe begin`, `EV swipe <dx>`..., `EV swipe end`: the two-finger
//!   sideways swipe (`dx` in the mouse's units) runs a swipe rule or is
//!   replayed on the virtual touchpad as `[workspace_swipe]` says.
//!
//! The daemon asks for them with `host <mask>`, repeated as a heartbeat; when
//! it stops, the card goes back to doing everything itself. A card with older
//! firmware ignores the bits it does not know and keeps those gestures: up to
//! 0.18.6 it hands over only the three-finger tap, 0.18.7 also the double tap
//! and takes the side of its own swipe from us, 0.18.8 hands over the swipe.
//!
//! The scroll stays with the card (it is a USB mouse wheel) and is natural on
//! both axes. From 0.18.9 the card can be told to turn the wheel the plain
//! way, which we do when the desktop's "natural scrolling" switch for mice is
//! on: it would turn the card's natural wheel back around.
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

use crate::config::{Axis, Config, Direction, GestureKind, SwipeDir};
use crate::desktop_settings;
use crate::engine::{self, Shared, SwipePlan};
use crate::focus::Focus;
use crate::monitor::Monitor;
use crate::virt::VirtualMouse;

const VID: &str = "2e8a";
const PID: &str = "000e";
/// Gestures taken over from the card (bits of `host <mask>`).
const HOST_TAP3: u32 = 0x01;
/// The two-finger double tap (`EV dtap2`); bit 1 is the Windows live view.
const HOST_DTAP2: u32 = 0x04;
/// Not a gesture: the card's own workspace swipe goes the other way (for
/// firmware that does not hand the swipe over).
const HOST_SWIPE_REV: u32 = 0x08;
/// The two-finger sideways swipe (`EV swipe ...`).
const HOST_SWIPE: u32 = 0x10;
/// Not a gesture: the wheel turns as on a plain mouse instead of the natural
/// way. Asked for when the desktop's "natural scrolling" switch for mice is
/// on, which would turn a wheel that is already natural back around: either
/// way the scroll, vertical and horizontal, ends up natural.
const HOST_SCROLL_PLAIN: u32 = 0x20;
/// The mouse's units per millimetre as the kernel driver declares them, which
/// is what `[workspace_swipe]` is measured in (see `config.rs`).
const UNITS_PER_MM: f64 = 26.0;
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
    let d = desktop.read().unwrap();
    let compositor_natural = ws.compositor_natural_scroll.unwrap_or(d.natural_scroll);
    mask(ws.direction == Direction::Natural, compositor_natural, d.mouse_natural_scroll)
}

fn mask(natural: bool, compositor_natural: bool, mouse_natural: bool) -> u32 {
    HOST_TAP3
        | HOST_DTAP2
        | HOST_SWIPE
        | if natural != compositor_natural { HOST_SWIPE_REV } else { 0 }
        | if mouse_natural { HOST_SCROLL_PLAIN } else { 0 }
}

/// What the daemon works with, handed to the card's thread.
pub struct Host {
    pub shared: Arc<Mutex<Shared>>,
    pub desktop: desktop_settings::Shared,
    pub config: Arc<RwLock<Config>>,
    pub focus: Focus,
    pub monitor: Monitor,
}

/// Look for a card for as long as the daemon runs and attend to it.
pub fn spawn(host: Host) {
    std::thread::spawn(move || {
        // A card that cannot be opened is reported once, and not at the first
        // failures: right after it is plugged in the port exists before udev
        // has let the user open it.
        let mut failures = 0u32;
        let mut gestures = Gestures { host, mouse: None, swipe: Swipe::Idle };
        loop {
            if let Some(path) = find_port() {
                match gestures.serve(&path) {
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
                gestures.swipe_end();
            } else {
                failures = 0;
            }
            std::thread::sleep(RETRY);
        }
    });
}

/// `EV swipe 12` -> 12.
fn swipe_step(line: &str) -> Option<i32> {
    line.strip_prefix("EV swipe ")?.trim().parse().ok()
}

enum Swipe {
    Idle,
    /// The card said a swipe began; its first step tells the side.
    Begun,
    /// Replaying on the virtual touchpad.
    Workspace(SwipePlan),
    /// A swipe rule fired, or the settings want nothing: wait for the end.
    Done,
}

struct Gestures {
    host: Host,
    /// For `button` actions; made the first time one runs.
    mouse: Option<VirtualMouse>,
    swipe: Swipe,
}

impl Gestures {
    /// Returns `Ok` when the card went away after having been attended.
    fn serve(&mut self, path: &Path) -> Result<()> {
        let mut port = Port::open(path)?;
        log::info!("bridge card on {}", path.display());
        port.send("status")?;
        let mut beat = Instant::now() - HEARTBEAT;
        let mut sent = 0;
        loop {
            // Also at once when it changes (the swipe direction, from the
            // settings of the desktop or our own).
            let mask = host_mask(&self.host.config, &self.host.desktop);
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
            if let Some(dx) = swipe_step(&line) {
                self.swipe_step(dx);
            } else if line == "EV swipe begin" {
                self.swipe_end();
                self.swipe = Swipe::Begun;
            } else if line == "EV swipe end" {
                self.swipe_end();
            } else if line == "EV tap3" {
                self.rule(GestureKind::Tap, 3, None);
            } else if line == "EV dtap2" {
                self.rule(GestureKind::DoubleTap, 2, None);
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

    /// Run the rule for a gesture the card saw; true if there was one.
    fn rule(&mut self, kind: GestureKind, fingers: usize, dir: Option<SwipeDir>) -> bool {
        let mouse = &mut self.mouse;
        let mut click = |button: &str| -> Result<()> {
            if mouse.is_none() {
                *mouse = Some(VirtualMouse::new("MouseTouch Bridge", evdev::InputId::new(evdev::BusType::BUS_USB, 0x2e8a, 0x000e, 0))?);
                // The compositor needs a moment to pick the new device up.
                std::thread::sleep(Duration::from_millis(300));
            }
            mouse.as_mut().unwrap().click(button)
        };
        let h = &self.host;
        match engine::fire_rule(&h.config, &h.shared, &h.desktop, &h.focus, &h.monitor, kind, fingers, dir, &mut click) {
            Ok(fired) => fired,
            Err(e) => {
                log::error!("bridge card gesture: {e:#}");
                false
            }
        }
    }

    /// `dx`: sideways finger travel since the last step, in the mouse's units.
    fn swipe_step(&mut self, dx: i32) {
        if matches!(self.swipe, Swipe::Begun) {
            let dir = if dx > 0 { SwipeDir::Right } else { SwipeDir::Left };
            self.swipe = Swipe::Done;
            if !self.rule(GestureKind::Swipe, 2, Some(dir)) {
                let ws = self.host.config.read().unwrap().workspace_swipe.clone();
                let desktop = self.host.desktop.read().unwrap().clone();
                // The card only sees sideways swipes.
                if let Some(plan) = engine::plan_swipe(&ws, &desktop, 2, dir).filter(|p| p.axis == Axis::Horizontal) {
                    match self.host.shared.lock().unwrap().touchpad.begin(plan.fingers) {
                        Ok(()) => {
                            log::debug!("bridge card: workspace swipe begin, dir {dir:?}");
                            self.swipe = Swipe::Workspace(plan);
                        }
                        Err(e) => log::error!("bridge card swipe: {e:#}"),
                    }
                }
            }
        }
        if let Swipe::Workspace(plan) = &self.swipe {
            let mm = dx as f64 / UNITS_PER_MM * plan.sens * plan.sign;
            if let Err(e) = self.host.shared.lock().unwrap().touchpad.move_by(mm, 0.0) {
                log::error!("bridge card swipe: {e:#}");
            }
        }
    }

    /// Lift the synthetic fingers; also when the card goes away half way.
    fn swipe_end(&mut self) {
        if let Swipe::Workspace(_) = std::mem::replace(&mut self.swipe, Swipe::Idle) {
            if let Err(e) = self.host.shared.lock().unwrap().touchpad.end() {
                log::error!("bridge card swipe: {e:#}");
            }
        }
    }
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
        assert_eq!(mask(true, false, false), 0x1d);
        assert_eq!(mask(true, true, false), 0x15);
        assert_eq!(mask(false, true, false), 0x1d);
        assert_eq!(mask(false, false, false), 0x15);
    }

    #[test]
    fn wheel_is_plain_when_the_desktop_scrolls_mice_the_natural_way() {
        assert_eq!(mask(true, true, true), 0x35);
        assert_eq!(mask(true, true, false) & HOST_SCROLL_PLAIN, 0);
    }

    #[test]
    fn swipe_steps_are_parsed() {
        assert_eq!(swipe_step("EV swipe -37"), Some(-37));
        assert_eq!(swipe_step("EV swipe 4"), Some(4));
        assert_eq!(swipe_step("EV swipe begin"), None);
        assert_eq!(swipe_step("EV swipe end"), None);
        assert_eq!(swipe_step("EV tap3"), None);
    }

    #[test]
    fn other_lines_have_no_os() {
        assert_eq!(status_os("HOST 1"), None);
        assert_eq!(status_os("STATUS ver=0.16.0 mode=hid"), None);
    }
}
