//! The same loop as on a microcontroller, with the computer's sockets.

use std::io::{ErrorKind, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::time::{Duration, Instant};

use mcp_device::device::Device;
use mcp_embedded::http::{Config, Progress, Receiver, TOKEN_WITHIN_MS, answer, refuse};

use crate::{Host, STATE};

const CONNECTIONS: usize = 4;
const TIMEOUT: Duration = Duration::from_secs(10);
const PAUSE: Duration = Duration::from_millis(2);

struct Connection {
    stream: TcpStream,
    request: Receiver<8192>,
    answered: bool,
    /// What is left to send.
    response: Vec<u8>,
    since: Instant,
}

/// Serve over HTTP until the listener fails. `tick` runs before each poll with
/// the current time. Device events are logged to stderr.
pub fn serve_http<D: Device>(
    mut host: Host<D>,
    listener: &TcpListener,
    config: &Config<'_>,
    mut tick: impl FnMut(&mut D, u64),
) -> std::io::Result<()> {
    listener.set_nonblocking(true)?;
    let start = Instant::now();
    let mut connections: Vec<Connection> = Vec::new();
    loop {
        let now = start.elapsed().as_millis() as u64;
        tick(host.device_mut(), now);
        host.housekeeping(now);
        // Others wait in the system's queue until there is room.
        if connections.len() < CONNECTIONS {
            match listener.accept() {
                Ok((stream, _)) => {
                    stream.set_nonblocking(true)?;
                    connections.push(Connection {
                        stream,
                        request: Receiver::new(),
                        answered: false,
                        response: Vec::new(),
                        since: Instant::now(),
                    });
                }
                Err(e) if e.kind() == ErrorKind::WouldBlock => {}
                Err(e) if e.kind() == ErrorKind::ConnectionAborted => {}
                Err(e) => return Err(e),
            }
        }
        connections.retain_mut(|connection| {
            connection.since.elapsed() < connection.limit()
                && match connection.advance(&mut host, config, now) {
                    Ok(open) => open,
                    Err(e) => e.kind() == ErrorKind::WouldBlock,
                }
        });
        std::thread::sleep(PAUSE);
    }
}

impl Connection {
    fn limit(&self) -> Duration {
        if self.request.accepted() {
            TIMEOUT
        } else {
            Duration::from_millis(TOKEN_WITHIN_MS)
        }
    }

    /// Read or write what is possible now. Returns whether there is more to do.
    fn advance<D: Device>(
        &mut self,
        host: &mut Host<D>,
        config: &Config<'_>,
        now: u64,
    ) -> std::io::Result<bool> {
        while !self.answered {
            let n = self.stream.read(self.request.space())?;
            if n == 0 {
                return Ok(false);
            }
            self.response = match self.request.received(n, config) {
                Progress::More => continue,
                Progress::Ready => {
                    answer(&mut host.0, &self.request, now, &mut [0; STATE]).to_string()
                }
                Progress::Refused(status) => refuse(status).to_string(),
            }
            .into_bytes();
            self.answered = true;
        }
        if !self.response.is_empty() {
            while !self.response.is_empty() {
                let n = self.stream.write(&self.response)?;
                self.response.drain(..n);
            }
            self.stream.shutdown(std::net::Shutdown::Write)?;
        }
        // Closing with unread data would reset the connection, and the client
        // could lose the response. So wait until it closes its side.
        Ok(self.stream.read(&mut [0; 8192])? > 0)
    }
}
