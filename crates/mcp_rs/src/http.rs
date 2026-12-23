//! Streamable HTTP, without the sockets.
//!
//! For each connection, read into [`Receiver::space`] and report the length to
//! [`Receiver::received`] until it returns [`Progress::Ready`] or
//! [`Progress::Refused`]. Then send [`answer`] or [`refuse`] and close the
//! connection. Each connection carries one request, which keeps this small.
//! The caller should also close a connection that takes too long, and after
//! [`TOKEN_WITHIN_MS`] if [`Receiver::accepted`] is still false.
//!
//! Replies are always one JSON object, never an event stream. There are no
//! sessions, and `GET` and `DELETE` get a 405. Requests from web pages, which
//! have an `Origin`, are refused.

use core::fmt::{self, Display, Formatter};

use mcp_device::device::Device;

use crate::json::Text;
use crate::{Headers, Reply, Server};

/// Longest wait for a client to show that it has the token. Anyone can open a
/// connection, so don't keep one for long. A microcontroller may need a second
/// of it to set up TLS.
pub const TOKEN_WITHIN_MS: u64 = 5000;

/// Where to send requests, and what they need.
#[derive(Clone, Copy)]
pub struct Config<'a> {
    /// The path of the endpoint, such as `/mcp`.
    pub path: &'a str,
    /// Clients send `Authorization: Bearer <token>`. If it's empty, every
    /// request is refused. Without TLS, anyone who can listen to the network
    /// can read it.
    pub token: &'a str,
}

/// How far a request has come.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Progress {
    /// Read more.
    More,
    /// The request is complete. Send [`answer`].
    Ready,
    /// The request is refused with this status. Send [`refuse`].
    Refused(u16),
}

/// Collects one request of at most `N` bytes, headers included.
pub struct Receiver<const N: usize> {
    buf: [u8; N],
    len: usize,
    /// Where the body starts and ends, once the headers have been accepted.
    body: Option<(usize, usize)>,
}

impl<const N: usize> Default for Receiver<N> {
    fn default() -> Self {
        Self::new()
    }
}

impl<const N: usize> Receiver<N> {
    /// An empty buffer.
    pub const fn new() -> Self {
        Self {
            buf: [0; N],
            len: 0,
            body: None,
        }
    }

    /// Forget the request, to receive another one.
    pub fn clear(&mut self) {
        self.len = 0;
        self.body = None;
    }

    /// Whether the headers have arrived, with the right token.
    pub fn accepted(&self) -> bool {
        self.body.is_some()
    }

    /// Where to put the bytes that arrive next. Never empty while
    /// [`received`](Self::received) returns [`Progress::More`].
    pub fn space(&mut self) -> &mut [u8] {
        &mut self.buf[self.len..]
    }

    /// Take `n` bytes that were put in [`space`](Self::space).
    pub fn received(&mut self, n: usize, config: &Config<'_>) -> Progress {
        // The end of the headers can lie across two reads.
        let from = self.len.saturating_sub(3);
        self.len = (self.len + n).min(N);
        let end = match self.body {
            Some((_, end)) => end,
            None => {
                let Some(start) = end_of_head(&self.buf[..self.len], from) else {
                    return if self.len == N {
                        Progress::Refused(431)
                    } else {
                        Progress::More
                    };
                };
                let length = match Head::parse(&self.buf[..start]).and_then(|h| h.check(config)) {
                    Ok(length) => length,
                    Err(status) => return Progress::Refused(status),
                };
                let Some(end) = start.checked_add(length).filter(|&end| end <= N) else {
                    return Progress::Refused(413);
                };
                self.body = Some((start, end));
                end
            }
        };
        if self.len < end {
            Progress::More
        } else {
            Progress::Ready
        }
    }
}

/// Handle a request that is [`Progress::Ready`]. See [`Server::handle`] for
/// `now_ms` and `state`.
pub fn answer<'a, D: Device, const N: usize>(
    server: &mut Server<D>,
    request: &'a Receiver<N>,
    now_ms: u64,
    state: &'a mut [u8],
) -> Response<'a> {
    let Some((start, end)) = request.body.filter(|&(_, end)| end <= request.len) else {
        return refuse(400);
    };
    let headers = match Head::parse(&request.buf[..start]) {
        Ok(head) => head.mcp(),
        Err(status) => return refuse(status),
    };
    let reply = server.handle(&request.buf[start..end], Some(headers), now_ms, state);
    Response {
        status: reply.as_ref().map_or(202, Reply::status),
        reply,
    }
}

