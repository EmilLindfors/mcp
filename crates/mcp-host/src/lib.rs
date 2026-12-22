//! # mcp-host
//!
//! Runs an [`mcp_embedded::Server`] on a computer: over stdio, or over HTTP
//! for a device that is reached through the network. The protocol itself is in
//! `mcp-embedded`, so a computer and a microcontroller give the same answers.

mod http;

use std::io::{BufRead, Write};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use mcp_device::device::Device;
use mcp_embedded::Server;
pub use mcp_embedded::http::{Access, Config};
pub use mcp_embedded::{LEGACY, MODERN, STATE_URI};
use serde_json::Value;

pub use http::serve_http;

/// Room for the state that a device writes.
const STATE: usize = 8 * 1024;

/// An MCP host for one device.
pub struct Host<D>(Server<D>);

impl<D: Device> Host<D> {
    /// Wrap a device.
    pub fn new(device: D) -> Self {
        let random = |bytes: &mut [u8]| getrandom::fill(bytes).expect("OS randomness");
        Host(Server::new(device, random))
    }

    /// The wrapped device.
    pub fn device_mut(&mut self) -> &mut D {
        self.0.device_mut()
    }

    /// Run device housekeeping. Returns `(event, payload)` when something happened.
    pub fn poll(&mut self, now_ms: u64) -> Option<(&'static str, Value)> {
        let mut s = String::new();
        let name = self.device_mut().poll(now_ms, &mut s)?;
        Some((name, serde_json::from_str(&s).unwrap_or(Value::String(s))))
    }

    /// Handle one JSON-RPC message. Returns the response, or `None` for a
    /// notification.
    pub fn handle(&mut self, message: &Value, now_ms: u64) -> Option<Value> {
        let reply = self.handle_line(&message.to_string(), now_ms)?;
        Some(serde_json::from_str(&reply).expect("the server writes JSON"))
    }

    /// The same for a message as it was received.
    pub fn handle_line(&mut self, message: &str, now_ms: u64) -> Option<String> {
        let mut state = [0; STATE];
        let reply = self
            .0
            .handle(message.as_bytes(), None, now_ms, &mut state)?;
        Some(reply.to_string())
    }

    /// Poll the device until it has nothing to report. Events go to stderr.
    fn housekeeping(&mut self, now_ms: u64) {
        while let Some((name, payload)) = self.poll(now_ms) {
            // The reader of stderr may be gone. The device goes on.
            let _ = writeln!(std::io::stderr(), "[event] {name} {payload}");
        }
    }
}

/// Serve over stdin/stdout until stdin closes. `tick` runs before each poll
/// with the current time (simulations use it to schedule faults). Device
/// events are logged to stderr.
pub fn serve_stdio<D: Device>(mut host: Host<D>, mut tick: impl FnMut(&mut D, u64)) {
    let (tx, rx) = mpsc::channel::<String>();
    std::thread::spawn(move || {
        for line in std::io::stdin().lock().lines() {
            let Ok(l) = line else { break };
            if tx.send(l).is_err() {
                break;
            }
        }
    });
    let start = Instant::now();
    let mut stdout = std::io::stdout();
    loop {
        let now = start.elapsed().as_millis() as u64;
        tick(host.device_mut(), now);
        host.housekeeping(now);
        match rx.recv_timeout(Duration::from_millis(10)) {
            Ok(line) if line.trim().is_empty() => {}
            Ok(line) => {
                let now = start.elapsed().as_millis() as u64;
                if let Some(reply) = host.handle_line(&line, now) {
                    let _ = writeln!(stdout, "{reply}");
                    let _ = stdout.flush();
                }
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }
}
