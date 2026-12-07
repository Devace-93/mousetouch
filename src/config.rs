//! Configuration model. Stored as TOML in
//! `$XDG_CONFIG_HOME/mousetouch/config.toml`.

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};

/// Version written by this build. 1 (or missing) = up to 0.1.12, when
/// `workspace_swipe.axis` had no `auto` and every file got "horizontal".
pub const CONFIG_VERSION: u32 = 4;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    /// Format version (see `CONFIG_VERSION`); a missing key reads as 0.
    #[serde(default)]
    pub version: u32,
    pub general: General,
    pub workspace_swipe: WorkspaceSwipe,
    pub pinch: Pinch,
    pub scroll: Scroll,
    pub taps: Taps,
    #[serde(rename = "gesture")]
    pub gestures: Vec<GestureRule>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct General {
    /// Extra name match: a device whose evdev name contains this is used
    /// even when its vendor/product ids are not a Magic Mouse's. Real Magic
    /// Mice are recognised by id, whatever they were renamed to on macOS.
    pub device_match: String,
    /// Scroll-wheel events from the mouse driver are dropped while at least
    /// this many fingers touch the surface (prevents scrolling mid-gesture).
    pub suppress_scroll_from_fingers: u8,
}

impl Default for General {
    fn default() -> Self {
        Self {
            device_match: "Magic Mouse".into(),
            suppress_scroll_from_fingers: 2,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Direction {
    /// Content follows the fingers (macOS style): swipe left (or up, with
    /// vertical workspaces) -> next workspace.
    Natural,
    /// Swipe left (or up) -> previous workspace.
    Inverted,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Axis {
    /// Follow the desktop: COSMIC's workspace layout setting (live),
    /// horizontal elsewhere. See
    /// `desktop_settings::DesktopSettings::workspace_axis`.
    Auto,
    Horizontal,
    Vertical,
    /// Lock to whichever direction the fingers take first; the compositor
    /// decides what each means (GNOME: horizontal = workspaces, vertical =
    /// overview).
    Both,
}

impl Axis {
    /// The axis to replay on: `Auto` resolved with the desktop's.
    pub fn resolve(self, desktop: Axis) -> Axis {
        match (self, desktop) {
            (Axis::Auto, Axis::Auto) => Axis::Horizontal,
            (Axis::Auto, d) => d,
            (a, _) => a,
        }
    }
}

/// Continuous, compositor-animated workspace switching. Implemented by
/// replaying the finger motion on a virtual touchpad with `synthetic_fingers`
/// contacts, so the desktop's native swipe gesture handles animation,
/// velocity, pausing and dragging back.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct WorkspaceSwipe {
    pub enabled: bool,
    /// Real fingers on the mouse that trigger the swipe.
    pub fingers: u8,
    pub direction: Direction,
    /// Finger travel multiplier. Higher = less travel needed per workspace.
    pub sensitivity: f64,
    /// Contacts to synthesise on the virtual touchpad (4 = COSMIC/KDE,
    /// 3 = GNOME). `None` means auto-detect from the running desktop.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub synthetic_fingers: Option<u8>,
    /// Millimetres the fingers must travel before a swipe starts, in the
    /// driver's millimetres (26 units each across the mouse, where a real
    /// millimetre is ~46 units). The default is where macOS starts the same
    /// swipe on this mouse: ~5 real mm, 230 units. The travel must also be
    /// clearly along one axis (`engine::SWIPE_AXIS_RATIO`); a diagonal
    /// drift waits until it is.
    pub activation_mm: f64,
    /// Axis the compositor uses for workspace swipes (`auto` = detect).
    pub axis: Axis,
    /// Whether the compositor's touchpad "natural scrolling" is on. `None`
    /// means auto-detect (COSMIC / GNOME) and fall back to `false`.
    pub compositor_natural_scroll: Option<bool>,
}

impl Default for WorkspaceSwipe {
    fn default() -> Self {
        Self {
            enabled: true,
            fingers: 2,
            direction: Direction::Natural,
            sensitivity: 0.4,
            synthetic_fingers: None,
            activation_mm: 9.0,
            axis: Axis::Auto,
            compositor_natural_scroll: None,
        }
    }
}

/// Two fingers moving apart or together are replayed as a two-contact pinch
/// on the virtual touchpad, so applications receive the compositor's native
/// pinch-zoom gesture.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Pinch {
    pub enabled: bool,
    pub fingers: u8,
    /// Exponent applied to the finger-distance ratio (1.0 = same zoom as a
    /// touchpad; 2.0 = twice as aggressive).
    pub sensitivity: f64,
    /// Change in finger distance (mm) before a pinch starts.
    pub activation_mm: f64,
}

impl Default for Pinch {
    fn default() -> Self {
        // Off by default: macOS has no pinch on this mouse, and two fingers
        // that rest on the shell or start a swipe unevenly set it off
        // (seen twice in a few minutes of use; one took a workspace swipe).
        Self { enabled: false, fingers: 2, sensitivity: 1.5, activation_mm: 3.0 }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ScrollMode {
    /// Release movement in whole wheel notches (120 units). Apps treat a
    /// notch as "scroll a few lines"; this is the classic mouse-wheel feel.
    Notches,
    /// Release every high-resolution step as it arrives (1/10 notch). The
    /// default: smooth in browsers and GTK/Qt apps; terminals and some
    /// toolkits only understand notches and scroll faster.
    Smooth,
}

/// One-finger scrolling (the wheel events the kernel driver synthesises).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Scroll {
    /// Hold the first wheel events of every touch until the net movement
    /// clearly points one way, dropping the opposite-direction part. Removes
    /// the short backwards jump a scroll often starts with (the fingertip
    /// rolls on the shell as it lands).
    pub direction_debounce: bool,
    /// Net movement, in high-resolution wheel units (120 = one notch),
    /// needed before the direction is decided and scrolling starts.
    pub debounce_units: i32,
    /// How movement is released once the direction is decided.
    pub mode: ScrollMode,
    /// Multiplier on the scroll distance (1.0 = as the kernel driver
    /// reports it, one notch per ~5.5 mm of finger travel). The default
    /// gives about one notch per 1.4 mm.
    pub speed: f64,
    /// Extra distance for fast finger movement, on top of `speed`: the gain
    /// ramps smoothly from 1 at a slow drag (150 mm/s) to `1 + acceleration`
    /// at a hard flick (1000 mm/s and above). 0 turns it off.
    pub acceleration: f64,
    /// Keep scrolling after the finger lifts while moving, slowing down the
    /// way macOS does; touching the mouse again stops it.
    pub momentum: bool,
    /// Fraction of the speed kept every millisecond while coasting. 0.998 is
    /// Apple's documented deceleration rate (about two seconds from a hard
    /// flick to a stop); 0.99 is their "fast" rate, stopping in half a second.
    pub momentum_decay: f64,
}

impl Default for Scroll {
    fn default() -> Self {
        Self {
            direction_debounce: true,
            debounce_units: 40,
            mode: ScrollMode::Smooth,
            speed: 4.0,
            acceleration: 0.5,
            momentum: true,
            momentum_decay: 0.998,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Taps {
    /// Max duration of a touch to count as a tap.
    pub tap_max_ms: u64,
    /// Max finger travel during a tap, in the driver's millimetres (26 units
    /// each across the mouse). Taps recorded on this mouse move 2-10 units;
    /// 5 mm is 130 units, the same limit as the MouseTouch Bridge card.
    pub tap_max_mm: f64,
    /// Max finger speed (mm/s) just before lifting. A tapping finger comes to
    /// rest before it leaves; a scroll flick is still moving.
    pub tap_max_lift_speed: f64,
    /// Longest pause between two taps of a double tap: from the first one
    /// lifting to the second one touching. macOS takes up to ~160 ms on this
    /// mouse and never 190 ms or more.
    pub double_tap_ms: u64,
}

impl Default for Taps {
    fn default() -> Self {
        Self {
            tap_max_ms: 400,
            tap_max_mm: 5.0,
            tap_max_lift_speed: 80.0,
            double_tap_ms: 175,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GestureKind {
    Swipe,
    Tap,
    DoubleTap,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SwipeDir {
    Left,
    Right,
    Up,
    Down,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Action {
    /// Show the workspaces with the shortcut the desktop has for it (read
    /// from the desktop's settings, follows changes).
    Workspaces,
    /// Show the installed applications (COSMIC App Library, GNOME app grid,
    /// KDE launcher), same way.
    Apps,
    /// Key combination, e.g. "super+w", "ctrl+alt+right". Several combos
    /// separated by commas are pressed in sequence ("ctrl+equal,ctrl+equal").
    Key { combo: String },
    /// Alternate between two key sequences, remembered per focused app:
    /// first trigger sends `on`, the next one `off`.
    Toggle { on: String, off: String },
    /// Walk through several key sequences, one per trigger, wrapping around;
    /// position remembered per focused app. Used for smart zoom levels.
    Cycle { steps: Vec<String> },
    /// Mouse button click: "left", "right" or "middle".
    Button { button: String },
    /// Shell command, run with `sh -c`.
    Command { command: String },
}

/// A discrete gesture: fires its action once.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GestureRule {
    pub kind: GestureKind,
    pub fingers: u8,
    /// Only for `swipe`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub direction: Option<SwipeDir>,
    pub action: Action,
    /// Only fire when the focused window's app id contains this text
    /// (case-insensitive), e.g. "firefox". Rules with `app` win over generic
    /// ones. Needs a compositor exposing toplevel info (COSMIC, KDE, Sway,
    /// Hyprland); see focus.rs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app: Option<String>,
    #[serde(default = "default_true")]
    pub enabled: bool,
}

fn default_true() -> bool {
    true
}

impl Default for Config {
    fn default() -> Self {
        Self {
            version: CONFIG_VERSION,
            general: General::default(),
            workspace_swipe: WorkspaceSwipe::default(),
            pinch: Pinch::default(),
            scroll: Scroll::default(),
            taps: Taps::default(),
            gestures: vec![
                GestureRule {
                    kind: GestureKind::DoubleTap,
                    fingers: 2,
                    direction: None,
                    action: Action::Workspaces,
                    app: None,
                    enabled: true,
                },
                GestureRule {
                    kind: GestureKind::Tap,
                    fingers: 3,
                    direction: None,
                    action: Action::Apps,
                    app: None,
                    enabled: true,
                },
            ],
        }
    }
}

pub fn default_path() -> PathBuf {
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .unwrap_or_else(|| {
            let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| "/".into());
            home.join(".config")
        });
    base.join("mousetouch").join("config.toml")
}

pub fn load(path: &Path) -> Result<Config> {
    let text = fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
    let mut cfg: Config = toml::from_str(&text).with_context(|| format!("parsing {}", path.display()))?;
    migrate(&mut cfg);
    Ok(cfg)
}

/// Bring a config written by an older version up to date (in memory; the
/// file is rewritten only when the settings app saves).
pub fn migrate(cfg: &mut Config) {
    if cfg.version < 2 && cfg.workspace_swipe.axis == Axis::Horizontal {
        // Up to 0.1.12 every new file got "horizontal", so it is the old
        // default rather than a choice: detect instead. Where the desktop is
        // horizontal nothing changes; with COSMIC's vertical layout the
        // swipe could never have worked.
        cfg.workspace_swipe.axis = Axis::Auto;
    }
    if cfg.version < 3 {
        // Up to 0.1.16 these were looser, and the double-tap window ran from
        // lift to lift. A value still at its old default was never a choice:
        // take the ones measured on macOS. Values someone changed are kept.
        if cfg.workspace_swipe.activation_mm == 2.0 {
            cfg.workspace_swipe.activation_mm = 9.0;
        }
        if cfg.taps.tap_max_mm == 15.0 {
            cfg.taps.tap_max_mm = 5.0;
        }
        if cfg.taps.double_tap_ms == 500 {
            cfg.taps.double_tap_ms = 175;
        }
    }
    if cfg.version < 4 {
        // Up to 0.1.16 the scroll ran at the kernel driver's own rate, a
        // quarter of what the same finger travel gives on macOS, and the
        // pinch was on. Again only values still at their old defaults move.
        if cfg.scroll.speed == 1.0 {
            cfg.scroll.speed = 4.0;
        }
        if cfg.pinch.enabled && cfg.pinch.fingers == 2 && cfg.pinch.sensitivity == 1.5 && cfg.pinch.activation_mm == 3.0 {
            cfg.pinch.enabled = false;
        }
    }
    cfg.version = CONFIG_VERSION;
}

/// Load the config, writing a commented default file if none exists.
pub fn load_or_create(path: &Path) -> Result<Config> {
    if !path.exists() {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let cfg = Config::default();
        fs::write(path, to_toml(&cfg)?)?;
        log::info!("wrote default config to {}", path.display());
        return Ok(cfg);
    }
    load(path)
}

pub fn to_toml(cfg: &Config) -> Result<String> {
    let body = toml::to_string_pretty(cfg)?;
    Ok(format!(
        "# mousetouch configuration\n\
         # Edit by hand or with `mousetouch-settings`. The daemon reloads on save.\n\n{body}"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn desktop_actions_and_auto_fingers_round_trip() {
        let text = to_toml(&Config::default()).unwrap();
        assert!(text.contains("type = \"workspaces\""), "{text}");
        assert!(text.contains("type = \"apps\""), "{text}");
        assert!(!text.contains("synthetic_fingers"), "{text}");
        let back: Config = toml::from_str(&text).unwrap();
        assert!(matches!(back.gestures[0].action, Action::Workspaces));
        assert_eq!(back.workspace_swipe.synthetic_fingers, None);
        let old: Config = toml::from_str("[workspace_swipe]\nsynthetic_fingers = 3\n").unwrap();
        assert_eq!(old.workspace_swipe.synthetic_fingers, Some(3));
    }

    #[test]
    fn axis_defaults_to_auto_and_old_horizontal_migrates() {
        let text = to_toml(&Config::default()).unwrap();
        assert!(text.contains(&format!("version = {CONFIG_VERSION}")), "{text}");
        assert!(text.contains("axis = \"auto\""), "{text}");
        // 0.1.12 wrote no version and axis = "horizontal" by default.
        let mut old: Config = toml::from_str("[workspace_swipe]\naxis = \"horizontal\"\n").unwrap();
        assert_eq!(old.version, 0);
        migrate(&mut old);
        assert_eq!(old.workspace_swipe.axis, Axis::Auto);
        // Choices other than the old default are kept...
        let mut vertical: Config = toml::from_str("[workspace_swipe]\naxis = \"vertical\"\n").unwrap();
        migrate(&mut vertical);
        assert_eq!(vertical.workspace_swipe.axis, Axis::Vertical);
        // ...and so is "horizontal" picked in a current file.
        let mut picked: Config = toml::from_str("version = 2\n[workspace_swipe]\naxis = \"horizontal\"\n").unwrap();
        migrate(&mut picked);
        assert_eq!(picked.workspace_swipe.axis, Axis::Horizontal);
        assert_eq!(Axis::Auto.resolve(Axis::Vertical), Axis::Vertical);
        assert_eq!(Axis::Horizontal.resolve(Axis::Vertical), Axis::Horizontal);
    }

    #[test]
    fn old_scroll_speed_and_pinch_defaults_migrate() {
        let d = Config::default();
        assert_eq!((d.scroll.speed, d.pinch.enabled), (4.0, false));
        // A version 3 file with the old defaults spelled out.
        let mut old: Config =
            toml::from_str("version = 3\n[scroll]\nspeed = 1.0\n[pinch]\nenabled = true\nsensitivity = 1.5\nactivation_mm = 3.0\n").unwrap();
        migrate(&mut old);
        assert_eq!((old.version, old.scroll.speed, old.pinch.enabled), (CONFIG_VERSION, 4.0, false));
        // Values someone changed are kept, and so is a pinch they tuned.
        let mut tuned: Config = toml::from_str("version = 3\n[scroll]\nspeed = 1.5\n[pinch]\nenabled = true\nsensitivity = 2.0\n").unwrap();
        migrate(&mut tuned);
        assert_eq!((tuned.scroll.speed, tuned.pinch.enabled), (1.5, true));
        // A current file that turns the pinch on is a choice.
        let mut on: Config = toml::from_str("version = 4\n[scroll]\nspeed = 1.0\n[pinch]\nenabled = true\n").unwrap();
        migrate(&mut on);
        assert_eq!((on.scroll.speed, on.pinch.enabled), (1.0, true));
    }

    #[test]
    fn missing_gesture_key_means_the_defaults() {
        let cfg: Config = toml::from_str("[scroll]\nspeed = 1.5\n").unwrap();
        assert_eq!(cfg.gestures.len(), 2);
    }

    #[test]
    fn empty_gesture_list_means_none() {
        // What mousetouch-settings writes after the last gesture is removed.
        let cfg: Config = toml::from_str("gesture = []\n\n[scroll]\nspeed = 1.5\n").unwrap();
        assert!(cfg.gestures.is_empty());
        let cfg: Config = toml::from_str(&to_toml(&cfg).unwrap()).unwrap();
        assert!(cfg.gestures.is_empty(), "round trip through to_toml keeps it empty");
    }
}
