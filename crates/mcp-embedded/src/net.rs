//! Streamable HTTP on `embassy-net`, for boards with WiFi or Ethernet.
//!
//! With the `tls` feature, [`Connection::serve_tls`] encrypts it. TLS comes
//! from Mbed TLS, a C library that needs a heap.

use core::cell::RefCell;

use embassy_net::Stack;
use embassy_net::tcp::TcpSocket;
use embassy_sync::blocking_mutex::Mutex;
use embassy_sync::blocking_mutex::raw::RawMutex;
use embassy_time::{Duration, Instant, Timer, with_deadline, with_timeout};
use embedded_io_async::{Read, Write};
#[cfg(feature = "tls")]
use mbedtls_rs::{Session, SessionConfig, Tls};
use mcp_device::device::Device;

use crate::http::{Config, Progress, Receiver, TOKEN_WITHIN_MS, answer, refuse};
use crate::{Server, fill};

/// What every connection shares.
pub struct Service<'a, M: RawMutex, D> {
    /// The path and the token.
    pub config: Config<'a>,
    /// Locked only to handle a request, never to wait for the network. So the
    /// device can run at a higher priority than the network, if `M` allows it.
    pub server: &'a Mutex<M, RefCell<Server<D>>>,
    /// The clock that the device is also polled with.
    pub now_ms: fn() -> u64,
    /// The TCP port.
    pub port: u16,
    /// For a request and its response together. A client has only
    /// [`TOKEN_WITHIN_MS`] to show that it has the token.
    pub timeout: Duration,
}

/// The memory to serve one client at a time. Use one for each client that
/// should be served at the same time, each in its own task.
///
/// `REQUEST` is the largest request with its headers, and `STATE` the largest
/// state that the device writes.
pub struct Connection<const REQUEST: usize, const STATE: usize> {
    exchange: Exchange<REQUEST, STATE>,
    rx: [u8; 1024],
    tx: [u8; 1460],
}

struct Exchange<const REQUEST: usize, const STATE: usize> {
    request: Receiver<REQUEST>,
    state: [u8; STATE],
    piece: [u8; 1024],
}

/// The client is gone, or its time is up.
struct Gone;

impl<const REQUEST: usize, const STATE: usize> Default for Connection<REQUEST, STATE> {
    fn default() -> Self {
        Self::new()
    }
}

impl<const REQUEST: usize, const STATE: usize> Connection<REQUEST, STATE> {
    /// Empty buffers.
    pub const fn new() -> Self {
        Self {
            exchange: Exchange {
                request: Receiver::new(),
                state: [0; STATE],
                piece: [0; 1024],
            },
            rx: [0; 1024],
            tx: [0; 1460],
        }
    }

    /// Serve one client after another, without encryption. Anyone who can
    /// listen to the network can read the token.
    pub async fn serve<M: RawMutex, D: Device>(
        &mut self,
        stack: Stack<'_>,
        service: &Service<'_, M, D>,
    ) -> ! {
        loop {
            let limits = service.limits();
            let mut socket = TcpSocket::new(stack, &mut self.rx, &mut self.tx);
            let Ok(start) = accept(&mut socket, service.port, limits.0).await else {
                continue;
            };
            let end = self
                .exchange
                .run(&mut socket, service, start + limits.0, start + limits.1)
                .await;
            hang_up(&mut socket, end).await;
        }
    }

