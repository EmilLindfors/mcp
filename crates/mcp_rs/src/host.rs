//! Runs a [`Server`] on a computer: over stdio, or over HTTP for a device that is
//! reached through the network. A computer and a microcontroller give the same
//! answers.

mod http;

use std::io::{BufRead, Write};
use std::sync::mpsc;
use std::time::{Duration, Instant, SystemTime};

use mcp_device::device::Device;

use crate::Server;

pub use http::serve_http;

/// Room for the state that a device writes, and two pictures of up to 4 MB. Memory that
/// isn't used costs nothing.
const STATE: usize = 9 * 1024 * 1024;

/// An MCP host for one device.
pub struct Host<D>(Server<D>);

impl<D: Device> Host<D> {
    /// Wrap a device.
    pub fn new(device: D) -> Self {
        let random = |bytes: &mut [u8]| getrandom::fill(bytes).expect("OS randomness");
        let unix_time = || Some(SystemTime::UNIX_EPOCH.elapsed().ok()?.as_secs());
        Host(Server::new(device, random).with_clock(unix_time))
    }

    /// The wrapped device.
    pub fn device_mut(&mut self) -> &mut D {
        self.0.device_mut()
    }

    /// Poll the device. When something happened, returns the event's name and a
    /// JSON object that describes it. It's also kept for clients that ask for it.
    pub fn poll(&mut self, now_ms: u64) -> Option<(&'static str, String)> {
        let mut payload = String::new();
        let name = self.0.poll(now_ms, &mut payload)?;
        Some((name, payload))
    }

    /// Handle one JSON-RPC message. Returns the response, or `None` for a
    /// notification.
    pub fn handle_line(&mut self, message: &str, now_ms: u64) -> Option<String> {
        let mut state = vec![0; STATE];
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
