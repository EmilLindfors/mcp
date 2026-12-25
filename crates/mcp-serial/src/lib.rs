//! # mcp-serial
//!
//! A binary binding of MCP tool calls for devices on serial links (UART,
//! USB-CDC, RS-485). The device never parses JSON: requests arrive as DCP
//! frames, it answers with DCP frames, and a gateway on the host translates
//! to and from MCP. See docs/implementation.md. It is built on DCP v0.3's wire
//! format:
//!
//! ```text
//! COBS( ver | kind | seq | tool_id | CBOR map | crc16 ) 0x00
//! ```
//!
//! | DCP kind | Direction | Body |
//! |---|---|---|
//! | `call` / `dry-run` | host → device | tool arguments; reserved keys `_idem` (int), `_confirmed` (bool) |
//! | `reply` | device → host | `{"o": outcome, "s": structuredContent JSON, "p"?: size of the picture}` |
//! | `error` | device → host | `{"status": DCP status, "code", "param"?, "retry"?}` |
//! | `event` | device → host | `{"e": name, "s": JSON}` |
//!
//! `tool_id` is DCP's CRC-16 of the tool name. A call to the reserved id
//! [`DISCOVER_ID`] returns the device's name, version and digest of its tools and events,
//! so the gateway refuses to forward anything to firmware built from a
//! different description. If a result has a picture, calls to [`PICTURE_ID`] with
//! `{"at": offset}` return it in pieces: `{"d": bytes}`.
//!
//! Trust: `_confirmed` is set by the gateway after a person approved a
//! hazardous call. That's sound on a point-to-point link (USB). On a shared
//! bus, frames need a counter and an AEAD (or OSCORE), which this version
//! doesn't implement yet.
#![cfg_attr(not(feature = "host"), no_std)]
#![forbid(unsafe_code)]

#[cfg(feature = "host")]
pub mod host;

use dcp_wire::cbor::{MapReader, MapWriter, Value};
use dcp_wire::cobs::{Deframer, wrap};
use dcp_wire::{Frame, HEADER_LEN, Header, Kind, Status, intent_id};
use mcp_device::desc::digest;
use mcp_device::device::{CallError, CallMeta, Device};
use mcp_device::guard::Decision;
use mcp_device::json::SliceWriter;
use mcp_device::validate::ArgValue;

/// Reserved tool id answering with name, version and digest of its tools and events.
pub const DISCOVER_ID: u16 = intent_id("server/discover");
/// Reserved tool id answering with a piece of the picture that the last result had.
pub const PICTURE_ID: u16 = intent_id("picture/read");
/// Of the frame with a piece, everything else.
const PIECE_OVERHEAD: usize = HEADER_LEN + 6;
/// Reserved argument key: idempotency key (CBOR int).
pub const KEY_IDEM: &str = "_idem";
/// Reserved argument key: a person confirmed this call (CBOR bool).
pub const KEY_CONFIRMED: &str = "_confirmed";

/// DCP status for a call error.
pub fn status_of(e: &CallError) -> Status {
    match e {
        CallError::UnknownTool => Status::UnknownIntent,
        CallError::Invalid(_) => Status::Range,
        CallError::Policy(Decision::Deferred { .. }) => Status::Busy,
        CallError::Policy(Decision::NeedsConfirmation) => Status::CapabilityRequired,
        _ => Status::Denied,
    }
}

/// Device side of the link. `N` bounds the unframed reply, `RX` the encoded
/// request (including CRC, excluding delimiters). Small calls and verbose
/// replies can use different budgets, e.g. `DeviceLink<1024, 256>`.
///
/// The caller's output buffer doubles as temporary JSON storage. Its contents
/// are unspecified unless a length is returned. Oversized responses are
/// dropped, since a tool may already have acted by the time it runs out of space.
pub struct DeviceLink<const N: usize, const RX: usize = N> {
    rx: Deframer<RX>,
    scratch: [u8; N],
}

impl<const N: usize, const RX: usize> Default for DeviceLink<N, RX> {
    fn default() -> Self {
        Self::new()
    }
}

impl<const N: usize, const RX: usize> DeviceLink<N, RX> {
    /// An idle link.
    pub const fn new() -> Self {
        DeviceLink {
            rx: Deframer::new(),
            scratch: [0; N],
        }
    }

    /// Size `out` must have for any frame this link produces (one leading
    /// resync delimiter plus the framed bytes).
    pub const OUT_LEN: usize = 1 + dcp_wire::cobs::max_wire_len(N);

    /// Feed one received byte. When it completes a request, the wire bytes
    /// of the answer are written to `out` and their length returned.
    pub fn push<D: Device + ?Sized>(
        &mut self,
        dev: &mut D,
        byte: u8,
        now_ms: u64,
        out: &mut [u8],
    ) -> Option<usize> {
        let frame = self.rx.push(byte)?.ok()?;
        let n = handle(dev, frame, now_ms, &mut self.scratch, out)?;
        framed(&self.scratch[..n], out)
    }

    /// Drive the device's time-based behaviour; returns the wire bytes of an
    /// event frame when one is emitted.
    pub fn poll<D: Device + ?Sized>(
        &mut self,
        dev: &mut D,
        now_ms: u64,
        out: &mut [u8],
    ) -> Option<usize> {
        let mut w = SliceWriter::new(out);
        let name = dev.poll(now_ms, &mut w)?;
        let json = w.finish()?;
        let n = write_frame(
            &mut self.scratch,
            Header::new(Kind::Event, 0, intent_id(name)),
            |m| m.str("e", name)?.str("s", json).map(|_| ()),
        )?;
        framed(&self.scratch[..n], out)
    }
}