/// The response to a request that isn't handled.
pub const fn refuse(status: u16) -> Response<'static> {
    Response {
        status,
        reply: None,
    }
}

/// An HTTP response. [`Display`] writes all of it, and [`fill`](crate::fill)
/// a part.
#[derive(Debug, Clone)]
pub struct Response<'a> {
    status: u16,
    reply: Option<Reply<'a>>,
}

impl Response<'_> {
    /// The status code.
    pub fn status(&self) -> u16 {
        self.status
    }
}

impl Display for Response<'_> {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        let reason = match self.status {
            200 => "OK",
            202 => "Accepted",
            401 => "Unauthorized",
            403 => "Forbidden",
            404 => "Not Found",
            405 => "Method Not Allowed",
            411 => "Length Required",
            413 => "Content Too Large",
            415 => "Unsupported Media Type",
            431 => "Request Header Fields Too Large",
            _ => "Bad Request",
        };
        write!(
            f,
            "HTTP/1.1 {} {reason}\r\nConnection: close\r\n",
            self.status
        )?;
        match self.status {
            401 => f.write_str("WWW-Authenticate: Bearer\r\n")?,
            405 => f.write_str("Allow: POST\r\n")?,
            _ => {}
        }
        match &self.reply {
            None => f.write_str("Content-Length: 0\r\n\r\n"),
            Some(reply) => write!(
                f,
                "Content-Type: application/json\r\nCache-Control: no-store\r\n\
                 Content-Length: {}\r\n\r\n{reply}",
                crate::length(reply)
            ),
        }
    }
}

/// The request line and the headers, read strictly. Other servers can build on
/// it: find the end with [`end_of_head`], and answer an `Err` with [`refuse`].
#[derive(Debug, Clone, Copy)]
pub struct Head<'a> {
    method: &'a str,
    path: &'a str,
    /// Each ends with CRLF.
    lines: &'a str,
}

impl<'a> Head<'a> {
    /// Read `bytes`, up to and including the empty line. A line that two programs
    /// could read differently is refused.
    pub fn parse(bytes: &'a [u8]) -> Result<Self, u16> {
        let text = core::str::from_utf8(bytes).map_err(|_| 400u16)?;
        let text = text.strip_suffix("\r\n").ok_or(400u16)?;
        let (first, lines) = text.split_once("\r\n").ok_or(400u16)?;
        let mut words = first.split(' ');
        let (Some(method), Some(path), Some("HTTP/1.1" | "HTTP/1.0"), None) =
            (words.next(), words.next(), words.next(), words.next())
        else {
            return Err(400);
        };
        let head = Head {
            method,
            path,
            lines,
        };
        let clear = head.headers().all(|(name, value)| {
            !name.is_empty()
                && name.bytes().all(|b| b.is_ascii_graphic() && b != b':')
                && !value.bytes().any(|b| b.is_ascii_control() && b != b'\t')
        });
        if clear { Ok(head) } else { Err(400) }
    }

    fn headers(self) -> impl Iterator<Item = (&'a str, &'a str)> {
        let lines = self.lines.split_terminator("\r\n");
        lines.map(|line| {
            let (name, value) = line.split_once(':').unwrap_or(("", line));
            (name, value.trim_matches([' ', '\t']))
        })
    }

