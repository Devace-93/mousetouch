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

mod a11y;
mod autostart;
mod ipc;
mod logfile;
mod serial;
mod settings;
mod shortcut;
mod start;

use anyhow::Result;
use std::time::{Duration, Instant};

const USAGE: &str = "\
mousetouch [OPTIONS] [COMMAND]

Commands:
  run            Listen to the MouseTouch Bridge card (default)
  settings       Open the settings window (`settings demo`: made-up data, no card)
  status         Print the card's status line
  autostart on|off
                 Start (or stop starting) `run` when you sign in to Windows
  shortcut on|off
                 Add (or remove) MouseTouch in the Start menu; it opens the settings
  start-menu     Open the Start menu on the monitor the pointer is on (testing)

Options:
  -v, --verbose  Debug logging
  -V, --version  Print the version
  -h, --help     Show this help";

/// Gestures this program takes over from the card (bits of `host <mask>`).
const HOST_TAP3: u32 = 0x01;
/// Someone is watching (the settings app): the card also reports fingers and wheel.
const HOST_MON: u32 = 0x02;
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
    let mut logger = env_logger::Builder::from_env(env_logger::Env::default().default_filter_or(if verbose { "debug" } else { "info" }));
    logger.format_timestamp_millis();
    if cmd == "run" {
        // Started at sign-in there is no terminal to print to, and "it did not
        // work after a restart" has to be answerable afterwards.
        match logfile::open() {
            Ok(file) => {
                logger.target(env_logger::Target::Pipe(Box::new(logfile::Tee(file))));
            }
            Err(e) => eprintln!("no log file: {e:#}"),
        }
    }
    logger.init();
    if cmd == "run" {
        log::info!("mousetouch {} started", env!("CARGO_PKG_VERSION"));
    }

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
        "settings" => settings::run(rest.first().map_or(false, |a| a == "demo")),
        "start-menu" => start::open_at_pointer().map(|how| log::debug!("Start menu ({how})")),
        "shortcut" => match rest.first().map(String::as_str) {
            Some("on") => {
                println!("added to the Start menu: {}", shortcut::create()?.display());
                Ok(())
            }
            Some("off") => {
                shortcut::remove()?;
                println!("removed from the Start menu");
                Ok(())
            }
            _ => anyhow::bail!("shortcut on|off"),
        },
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
    let hub = ipc::Hub::start();
    let mut announced = false;
    loop {
        match serial::open_bridge() {
            Ok(port) => {
                log::info!("card on {}", port.name());
                announced = false;
                if let Some(hub) = &hub {
                    hub.set_card(Some(port.name()));
                }
                if let Err(e) = serve(port, hub.as_deref()) {
                    log::warn!("card gone: {e:#}");
                }
                if let Some(hub) = &hub {
                    hub.set_card(None);
                }
            }
            Err(e) => {
                if !announced {
                    log::info!("waiting for the card ({e:#})");
                    announced = true;
                }
            }
        }
        if let Some(hub) = &hub {
            hub.take_commands(); // nobody to give them to
            hub.ping();
        }
        // Often: looking costs a registry read and a failed open, and a card that
        // was just plugged in (or is replugging itself after a change of mode)
        // should not wait for us.
        std::thread::sleep(Duration::from_millis(300));
    }
}

fn serve(mut port: serial::Port, hub: Option<&ipc::Hub>) -> Result<()> {
    let mut last_beat: Option<Instant> = None;
    let mut last_mask = 0;
    // A card that was last used on Linux describes its touchpad for Linux
    // (firmware 0.17+, `os`): ask, and put it back to Windows if so.
    port.write_line("status")?;
    loop {
        let watched = hub.map_or(false, |h| h.has_watchers());
        let mask = HOST_TAP3 | if watched { HOST_MON } else { 0 };
        if mask != last_mask || last_beat.map_or(true, |t| t.elapsed() >= HEARTBEAT) {
            port.write_line(&format!("host {mask}"))?;
            if let Some(hub) = hub {
                hub.ping();
            }
            last_beat = Some(Instant::now());
            last_mask = mask;
        }
        if let Some(hub) = hub {
            for command in hub.take_commands() {
                log::debug!("> {command}");
                port.write_line(&command)?;
            }
        }
        let Some(line) = port.read_line()? else { continue };
        log::debug!("< {line}");
        if let Some(hub) = hub {
            hub.card_line(&line);
        }
        if line.starts_with("STATUS ") && line.split(' ').any(|field| field == "os=linux") {
            log::info!("the card was set up for Linux: switching it to Windows (it re-plugs its USB side)");
            port.write_line("os windows")?;
        }
        if line == "EV tap3" {
            match start::open_at_pointer() {
                Ok(how) => log::info!("3-finger tap: Start menu ({how})"),
                Err(e) => log::warn!("3-finger tap: Start menu failed: {e:#}"),
            }
        }
    }
}