/// `0x00 || COBS(frame || crc) || 0x00`. The leading delimiter makes the
/// receiver discard any stray bytes (e.g. boot ROM output) before the frame.
fn framed(frame: &[u8], out: &mut [u8]) -> Option<usize> {
    *out.first_mut()? = 0;
    wrap(frame, out.get_mut(1..)?).ok().map(|n| n + 1)
}

fn write_frame(
    buf: &mut [u8],
    header: Header,
    body: impl FnOnce(&mut MapWriter<'_>) -> Result<(), dcp_wire::Error>,
) -> Option<usize> {
    let mut m = MapWriter::new(buf.get_mut(HEADER_LEN..)?).ok()?;
    body(&mut m).ok()?;
    let n = m.finish();
    buf.get_mut(..HEADER_LEN)?
        .copy_from_slice(&header.to_bytes());
    Some(HEADER_LEN + n)
}

fn handle<D: Device + ?Sized>(
    dev: &mut D,
    frame: &[u8],
    now_ms: u64,
    scratch: &mut [u8],
    text: &mut [u8],
) -> Option<usize> {
    let f = Frame::decode(frame).ok()?;
    let h = f.header;
    let err = |scratch: &mut [u8], status: Status, code: &str| {
        write_frame(scratch, Header::new(Kind::Error, h.seq, h.intent_id), |m| {
            m.int("status", status as i64)?
                .str("code", code)
                .map(|_| ())
        })
    };
    if !matches!(h.kind, Kind::Call | Kind::DryRun) {
        return err(scratch, Status::Denied, "unexpected_kind");
    }
    let body = match MapReader::new(f.body) {
        Ok(b) if b.validate().is_ok() => b,
        _ => return err(scratch, Status::Denied, "malformed"),
    };

    if h.intent_id == DISCOVER_ID {
        let (name, version) = dev.info();
        let digest = digest(dev.tools(), dev.events());
        let mut hex = [0u8; 16];
        for (i, b) in digest.to_be_bytes().iter().enumerate() {
            hex[2 * i] = HEX[(b >> 4) as usize];
            hex[2 * i + 1] = HEX[(b & 0xf) as usize];
        }
        let hex = core::str::from_utf8(&hex).ok()?;
        return write_frame(scratch, Header::new(Kind::Reply, h.seq, h.intent_id), |m| {
            m.str("name", name)?
                .str("version", version)?
                .str("digest", hex)?
                .int("tools", dev.tools().len() as i64)
                .map(|_| ())
        });
    }

    if h.intent_id == PICTURE_ID {
        let at = body.get("at").ok()?.and_then(|at| at.as_i64());
        let rest = at
            .and_then(|at| usize::try_from(at).ok())
            .and_then(|at| dev.jpeg()?.get(at..))
            .filter(|rest| !rest.is_empty());
        let Some(rest) = rest else {
            return err(scratch, Status::Denied, "no_picture");
        };
        let len = scratch.len().saturating_sub(PIECE_OVERHEAD);
        let piece = &rest[..rest.len().min(len)];
        return write_frame(scratch, Header::new(Kind::Reply, h.seq, h.intent_id), |m| {
            m.bytes("d", piece).map(|_| ())
        });
    }

    let Some(tool) = dev.tools().iter().find(|t| t.id() == h.intent_id) else {
        return err(scratch, Status::UnknownIntent, "unknown_tool");
    };
    let mut meta = CallMeta {
        now_ms,
        dry_run: h.kind == Kind::DryRun,
        ..Default::default()
    };
    // Validate controls before handing the arguments to the device. Even
    // false is an explicit value and must not be repeated.
    let mut confirmed = None;
    for entry in body {
        match entry.ok()? {
            (KEY_IDEM, Value::Int(i)) if meta.idempotency_key.is_none() => {
                meta.idempotency_key = Some(i as u64);
            }
            (KEY_CONFIRMED, Value::Bool(b)) if confirmed.is_none() => confirmed = Some(b),
            (key, _) if key.starts_with('_') => return err(scratch, Status::Denied, "malformed"),
            _ => {}
        }
    }
    meta.confirmed = confirmed.unwrap_or(false);
    let mut args = body
        .filter_map(Result::ok)
        .filter(|(k, _)| !k.starts_with('_'))
        .map(|(k, v)| (k, argument(v)));

    let mut w = SliceWriter::new(text);
    let result = dev.call(tool.name, &mut args, meta, &mut w);
    let json = w.finish()?;
    match result {
        Ok(outcome) => write_frame(scratch, Header::new(Kind::Reply, h.seq, h.intent_id), |m| {
            m.str("o", outcome.as_str())?.str("s", json)?;
            if let Some(jpeg) = dev.jpeg() {
                m.int("p", jpeg.len() as i64)?;
            }
            Ok(())
        }),
        Err(e) => write_frame(scratch, Header::new(Kind::Error, h.seq, h.intent_id), |m| {
            m.int("status", status_of(&e) as i64)?
                .str("code", e.code())?;
            if let CallError::Invalid(r) = e {
                if let Some(p) = r.param() {
                    m.str("param", p)?;
                }
            }
            if let CallError::Policy(Decision::Deferred { retry_after_ms }) = e {
                m.int("retry", retry_after_ms as i64)?;
            }
            Ok(())
        }),
    }
}

fn argument(value: Value<'_>) -> ArgValue<'_> {
    match value {
        Value::Int(i) => ArgValue::Int(i),
        Value::Float(f) => ArgValue::Number(f),
        Value::Bool(b) => ArgValue::Bool(b),
        Value::Str(s) => ArgValue::Str(s),
        // No parameter takes either.
        Value::Null | Value::Bytes(_) => ArgValue::Null,
    }
}

const HEX: &[u8; 16] = b"0123456789abcdef";