    /// The method, such as `POST`.
    pub fn method(self) -> &'a str {
        self.method
    }

    /// The path as it was sent, with its query.
    pub fn path(self) -> &'a str {
        self.path
    }

    /// A header that may occur once.
    pub fn get(self, name: &str) -> Result<Option<&'a str>, u16> {
        let mut found = self.headers().filter(|(n, _)| n.eq_ignore_ascii_case(name));
        let value = found.next().map(|(_, value)| value);
        if found.next().is_some() {
            return Err(400);
        }
        Ok(value)
    }

    /// Whether to read the body, and its length.
    fn check(self, config: &Config<'_>) -> Result<usize, u16> {
        if self.get("Origin")?.is_some() {
            return Err(403);
        }
        if !self
            .bearer()?
            .is_some_and(|sent| same_secret(sent, config.token))
        {
            return Err(401);
        }
        if self.path != config.path {
            return Err(404);
        }
        if self.method != "POST" {
            return Err(405);
        }
        self.body_length()
    }

    /// The token in `Authorization: Bearer <token>`.
    pub fn bearer(self) -> Result<Option<&'a str>, u16> {
        Ok(self.get("Authorization")?.and_then(|value| {
            let (scheme, sent) = value.split_once(' ')?;
            scheme
                .eq_ignore_ascii_case("Bearer")
                .then(|| sent.trim_matches(' '))
        }))
    }

    /// The length of the body, which must be JSON and not chunked.
    pub fn body_length(self) -> Result<usize, u16> {
        if self.get("Transfer-Encoding")?.is_some() {
            return Err(411);
        }
        let length = self.get("Content-Length")?.ok_or(411u16)?;
        if length.is_empty() || !length.bytes().all(|b| b.is_ascii_digit()) {
            return Err(400);
        }
        let media = self.get("Content-Type")?.unwrap_or("");
        let media = media.split(';').next().unwrap_or("").trim();
        if !media.eq_ignore_ascii_case("application/json") {
            return Err(415);
        }
        // All digits, so it's only too large.
        length.parse().map_err(|_| 413)
    }

    /// The headers that repeat parts of the message.
    pub fn mcp(self) -> Headers<'a> {
        let mut malformed = false;
        let mut get = |name| {
            let value = self.get(name);
            malformed |= value.is_err() || value.is_ok_and(|v| v.is_some_and(|v| !v.is_ascii()));
            value.ok().flatten()
        };
        let (version, method, name) = (
            get("MCP-Protocol-Version"),
            get("Mcp-Method"),
            get("Mcp-Name"),
        );
        Headers {
            version,
            method,
            name,
            malformed,
        }
    }
}

/// Where the body starts, if the whole head has arrived. `from` is where to start
/// looking: at most 3 bytes before the ones that are new.
pub fn end_of_head(bytes: &[u8], from: usize) -> Option<usize> {
    let end = b"\r\n\r\n";
    let at = bytes.get(from..)?.windows(4).position(|w| w == end)?;
    Some(from + at + 4)
}

/// Whether a token is the right one. An empty `secret` never is. Takes the same
/// time wherever they differ, so that a token can't be guessed one character at a
/// time.
pub fn same_secret(sent: &str, secret: &str) -> bool {
    let (sent, secret) = (sent.as_bytes(), secret.as_bytes());
    let differ = sent.iter().zip(secret).fold(0, |d, (a, b)| d | (a ^ b));
    !secret.is_empty() && sent.len() == secret.len() && core::hint::black_box(differ) == 0
}

/// [`same_text`] for a string in the message.
pub(crate) fn same(header: &str, text: Text<'_>) -> bool {
    same_text(header, text.chars())
}

/// Whether a header such as `Mcp-Name` stands for `text`. If the text can't be
/// written in a header, it's sent as `=?base64?…?=`.
pub fn same_text(header: &str, mut text: impl Iterator<Item = char>) -> bool {
    let encoded = header
        .strip_prefix("=?base64?")
        .and_then(|rest| rest.strip_suffix("?="));
    let Some(encoded) = encoded else {
        return text.eq(header.chars());
    };
    let digits = encoded.trim_end_matches('=');
    if encoded.len() % 4 != 0 || encoded.len() - digits.len() > 2 {
        return false;
    }
    let mut decoded = Base64 {
        digits: digits.bytes(),
        bits: 0,
        count: 0,
        valid: true,
    };
    let same = text.all(|c| {
        let mut buf = [0; 4];
        c.encode_utf8(&mut buf)
            .bytes()
            .all(|b| decoded.next() == Some(b))
    });
    same && decoded.next().is_none() && decoded.valid
}

struct Base64<'a> {
    digits: core::str::Bytes<'a>,
    bits: u32,
    count: u32,
    valid: bool,
}

impl Iterator for Base64<'_> {
    type Item = u8;

    fn next(&mut self) -> Option<u8> {
        while self.count < 8 {
            let Some(digit) = self.digits.next() else {
                // What is left over must be padding.
                self.valid &= self.bits & ((1 << self.count) - 1) == 0;
                return None;
            };
            let value = match digit {
                b'A'..=b'Z' => digit - b'A',
                b'a'..=b'z' => digit - b'a' + 26,
                b'0'..=b'9' => digit - b'0' + 52,
                b'+' => 62,
                b'/' => 63,
                _ => {
                    self.valid = false;
                    return None;
                }
            };
            self.bits = self.bits << 6 | u32::from(value);
            self.count += 6;
        }
        self.count -= 8;
        Some((self.bits >> self.count) as u8)
    }
}
