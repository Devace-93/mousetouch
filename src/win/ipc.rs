//! Door for the settings window.
//!
//! Only one program can hold the card's serial port, and that is this one, so
//! the settings window (`mousetouch settings`, settings.rs) talks to the card
//! through here: a very small HTTP server that listens on this computer only.
//! It is the Windows counterpart of the daemon's Unix socket on Linux.
//!
//! ```text
//! GET  /state       {"version", "card", "autostart", "log"}
//! GET  /events      server-sent events, one JSON object each:
//!                     {"t":"card","port":"COM7"}   the card is plugged in
//!                     {"t":"card_lost"}
//!                     {"t":"line","s":"STATUS ..."} one line the card printed
//! POST /cmd         body = one line: a card command (see `ALLOWED`), or
//!                   `app autostart on|off`, `app open-log`
//! ```
//!
//! Requests must name this server as their host and a POST must carry this
//! server as its origin, which a web site open in a browser cannot do: only
//! the settings window can drive the card.

use super::{autostart, logfile};
use serde_json::json;
use std::io::{Read, Write};
use std::net::{Ipv4Addr, TcpListener, TcpStream};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// Loopback only.
pub const PORT: u16 = 47613;

/// Card commands the settings window may send. Nothing that reflashes or freezes the card.
const ALLOWED: [&str; 13] =
    ["status", "settings", "scroll", "momentum", "axis", "guard", "gain", "scan", "pair", "connect", "disconnect", "reconnect", "ver"];

pub fn port() -> u16 {
    // Testing: a second copy next to the installed one.
    std::env::var("MOUSETOUCH_UI_PORT").ok().and_then(|p| p.parse().ok()).unwrap_or(PORT)
}

pub struct Hub {
    /// Open `/events` streams.
    watchers: Mutex<Vec<TcpStream>>,
    /// Port name while the card is plugged in.
    card: Mutex<Option<String>>,
    commands: Mutex<Receiver<String>>,
}

impl Hub {
    /// `None` when the port is taken (another copy of this program is running).
    pub fn start() -> Option<Arc<Hub>> {
        let listener = match TcpListener::bind((Ipv4Addr::LOCALHOST, port())) {
            Ok(l) => l,
            Err(e) => {
                log::warn!("the settings window will not work (port {}: {e})", port());
                return None;
            }
        };
        let (tx, rx) = channel();
        let hub = Arc::new(Hub { watchers: Mutex::new(Vec::new()), card: Mutex::new(None), commands: Mutex::new(rx) });
        let accept_hub = Arc::clone(&hub);
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let (hub, tx) = (Arc::clone(&accept_hub), tx.clone());
                std::thread::spawn(move || hub.answer(stream, tx));
            }
        });
        Some(hub)
    }

    fn answer(&self, mut stream: TcpStream, tx: Sender<String>) {
        let _ = stream.set_nodelay(true);
        let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
        // A window that stops reading is dropped instead of stalling the card loop.
        let _ = stream.set_write_timeout(Some(Duration::from_millis(500)));
        let Some(request) = Request::read(&mut stream) else { return };
        let here = [format!("127.0.0.1:{}", port()), format!("localhost:{}", port())];
        if !here.contains(&request.header("host").to_string()) {
            return respond(&mut stream, "403 Forbidden", "text/plain", "");
        }
        let path = request.path.split('?').next().unwrap_or("");
        match (request.method.as_str(), path) {
            ("GET", "/state") => respond(&mut stream, "200 OK", "application/json", &self.state().to_string()),
            ("GET", "/events") => {
                let head = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nCache-Control: no-store\r\n\r\n";
                let first = match self.card.lock().unwrap().as_deref() {
                    Some(port) => json!({"t": "card", "port": port}),
                    None => json!({"t": "card_lost"}),
                };
                if stream.write_all(format!("{head}data: {first}\n\n").as_bytes()).is_ok() {
                    self.watchers.lock().unwrap().push(stream);
                    log::debug!("settings window connected");
                }
            }
            ("POST", "/cmd") => {
                let from_page = here.iter().any(|h| request.header("origin") == format!("http://{h}"));
                if !from_page {
                    return respond(&mut stream, "403 Forbidden", "text/plain", "");
                }
                let line = request.body.trim();
                let word = line.split_whitespace().next().unwrap_or("");
                let result = if word == "app" {
                    app_command(line)
                } else if ALLOWED.contains(&word) && line.len() < 120 && !line.contains(['\r', '\n']) {
                    tx.send(line.to_string()).map_err(|e| anyhow::anyhow!("{e}"))
                } else {
                    Err(anyhow::anyhow!("not allowed: {word}"))
                };
                match result {
                    Ok(()) => respond(&mut stream, "200 OK", "application/json", &self.state().to_string()),
                    Err(e) => respond(&mut stream, "400 Bad Request", "text/plain", &format!("{e:#}")),
                }
            }
            _ => respond(&mut stream, "404 Not Found", "text/plain", ""),
        }
    }

    fn state(&self) -> serde_json::Value {
        json!({
            "version": env!("CARGO_PKG_VERSION"),
            "card": *self.card.lock().unwrap(),
            "autostart": autostart::is_enabled(),
            "log": logfile::path().map(|p| p.display().to_string()).unwrap_or_default(),
        })
    }

    pub fn has_watchers(&self) -> bool {
        !self.watchers.lock().unwrap().is_empty()
    }

    fn send(&self, text: &str) {
        let mut watchers = self.watchers.lock().unwrap();
        watchers.retain_mut(|w| w.write_all(text.as_bytes()).is_ok());
    }

    /// Finds out which windows were closed (a write to them fails).
    pub fn ping(&self) {
        self.send(": ping\n\n");
    }

    /// The card appeared on `port`, or went away.
    pub fn set_card(&self, port: Option<&str>) {
        *self.card.lock().unwrap() = port.map(str::to_string);
        self.send(&match port {
            Some(port) => format!("data: {}\n\n", json!({"t": "card", "port": port})),
            None => format!("data: {}\n\n", json!({"t": "card_lost"})),
        });
    }

    /// A line the card printed.
    pub fn card_line(&self, line: &str) {
        if self.has_watchers() {
            self.send(&format!("data: {}\n\n", json!({"t": "line", "s": line})));
        }
    }

    /// Card commands the page sent since the last call.
    pub fn take_commands(&self) -> Vec<String> {
        self.commands.lock().unwrap().try_iter().collect()
    }
}

