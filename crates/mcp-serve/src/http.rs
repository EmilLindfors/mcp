//! Streamable HTTP on sockets. Each connection carries one request.

use std::future::poll_fn;
use std::io;
use std::pin::pin;
use std::sync::Arc;
use std::task::Poll;
use std::time::Duration;

use mcp_rs::http::{Head, end_of_head, refuse};
use serde_json::Value;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Semaphore;
use tokio::time::{sleep, timeout};

use crate::access::{Kind, Refused};
use crate::{Access, Server, rpc};

const HEAD: usize = 16 * 1024;
const LINGER: Duration = Duration::from_secs(1);

/// What a client may use up. [`Default`] suits a few agents.
#[derive(Debug, Clone)]
pub struct Limits {
    /// Connections at a time. Others wait.
    pub connections: u32,
    /// The largest message, in bytes.
    pub body: usize,
    /// How long a client may take to send its request, and to take the reply. A tool
    /// may take as long as it wants.
    pub transfer: Duration,
    /// How long running calls get to finish when the server stops.
    pub shutdown: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            connections: 64,
            body: 1024 * 1024,
            transfer: Duration::from_secs(15),
            shutdown: Duration::from_secs(10),
        }
    }
}

/// Serve until `shutdown` ends. With [`Access::oauth`], the endpoint is at the path of
/// the resource, and otherwise at `/mcp`. `GET /healthz` answers `ok` to anyone.
pub async fn serve<S: Server>(
    listener: TcpListener,
    server: S,
    access: Access,
    shutdown: impl Future<Output = ()>,
) -> io::Result<()> {
    serve_with(listener, server, access, Limits::default(), shutdown).await
}

/// [`serve`] with other limits.
pub async fn serve_with<S: Server>(
    listener: TcpListener,
    server: S,
    access: Access,
    limits: Limits,
    shutdown: impl Future<Output = ()>,
) -> io::Result<()> {
    let slots = Arc::new(Semaphore::new(limits.connections as usize));
    let shared = Arc::new((Arc::new(server), access, limits.clone()));
    let mut shutdown = pin!(shutdown);
    loop {
        let slot = slots.clone().acquire_owned();
        let mut next = pin!(async {
            let slot = slot.await.expect("the semaphore is never closed");
            (slot, listener.accept().await)
        });
        let accepted = poll_fn(|cx| {
            if shutdown.as_mut().poll(cx).is_ready() {
                return Poll::Ready(None);
            }
            next.as_mut().poll(cx).map(Some)
        });
        let Some((slot, accepted)) = accepted.await else {
            break;
        };
        match accepted {
            Ok((stream, _)) => {
                let shared = shared.clone();
                tokio::spawn(async move {
                    let (server, access, limits) = &*shared;
                    // The client is gone, so there is no one to tell.
                    let _ = connection(stream, server, access, limits).await;
                    drop(slot);
                });
            }
            // A client that gave up, or no file handles left. Both pass.
            Err(e) => {
                tracing::warn!("couldn't accept a connection: {e}");
                sleep(Duration::from_millis(100)).await;
            }
        }
    }
    drop(listener);
    if timeout(limits.shutdown, slots.acquire_many(limits.connections))
        .await
        .is_err()
    {
        tracing::warn!("stopped before every call was finished");
    }
    Ok(())
}

async fn connection<S: Server>(
    mut stream: TcpStream,
    server: &Arc<S>,
    access: &Access,
    limits: &Limits,
) -> io::Result<()> {
    let response = exchange(&mut stream, server, access, limits).await?;
    let send = async {
        stream.write_all(&response).await?;
        stream.shutdown().await
    };
    timeout(limits.transfer, send).await??;
    // Closing with unread data would reset the connection, and the client could lose
    // the response. So wait until it closes its side.
    let rest = async { while stream.read(&mut [0; 4096]).await.is_ok_and(|n| n > 0) {} };
    let _ = timeout(LINGER, rest).await;
    Ok(())
}

