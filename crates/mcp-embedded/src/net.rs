//! Streamable HTTP on `embassy-net`, for boards with WiFi or Ethernet.

use core::cell::RefCell;

use embassy_net::Stack;
use embassy_net::tcp::{Error, TcpSocket};
use embassy_time::{Duration, Instant, Timer, with_deadline};
use mcp_device::device::Device;

use crate::http::{Config, Progress, Receiver, Response, TOKEN_WITHIN_MS, answer, refuse};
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
    /// the response together, but only [`TOKEN_WITHIN_MS`] to show that it has
    /// the token. `now_ms` is the clock that the device is also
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
        let stranger = timeout.min(Duration::from_millis(TOKEN_WITHIN_MS));
        loop {
            self.request.clear();
            let request = &mut self.request;
            let mut socket = TcpSocket::new(stack, &mut self.rx, &mut self.tx);
            // Or a client that vanishes while it connects would be waited for
            // forever.
            socket.set_timeout(Some(stranger));
            if socket.accept(port).await.is_err() {
                Timer::after_millis(10).await;
                continue;
            }
            let start = Instant::now();
            // Whatever goes wrong here, the client is gone.
            let greeting = greet(&mut socket, request, config);
            let Ok(Ok(true)) = with_deadline(start + stranger, greeting).await else {
                continue;
            };
            socket.set_timeout(Some(timeout));
            let exchange = async {
                receive(&mut socket, request, config).await?;
                let response = answer(&mut server.borrow_mut(), request, now_ms(), &mut self.state);
                finish(&mut socket, &response).await
            };
            let _ = with_deadline(start + timeout, exchange).await;
        }
    }
}

/// Read until the headers are accepted, or refuse them.
async fn greet<const N: usize>(
    socket: &mut TcpSocket<'_>,
    request: &mut Receiver<N>,
    config: &Config<'_>,
) -> Result<bool, Error> {
    while !request.accepted() {
        let n = read(socket, request.space()).await?;
        if let Progress::Refused(status) = request.received(n, config) {
            finish(socket, &refuse(status)).await?;
            return Ok(false);
        }
    }
    Ok(true)
}

/// Read the rest of a request that has been accepted.
async fn receive<const N: usize>(
    socket: &mut TcpSocket<'_>,
    request: &mut Receiver<N>,
    config: &Config<'_>,
) -> Result<(), Error> {
    let mut n = 0;
    while request.received(n, config) == Progress::More {
        n = read(socket, request.space()).await?;
    }
    Ok(())
}

/// Read at least one byte.
async fn read(socket: &mut TcpSocket<'_>, buf: &mut [u8]) -> Result<usize, Error> {
    match socket.read(buf).await? {
        0 => Err(Error::ConnectionReset),
        n => Ok(n),
    }
}

/// Send the response and close the connection.
async fn finish(socket: &mut TcpSocket<'_>, response: &Response<'_>) -> Result<(), Error> {
    let mut sent = 0;
    loop {
        let n = socket
            .write_with(|space| {
                let n = fill(response, sent, space);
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