    /// Serve one client after another over TLS. `tls_config` has the
    /// certificate and its key.
    ///
    /// Each client needs up to 56 KB of heap. If there isn't enough, it's
    /// disconnected.
    #[cfg(feature = "tls")]
    pub async fn serve_tls<M: RawMutex, D: Device>(
        &mut self,
        stack: Stack<'_>,
        service: &Service<'_, M, D>,
        tls: &Tls<'_>,
        tls_config: &SessionConfig<'_>,
    ) -> ! {
        loop {
            let limits = service.limits();
            let mut socket = TcpSocket::new(stack, &mut self.rx, &mut self.tx);
            let Ok(start) = accept(&mut socket, service.port, limits.0).await else {
                continue;
            };
            let Ok(mut session) = Session::new(tls.reference(), &mut socket, tls_config) else {
                hang_up(&mut socket, Err(Gone)).await;
                continue;
            };
            // The first read also agrees on the keys, so the client has to do
            // that and send its token in the same time.
            let end = self
                .exchange
                .run(&mut session, service, start + limits.0, start + limits.1)
                .await;
            if let Ok(end) = end {
                let _ = with_deadline(end, session.close()).await;
            }
            drop(session);
            hang_up(&mut socket, end).await;
        }
    }
}

impl<M: RawMutex, D> Service<'_, M, D> {
    /// Without the token, and in all.
    fn limits(&self) -> (Duration, Duration) {
        let stranger = Duration::from_millis(TOKEN_WITHIN_MS);
        (stranger.min(self.timeout), self.timeout)
    }
}

/// Wait for a client. Returns when it came.
async fn accept(socket: &mut TcpSocket<'_>, port: u16, limit: Duration) -> Result<Instant, Gone> {
    // Without it, a client that vanishes while it connects would be waited for
    // forever.
    socket.set_timeout(Some(limit));
    if socket.accept(port).await.is_err() {
        Timer::after_millis(10).await;
        return Err(Gone);
    }
    // From here on, the deadlines do that. This would also end a connection that
    // is only quiet for a while.
    socket.set_timeout(None);
    Ok(Instant::now())
}

/// Close the connection. The client may take until `end` to receive the rest.
async fn hang_up(socket: &mut TcpSocket<'_>, end: Result<Instant, Gone>) {
    // If something went wrong, there may still be a message about it.
    const BRIEFLY: Duration = Duration::from_millis(200);
    let end = end.unwrap_or_else(|Gone| Instant::now() + BRIEFLY);
    let close = async {
        socket.close();
        // Closing with unread data would reset the connection, and the client
        // could lose the response. So wait until it closes its side.
        while socket.read(&mut [0; 64]).await.is_ok_and(|n| n > 0) {}
        let _ = socket.flush().await;
    };
    if with_deadline(end, close).await.is_err() {
        // Otherwise the client could wait for a reply forever.
        socket.abort();
        let _ = with_timeout(BRIEFLY, socket.flush()).await;
    }
}

impl<const REQUEST: usize, const STATE: usize> Exchange<REQUEST, STATE> {
    /// Receive one request and answer it. Returns until when the client may
    /// take to receive the rest.
    async fn run<M: RawMutex, D: Device>(
        &mut self,
        io: &mut (impl Read + Write),
        service: &Service<'_, M, D>,
        token_until: Instant,
        until: Instant,
    ) -> Result<Instant, Gone> {
        let Self {
            request,
            state,
            piece,
        } = self;
        request.clear();
        let mut progress = Progress::More;
        while progress == Progress::More {
            let until = if request.accepted() {
                until
            } else {
                token_until
            };
            let n = match with_deadline(until, io.read(request.space())).await {
                Ok(Ok(n)) if n > 0 => n,
                _ => return Err(Gone),
            };
            progress = request.received(n, &service.config);
        }
        let (response, until) = match progress {
            // Then it hasn't shown the token either.
            Progress::Refused(status) => (refuse(status), token_until),
            _ => {
                let now_ms = (service.now_ms)();
                let response = service
                    .server
                    .lock(move |server| answer(&mut server.borrow_mut(), request, now_ms, state));
                (response, until)
            }
        };
        let send = async {
            let mut sent = 0;
            loop {
                let n = fill(&response, sent, piece);
                io.write_all(&piece[..n]).await.map_err(|_| Gone)?;
                if n < piece.len() {
                    return io.flush().await.map_err(|_| Gone);
                }
                sent += n;
            }
        };
        match with_deadline(until, send).await {
            Ok(Ok(())) => Ok(until),
            _ => Err(Gone),
        }
    }
}