/// Receive a request and make the response.
async fn exchange<S: Server>(
    stream: &mut TcpStream,
    server: &Arc<S>,
    access: &Access,
    limits: &Limits,
) -> io::Result<Vec<u8>> {
    let mut buf = Vec::with_capacity(4096);
    let read_head = async {
        loop {
            let from = buf.len().saturating_sub(3);
            if stream.read_buf(&mut buf).await? == 0 {
                return Err(io::Error::from(io::ErrorKind::UnexpectedEof));
            }
            match end_of_head(&buf, from) {
                Some(start) if start <= HEAD => return Ok(Some(start)),
                None if buf.len() < HEAD => {}
                _ => return Ok(None),
            }
        }
    };
    let Some(start) = timeout(limits.transfer, read_head).await?? else {
        return Ok(refused(431));
    };
    let body = buf.split_off(start);
    let head = match Head::parse(&buf) {
        Ok(head) => head,
        Err(status) => return Ok(refused(status)),
    };
    let path = head.path();
    if head.method() == "GET" {
        if path == "/healthz" {
            return Ok(respond("200 OK", "text/plain", "ok\n"));
        }
        if let Kind::OAuth { door, .. } = &access.0
            && path == door.metadata_path
        {
            return Ok(json("200 OK", &door.metadata));
        }
    }
    let (caller, length) = match admit(head, access).await {
        Ok(admitted) => admitted,
        Err(Refused(status, challenge)) => {
            return Ok(match challenge {
                None if status == 503 => respond("503 Service Unavailable", "text/plain", ""),
                None => refused(status),
                Some(challenge) => {
                    let status = match status {
                        403 => "403 Forbidden",
                        _ => "401 Unauthorized",
                    };
                    let line = format!("{status}\r\nWWW-Authenticate: {challenge}");
                    respond(&line, "text/plain", "")
                }
            });
        }
    };
    if length > limits.body {
        return Ok(refused(413));
    }
    let mut body = body;
    body.reserve_exact(length.saturating_sub(body.len()));
    let read_body = async {
        while body.len() < length {
            if stream.read_buf(&mut body).await? == 0 {
                return Err(io::Error::from(io::ErrorKind::UnexpectedEof));
            }
        }
        Ok(())
    };
    timeout(limits.transfer, read_body).await??;
    let (status, reply) = rpc::handle(server, caller, head.mcp(), &body[..length]).await;
    let Some(reply) = reply else {
        return Ok(refused(status));
    };
    let status = match status {
        200 => "200 OK",
        404 => "404 Not Found",
        _ => "400 Bad Request",
    };
    Ok(json(status, &reply))
}

/// Decide on a request before its body is read. Returns the body's length.
async fn admit(head: Head<'_>, access: &Access) -> Result<(crate::Caller, usize), Refused> {
    let bad = |status| Refused(status, None);
    // Agents send no `Origin`, and web pages do.
    if head.get("Origin").map_err(bad)?.is_some() {
        return Err(bad(403));
    }
    let caller = access.admit(head.bearer().map_err(bad)?).await?;
    let endpoint = match &access.0 {
        Kind::OAuth { door, .. } => &*door.path,
        _ => "/mcp",
    };
    if head.path() != endpoint {
        return Err(bad(404));
    }
    if head.method() != "POST" {
        return Err(bad(405));
    }
    Ok((caller, head.body_length().map_err(bad)?))
}

/// A response without a body, as the server on a microcontroller gives it.
fn refused(status: u16) -> Vec<u8> {
    refuse(status).to_string().into_bytes()
}

fn json(status: &str, value: &Value) -> Vec<u8> {
    respond(status, "application/json", &value.to_string())
}

fn respond(status: &str, media: &str, body: &str) -> Vec<u8> {
    format!(
        "HTTP/1.1 {status}\r\nConnection: close\r\nCache-Control: no-store\r\n\
         Content-Type: {media}\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    )
    .into_bytes()
}
