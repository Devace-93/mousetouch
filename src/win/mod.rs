//! Windows companion to the MouseTouch Bridge card.
//!
//! The card pairs the mouse and recognizes the gestures itself, and shows up as
//! a plain USB mouse + keyboard + touchpad, so Windows needs no driver. What a
//! USB device cannot know is the state of the desktop. This program listens on
//! the card's serial port and does those parts: today, opening the Start menu
//! on the monitor the pointer is on (the Windows key always opens it on the
//! primary one).
//!
//! While this runs it tells the card every couple of seconds which gestures it
//! handles (`host <mask>`); the card then reports them (`EV ...`) instead of
//! pressing a key. If this program stops, the card goes back to the key by
//! itself within a few seconds.

mod autostart;
mod serial;
mod start;

use anyhow::Result;
use std::time::{Duration, Instant};

const USAGE: &str = "\
mousetouch [OPTIONS] [COMMAND]

Commands:
  run            Listen to the MouseTouch Bridge card (default)
  status         Print the card's status line
  autostart on|off
                 Start (or stop starting) `run` when you sign in to Windows
  start-menu     Open the Start menu on the monitor the pointer is on (testing)

Options:
  -v, --verbose  Debug logging
  -V, --version  Print the version
  -h, --help     Show this help";

/// Gestures this program takes over from the card (bits of `host <mask>`).
const HOST_TAP3: u32 = 0x01;
/// The card forgets the takeover after 5 s without hearing it again.
const HEARTBEAT: Duration = Duration::from_secs(2);

pub fn main() -> Result<()> {
    autostart::attach_console();
    start::dpi_aware();
    let mut verbose = false;
    let mut cmd = String::from("run");
    let mut rest: Vec<String> = Vec::new();
    for a in std::env::args().skip(1) {
        match a.as_str() {
            "-v" | "--verbose" => verbose = true,
            "-h" | "--help" => {
                println!("{USAGE}");
                return Ok(());
            }
            "-V" | "--version" => {
                println!("mousetouch {}", env!("CARGO_PKG_VERSION"));
                return Ok(());
            }
            other if other.starts_with('-') => anyhow::bail!("unknown option {other}\n{USAGE}"),
            other if cmd != "run" || !rest.is_empty() => rest.push(other.to_string()),
            other => cmd = other.to_string(),
        }
    }
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or(if verbose { "debug" } else { "info" }))
        .format_timestamp_millis()
        .init();

    match cmd.as_str() {
        "run" => run(),
        "status" => {
            let mut port = serial::open_bridge()?;
            port.write_line("status")?;
            let deadline = Instant::now() + Duration::from_secs(2);
            while Instant::now() < deadline {
                if let Some(line) = port.read_line()? {
                    if line.starts_with("STATUS") {
                        println!("{line}");
                        return Ok(());
                    }
                }
            }
            anyhow::bail!("the card did not answer")
        }
        "start-menu" => start::open_at_pointer(),
        "autostart" => match rest.first().map(String::as_str) {
            Some("on") => {
                let command = autostart::enable()?;
                println!("starts at sign-in: {command}");
                Ok(())
            }
            Some("off") => {
                autostart::disable()?;
                println!("no longer starts at sign-in");
                Ok(())
            }
            _ => anyhow::bail!("autostart on|off"),
        },
        other => anyhow::bail!("unknown command {other}\n{USAGE}"),
    }
}

/// Serve the card for as long as it is plugged in, and wait for it when it is not.
fn run() -> Result<()> {
    let mut announced = false;
    loop {
        match serial::open_bridge() {
            Ok(port) => {
                log::info!("card on {}", port.name());
                announced = false;
                if let Err(e) = serve(port) {
                    log::warn!("card gone: {e:#}");
                }
            }
            Err(e) => {
                if !announced {
                    log::info!("waiting for the card ({e:#})");
                    announced = true;
                }
            }
        }
        std::thread::sleep(Duration::from_secs(2));
    }
}

fn serve(mut port: serial::Port) -> Result<()> {
    let mut last_beat: Option<Instant> = None;
    loop {
        if last_beat.map_or(true, |t| t.elapsed() >= HEARTBEAT) {
            port.write_line(&format!("host {HOST_TAP3}"))?;
            last_beat = Some(Instant::now());
        }
        let Some(line) = port.read_line()? else { continue };
        log::debug!("< {line}");
        if line == "EV tap3" {
            if let Err(e) = start::open_at_pointer() {
                log::warn!("start menu: {e:#}");
            }
        }
    }
}
