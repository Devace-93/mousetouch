//! Is a Ctrl key held on any keyboard?
//!
//! Momentum scrolling goes on after the finger lifts, so a shortcut typed
//! during the glide (Ctrl+S, or Cmd+S remapped to Ctrl) turns the remaining
//! wheel events into Ctrl+wheel, which most applications take as zoom. The
//! scroll engine asks here before every momentum frame and ends the glide
//! when Ctrl is down (see `ScrollGate::stop`).
//!
//! The key state comes from each keyboard's evdev node (`EVIOCGKEY`, without
//! grabbing), including virtual keyboards such as a key remapper's. That
//! needs read access to the keyboards, which the udev rule does not grant:
//! users in the `input` group have it. Without it no keyboard opens, Ctrl
//! never reads as held, and momentum behaves as before.

use crate::discover;
use crate::virt::VIRTUAL_SUFFIX;
use evdev::{Device, KeyCode};
use std::path::PathBuf;
use std::time::{Duration, Instant};

/// How often the keyboard list is refreshed, while it is being asked.
const RESCAN_EVERY: Duration = Duration::from_secs(2);

/// The keyboards the daemon can read, kept open between questions. Opening
/// and closing an evdev node takes tens of milliseconds, and the question is
/// asked on the momentum frame, so a rescan judges nodes from sysfs and opens
/// only keyboards it does not hold yet.
pub struct CtrlWatch {
    keyboards: Vec<(PathBuf, Device)>,
    scanned: Option<Instant>,
}

impl CtrlWatch {
    pub fn new() -> Self {
        Self { keyboards: Vec::new(), scanned: None }
    }

    /// True if a Ctrl key is down on any keyboard the daemon can read.
    pub fn held(&mut self, now: Instant) -> bool {
        if self.scanned.is_none_or(|t| now.saturating_duration_since(t) >= RESCAN_EVERY) {
            self.rescan(now);
        }
        // A keyboard that went away fails the ioctl: close it, so a new
        // device that reuses its node number is opened at the next rescan.
        let mut down = false;
        self.keyboards.retain(|(_, k)| match k.get_key_state() {
            Ok(keys) => {
                down |= ctrl_in(keys.iter());
                true
            }
            Err(_) => false,
        });
        down
    }

    fn rescan(&mut self, now: Instant) {
        let first = self.scanned.is_none();
        self.scanned = Some(now);
        let nodes = discover::event_nodes();
        self.keyboards.retain(|(p, _)| nodes.iter().any(|(_, n)| n == p));
        for (event, path) in nodes {
            if self.keyboards.iter().any(|(p, _)| *p == path) || !is_keyboard(&event) {
                continue;
            }
            if let Ok(d) = Device::open(&path) {
                self.keyboards.push((path, d));
            }
        }
        if first {
            if self.keyboards.is_empty() {
                log::info!("no readable keyboard: momentum scrolling cannot stop for Ctrl (join the `input` group for that)");
            } else {
                log::debug!("watching Ctrl on {} keyboard(s)", self.keyboards.len());
            }
        }
    }
}

/// A keyboard by sysfs, which needs no open: it has Ctrl and letters, and is
/// not one of the daemon's own virtual devices.
fn is_keyboard(event: &str) -> bool {
    let base = PathBuf::from("/sys/class/input").join(event).join("device");
    let (Ok(name), Ok(keys)) =
        (std::fs::read_to_string(base.join("name")), std::fs::read_to_string(base.join("capabilities/key")))
    else {
        return false;
    };
    keyboard_caps(&name, &keys)
}

fn keyboard_caps(name: &str, keys: &str) -> bool {
    !name.contains(VIRTUAL_SUFFIX) && has_key(keys, KeyCode::KEY_LEFTCTRL) && has_key(keys, KeyCode::KEY_A)
}

/// Is `code` set in a sysfs capability bitmap: hex words of the kernel's
/// `long`, most significant word first.
fn has_key(bitmap: &str, code: KeyCode) -> bool {
    let bits = usize::BITS as usize;
    let (word, bit) = (code.0 as usize / bits, code.0 as usize % bits);
    bitmap
        .split_whitespace()
        .rev()
        .nth(word)
        .and_then(|w| usize::from_str_radix(w, 16).ok())
        .is_some_and(|w| w >> bit & 1 == 1)
}

fn ctrl_in(mut keys: impl Iterator<Item = KeyCode>) -> bool {
    keys.any(|k| k == KeyCode::KEY_LEFTCTRL || k == KeyCode::KEY_RIGHTCTRL)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn either_ctrl_counts() {
        assert!(ctrl_in([KeyCode::KEY_S, KeyCode::KEY_LEFTCTRL].into_iter()));
        assert!(ctrl_in([KeyCode::KEY_RIGHTCTRL].into_iter()));
        assert!(!ctrl_in([KeyCode::KEY_LEFTSHIFT, KeyCode::KEY_LEFTMETA].into_iter()));
        assert!(!ctrl_in(std::iter::empty()));
    }

    #[test]
    fn keyboards_are_judged_from_sysfs_capabilities() {
        // A real keyboard's capabilities/key (Keychron K2).
        let k2 = "10000 0 0 0 101007b02001007 ff9f207ac14057ff ffbeffdfffefffff fffffffffffffffe\n";
        assert!(keyboard_caps("Keychron K2", k2));
        // The daemon's own virtual keyboard has every key, but is not watched.
        assert!(!keyboard_caps("MouseTouch Keyboard (mousetouch)", k2));
        // Real non-keyboards: a power button, a mouse (BTN_* only), video bus.
        assert!(!keyboard_caps("Power Button", "8000 10000000000000 0\n"));
        assert!(!keyboard_caps("Magic Mouse", "70001 0 0 0 0\n"));
        assert!(!keyboard_caps("Video Bus", "3e000b00000000 0 0 0\n"));
        assert!(!keyboard_caps("odd", ""));
    }

    #[test]
    fn capability_bits_count_from_the_last_word() {
        assert!(has_key("40000000", KeyCode::KEY_A)); // bit 30
        assert!(!has_key("20000000", KeyCode::KEY_A));
        assert!(has_key("1 0", KeyCode(usize::BITS as u16))); // first bit of the second word
        assert!(!has_key("1", KeyCode(usize::BITS as u16)));
        assert!(!has_key("zz", KeyCode::KEY_A));
    }
}
