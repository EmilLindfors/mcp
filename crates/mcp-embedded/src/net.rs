//! Streamable HTTP on `embassy-net`, for boards with WiFi or Ethernet.

use core::cell::RefCell;

use embassy_net::Stack;
use embassy_net::tcp::{Error, TcpSocket};
use embassy_time::{Duration, Timer, with_timeout};
use mcp_device::device::Device;

use crate::http::{Config, Progress, Receiver, answer, refuse};
use crate::{Server, fill};

/// The memory to serve one client at a time. Use one for each client that
/// should be served at the same time, each in its own task.
///
/// `REQUEST` is the largest request with its headers, and `STATE` the largest
/// state that the device writes.
pub struct Connection<const REQUEST: usize, const STATE: usize> {
    request: Receiver<REQUEST>,
    state: [u8; STATE],
    rx: [u8; 1024],
    tx: [u8; 1460],
}

impl<const REQUEST: usize, const STATE: usize> Default for Connection<REQUEST, STATE> {
    fn default() -> Self {
        Self::new()
    }
}

impl<const REQUEST: usize, const STATE: usize> Connection<REQUEST, STATE> {
    /// Empty buffers.
    pub const fn new() -> Self {
        Self {
            request: Receiver::new(),
            state: [0; STATE],
            rx: [0; 1024],
            tx: [0; 1460],
        }
    }

    /// Serve one client after another. Each has `timeout` for its request and
    /// the response together. `now_ms` is the clock that the device is also
    /// polled with.
    ///
    /// The server is borrowed only while it handles a request, never while
    /// this waits for the network.
    pub async fn serve<D: Device>(
        &mut self,
        stack: Stack<'_>,
        port: u16,
        timeout: Duration,
        config: &Config<'_>,
        server: &RefCell<Server<D>>,
        now_ms: fn() -> u64,
    ) -> ! {
        loop {
            let mut socket = TcpSocket::new(stack, &mut self.rx, &mut self.tx);
            if socket.accept(port).await.is_err() {
                Timer::after_millis(100).await;
                continue;
            }
            self.request.clear();
            let exchange = exchange(
                &mut socket,
                &mut self.request,
                &mut self.state,
                config,
                server,
                now_ms,
            );
            // Whatever went wrong, the client is gone.
            let _ = with_timeout(timeout, exchange).await;
        }
    }
}

/// Receive one request, answer it and close the connection.
async fn exchange<D: Device, const N: usize>(
    socket: &mut TcpSocket<'_>,
    request: &mut Receiver<N>,
    state: &mut [u8],
    config: &Config<'_>,
    server: &RefCell<Server<D>>,
    now_ms: fn() -> u64,
) -> Result<(), Error> {
    let response = loop {
        let n = socket.read(request.space()).await?;
        if n == 0 {
            return Ok(());
        }
        match request.received(n, config) {
            Progress::More => {}
            Progress::Ready => break answer(&mut server.borrow_mut(), request, now_ms(), state),
            Progress::Refused(status) => break refuse(status),
        }
    };
    let mut sent = 0;
    loop {
        let n = socket
            .write_with(|space| {
                let n = fill(&response, sent, space);
                (n, n)
            })
            .await?;
        if n == 0 {
            break;
        }
        sent += n;
    }
    socket.close();
    // Closing with unread data would reset the connection, and the client
    // could lose the response. So wait until it closes its side.
    while socket.read(&mut [0; 64]).await? > 0 {}
    socket.flush().await
}
