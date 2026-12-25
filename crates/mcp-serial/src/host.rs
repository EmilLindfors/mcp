//! Host-side codec: build request frames and parse what the device sends.

use dcp_wire::cbor::{MapReader, MapWriter, Value};
use dcp_wire::cobs::wrap;
use dcp_wire::{Frame, HEADER_LEN, Header, Kind};
use mcp_device::desc::Tool;
use mcp_device::device::CallMeta;
use mcp_device::validate::ArgValue;

use crate::{DISCOVER_ID, KEY_CONFIRMED, KEY_IDEM, PICTURE_ID};

/// Errors building or parsing frames.
#[derive(Debug, Clone, PartialEq)]
pub enum CodecError {
    /// An argument tried to use the serial control namespace.
    ReservedArgument,
    /// Wire-level problem.
    Wire(dcp_wire::Error),
    /// A frame that doesn't fit this binding.
    Unexpected(&'static str),
}

impl From<dcp_wire::Error> for CodecError {
    fn from(e: dcp_wire::Error) -> Self {
        CodecError::Wire(e)
    }
}

/// Something received from the device.
#[derive(Debug, Clone, PartialEq)]
pub enum Incoming {
    /// Answer to `server/discover`.
    Discover {
        /// Sequence number echoed.
        seq: u16,
        /// Device name.
        name: String,
        /// Firmware version.
        version: String,
        /// Digest of its tools and events.
        digest: u64,
    },
    /// A tool result.
    Reply {
        /// Sequence number echoed.
        seq: u16,
        /// Outcome name (`applied`, `verified`, …).
        outcome: String,
        /// `structuredContent` JSON.
        json: String,
        /// Size of the picture that goes with it, in bytes.
        picture: Option<usize>,
    },
    /// A piece of a picture.
    Piece {
        /// Sequence number echoed.
        seq: u16,
        /// At least one byte, from where it was asked for.
        data: Vec<u8>,
    },
    /// A refused call.
    Error {
        /// Sequence number echoed.
        seq: u16,
        /// DCP status code.
        status: i64,
        /// Machine-readable reason (`range`, `deferred`, …).
        code: String,
        /// Offending parameter.
        param: Option<String>,
        /// Retry delay for `deferred`.
        retry_ms: Option<u32>,
    },
    /// Unsolicited event.
    Event {
        /// Event name.
        name: String,
        /// JSON payload.
        json: String,
    },
}

/// Wire bytes for a `server/discover` request.
pub fn discover(seq: u16) -> Vec<u8> {
    frame(Header::new(Kind::Call, seq, DISCOVER_ID), |_| Ok(())).expect("tiny frame")
}

/// Wire bytes to ask for the piece of the last result's picture that starts at `at`.
pub fn piece(seq: u16, at: usize) -> Vec<u8> {
    frame(Header::new(Kind::Call, seq, PICTURE_ID), |m| {
        m.int("at", at as i64)?;
        Ok(())
    })
    .expect("tiny frame")
}

/// Wire bytes for a tool call.
pub fn call<'a>(
    seq: u16,
    tool: &Tool,
    args: impl IntoIterator<Item = (&'a str, ArgValue<'a>)>,
    meta: &CallMeta,
) -> Result<Vec<u8>, CodecError> {
    let kind = if meta.dry_run {
        Kind::DryRun
    } else {
        Kind::Call
    };
    frame(Header::new(kind, seq, tool.id()), |m| {
        for (k, v) in args {
            if k.starts_with('_') {
                return Err(CodecError::ReservedArgument);
            }
            match v {
                ArgValue::Int(i) => m.int(k, i)?,
                ArgValue::Number(f) => m.float(k, f)?,
                ArgValue::Bool(b) => m.bool(k, b)?,
                ArgValue::Str(s) => m.str(k, s)?,
                ArgValue::Null => m.value(k, Value::Null)?,
            };
        }
        if let Some(key) = meta.idempotency_key {
            m.int(KEY_IDEM, key as i64)?;
        }
        if meta.confirmed {
            m.bool(KEY_CONFIRMED, true)?;
        }
        Ok(())
    })
}

fn frame(
    header: Header,
    body: impl FnOnce(&mut MapWriter<'_>) -> Result<(), CodecError>,
) -> Result<Vec<u8>, CodecError> {
    let mut buf = vec![0u8; 2048];
    let mut m = MapWriter::new(&mut buf[HEADER_LEN..])?;
    body(&mut m)?;
    let n = HEADER_LEN + m.finish();
    buf[..HEADER_LEN].copy_from_slice(&header.to_bytes());
    // Leading delimiter: resync the device's deframer before every request.
    let mut out = vec![0u8; 1 + dcp_wire::cobs::max_wire_len(n)];
    let w = wrap(&buf[..n], &mut out[1..])?;
    out.truncate(w + 1);
    Ok(out)
}

fn text(m: &MapReader<'_>, key: &str) -> Option<String> {
    m.get(key)
        .ok()
        .flatten()
        .and_then(|v| v.as_str())
        .map(str::to_string)
}

/// Parse a deframed (COBS/CRC already removed) frame from the device.
pub fn decode(frame: &[u8]) -> Result<Incoming, CodecError> {
    let f = Frame::decode(frame)?;
    let h = f.header;
    let m = MapReader::new(f.body)?;
    m.validate()?;
    match h.kind {
        Kind::Reply if h.intent_id == DISCOVER_ID => Ok(Incoming::Discover {
            seq: h.seq,
            name: text(&m, "name").unwrap_or_default(),
            version: text(&m, "version").unwrap_or_default(),
            digest: text(&m, "digest")
                .and_then(|d| u64::from_str_radix(&d, 16).ok())
                .ok_or(CodecError::Unexpected("digest"))?,
        }),
        Kind::Reply if h.intent_id == PICTURE_ID => Ok(Incoming::Piece {
            seq: h.seq,
            data: m
                .get("d")?
                .and_then(|d| d.as_bytes())
                .filter(|d| !d.is_empty())
                .ok_or(CodecError::Unexpected("piece"))?
                .to_vec(),
        }),
        Kind::Reply => Ok(Incoming::Reply {
            seq: h.seq,
            outcome: text(&m, "o").ok_or(CodecError::Unexpected("outcome"))?,
            json: text(&m, "s").ok_or(CodecError::Unexpected("structuredContent"))?,
            picture: match m.get("p")?.and_then(|p| p.as_i64()) {
                Some(size) => Some(
                    usize::try_from(size).map_err(|_| CodecError::Unexpected("picture size"))?,
                ),
                None => None,
            },
        }),
        Kind::Error => Ok(Incoming::Error {
            seq: h.seq,
            status: m.get("status")?.and_then(|v| v.as_i64()).unwrap_or(1),
            code: text(&m, "code").unwrap_or_else(|| "denied".into()),
            param: text(&m, "param"),
            retry_ms: m.get("retry")?.and_then(|v| v.as_i64()).map(|r| r as u32),
        }),
        Kind::Event => Ok(Incoming::Event {
            name: text(&m, "e").unwrap_or_default(),
            json: text(&m, "s").unwrap_or_else(|| "{}".into()),
        }),
        _ => Err(CodecError::Unexpected("host-bound kind")),
    }
}