/// `app ...`: things about this program rather than the card.
fn app_command(line: &str) -> anyhow::Result<()> {
    match line {
        "app autostart on" => autostart::enable().map(|_| ()),
        "app autostart off" => autostart::disable(),
        "app open-log" => {
            std::process::Command::new("explorer.exe").arg(logfile::path()?).spawn()?;
            Ok(())
        }
        _ => anyhow::bail!("unknown: {line}"),
    }
}

fn respond(stream: &mut TcpStream, status: &str, kind: &str, body: &str) {
    let head = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n",
        body.len()
    );
    let _ = stream.write_all(head.as_bytes()).and_then(|_| stream.write_all(body.as_bytes()));
}

struct Request {
    method: String,
    path: String,
    headers: Vec<(String, String)>,
    body: String,
}

impl Request {
    /// Enough HTTP for a browser on the same computer; anything odd is dropped.
    fn read(stream: &mut TcpStream) -> Option<Request> {
        let mut data = Vec::new();
        let mut buf = [0u8; 2048];
        let head_end = loop {
            if let Some(at) = data.windows(4).position(|w| w == b"\r\n\r\n") {
                break at;
            }
            if data.len() > 16 * 1024 {
                return None;
            }
            match stream.read(&mut buf) {
                Ok(n) if n > 0 => data.extend_from_slice(&buf[..n]),
                _ => return None,
            }
        };
        let head = String::from_utf8_lossy(&data[..head_end]).to_string();
        let mut lines = head.split("\r\n");
        let mut first = lines.next()?.split(' ');
        let (method, path) = (first.next()?.to_string(), first.next()?.to_string());
        let headers: Vec<(String, String)> = lines
            .filter_map(|l| l.split_once(':'))
            .map(|(k, v)| (k.trim().to_ascii_lowercase(), v.trim().to_string()))
            .collect();
        let length: usize = headers.iter().find(|(k, _)| k == "content-length").and_then(|(_, v)| v.parse().ok()).unwrap_or(0);
        if length > 4096 {
            return None;
        }
        let mut body = data[head_end + 4..].to_vec();
        while body.len() < length {
            match stream.read(&mut buf) {
                Ok(n) if n > 0 => body.extend_from_slice(&buf[..n]),
                _ => return None,
            }
        }
        body.truncate(length);
        Some(Request { method, path, headers, body: String::from_utf8_lossy(&body).to_string() })
    }

    fn header(&self, name: &str) -> &str {
        self.headers.iter().find(|(k, _)| k == name).map_or("", |(_, v)| v.as_str())
    }
}
