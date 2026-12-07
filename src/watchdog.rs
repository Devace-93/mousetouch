//! Reconnect a Magic Mouse that stopped sending touch data.
//!
//! Now and then (after sleep, a Bluetooth blip, or with no visible cause)
//! the mouse leaves multitouch mode: pointer motion and clicks keep working,
//! but its reports no longer carry the fingers, so scrolling and every
//! gesture are dead. Restarting the daemon does not help; reconnecting the
//! mouse does, because hid-magicmouse switches multitouch on again when the
//! device appears.
//!
//! In hidraw mode the symptom is unambiguous. A healthy mouse sends a touch
//! report (with or without fingers in it) for every movement, so a long run
//! of motion frames with no touch report at all means the mouse is stuck.
//! When that happens the daemon runs `bluetoothctl disconnect` and `connect`
//! for the mouse, at most once per [`RECONNECT_EVERY`] (one limit for all
//! mice, kept when the mouse comes back). The evdev fallback has no such
//! signal (a mouse moved without a finger on it sends no touch events
//! either), so the watchdog is off there, as it is for a mouse on USB.

use evdev::{EventType, InputEvent, RelativeAxisCode, SynchronizationCode};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// Motion frames without a touch report before the mouse counts as stuck.
const STALL_FRAMES: u32 = 200;
/// ... and the time those frames must span, so one burst is never enough.
const STALL_TIME: Duration = Duration::from_secs(5);
/// The least time between two reconnects, so a mouse that comes back stuck
/// is not reconnected in a loop.
pub const RECONNECT_EVERY: Duration = Duration::from_secs(300);

/// Counts motion since the last touch report for one attached mouse.
#[derive(Debug)]
pub struct TouchWatchdog {
    /// Last touch report, or when the mouse was attached.
    since: Instant,
    frames: u32,
    /// The evdev frame being read has pointer motion in it.
    moved: bool,
}

impl TouchWatchdog {
    pub fn new(now: Instant) -> Self {
        Self { since: now, frames: 0, moved: false }
    }

    /// A raw HID report carrying touch data arrived (it may hold no finger).
    pub fn touch(&mut self, now: Instant) {
        self.since = now;
        self.frames = 0;
    }

    /// An evdev event arrived. A frame (up to SYN_REPORT) with REL_X or
    /// REL_Y counts once, however many motion events it holds.
    pub fn event(&mut self, ev: &InputEvent) {
        match ev.event_type() {
            EventType::RELATIVE if matches!(RelativeAxisCode(ev.code()), RelativeAxisCode::REL_X | RelativeAxisCode::REL_Y) => {
                self.moved = true;
            }
            EventType::SYNCHRONIZATION if ev.code() == SynchronizationCode::SYN_REPORT.0 && self.moved => {
                self.moved = false;
                self.frames = self.frames.saturating_add(1);
            }
            _ => {}
        }
    }

    /// True once the mouse has moved for a while with no touch report. The
    /// count starts over, so it fires again only after another full stall.
    pub fn stalled(&mut self, now: Instant) -> bool {
        if self.frames >= STALL_FRAMES && now.saturating_duration_since(self.since) >= STALL_TIME {
            log::warn!(
                "no touch data in {} motion frames over {:.0} s: the mouse left multitouch mode",
                self.frames,
                now.saturating_duration_since(self.since).as_secs_f64()
            );
            self.touch(now);
            return true;
        }
        false
    }
}

/// Last reconnect, shared by every mouse and kept across reconnects.
static LAST_RECONNECT: Mutex<Option<Instant>> = Mutex::new(None);

/// Whether a reconnect may run now; records it if so.
fn reconnect_allowed(last: &Mutex<Option<Instant>>, now: Instant) -> bool {
    let mut last = last.lock().unwrap();
    if last.is_some_and(|t| now.saturating_duration_since(t) < RECONNECT_EVERY) {
        return false;
    }
    *last = Some(now);
    true
}

/// Reconnect the mouse at Bluetooth address `addr` in the background. The
/// device loop then sees the device go away, and the discovery loop attaches
/// it again with multitouch on.
pub fn reconnect(addr: &str, now: Instant) {
    if !reconnect_allowed(&LAST_RECONNECT, now) {
        log::debug!("not reconnecting {addr}: the last reconnect was less than {} s ago", RECONNECT_EVERY.as_secs());
        return;
    }
    log::warn!("reconnecting {addr} to restore touch data");
    let addr = addr.to_string();
    std::thread::spawn(move || {
        if let Err(e) = crate::bluetooth::reconnect(&addr) {
            log::error!("reconnecting {addr}: {e:#}");
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One evdev frame moving the pointer on both axes.
    fn motion(w: &mut TouchWatchdog) {
        w.event(&InputEvent::new(EventType::RELATIVE.0, RelativeAxisCode::REL_X.0, 3));
        w.event(&InputEvent::new(EventType::RELATIVE.0, RelativeAxisCode::REL_Y.0, -2));
        w.event(&InputEvent::new(EventType::SYNCHRONIZATION.0, SynchronizationCode::SYN_REPORT.0, 0));
    }

    #[test]
    fn healthy_mouse_never_stalls() {
        let t0 = Instant::now();
        let mut w = TouchWatchdog::new(t0);
        for i in 0..2000u64 {
            let now = t0 + Duration::from_millis(i * 10);
            motion(&mut w);
            w.touch(now);
            assert!(!w.stalled(now));
        }
    }

    #[test]
    fn motion_without_touch_reports_stalls_once() {
        let t0 = Instant::now();
        let mut w = TouchWatchdog::new(t0);
        let mut fired = 0;
        for i in 0..600u64 {
            motion(&mut w);
            if w.stalled(t0 + Duration::from_millis(i * 10)) {
                fired += 1;
            }
        }
        // 200 frames are reached at 2 s, but the stall needs 5 s: it fires at
        // 5 s and the count starts over, so 6 s of motion fires once.
        assert_eq!(fired, 1);
    }

    #[test]
    fn a_short_burst_is_not_a_stall() {
        let t0 = Instant::now();
        let mut w = TouchWatchdog::new(t0);
        for _ in 0..1000 {
            motion(&mut w);
        }
        assert!(!w.stalled(t0 + Duration::from_secs(1)));
    }

    #[test]
    fn a_resting_mouse_is_not_a_stall() {
        let t0 = Instant::now();
        let mut w = TouchWatchdog::new(t0);
        for _ in 0..10 {
            motion(&mut w);
        }
        assert!(!w.stalled(t0 + Duration::from_secs(3600)));
    }

    #[test]
    fn frames_count_once_and_only_with_motion() {
        let t0 = Instant::now();
        let mut w = TouchWatchdog::new(t0);
        for _ in 0..(STALL_FRAMES - 1) {
            motion(&mut w);
            // A click or wheel frame is not pointer motion.
            w.event(&InputEvent::new(EventType::KEY.0, 0x110, 1));
            w.event(&InputEvent::new(EventType::RELATIVE.0, RelativeAxisCode::REL_WHEEL.0, 1));
            w.event(&InputEvent::new(EventType::SYNCHRONIZATION.0, SynchronizationCode::SYN_REPORT.0, 0));
        }
        assert_eq!(w.frames, STALL_FRAMES - 1);
        assert!(!w.stalled(t0 + STALL_TIME));
        motion(&mut w);
        assert!(w.stalled(t0 + STALL_TIME));
    }

    #[test]
    fn reconnects_are_rate_limited() {
        let last = Mutex::new(None);
        let t0 = Instant::now();
        assert!(reconnect_allowed(&last, t0));
        assert!(!reconnect_allowed(&last, t0 + Duration::from_secs(60)));
        assert!(reconnect_allowed(&last, t0 + RECONNECT_EVERY));
    }
}
