//! The DCP frame: a 6-byte big-endian header followed by an optional CBOR map.

use crate::Error;

/// Value of the `ver` byte for every v0.x frame.
pub const WIRE_VERSION: u8 = 0x01;
/// Size of the fixed header in bytes.
pub const HEADER_LEN: usize = 6;

/// Frame kind (SPEC §4.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum Kind {
    /// Host → device: invoke an intent.
    Call = 0x01,
    /// Device → host: return value, or `{}` as a write acknowledgement.
    Reply = 0x02,
    /// Device → host: unsolicited event.
    Event = 0x03,
    /// Device → host: `{ "status": <int> }`.
    Error = 0x04,
    /// Host → device: like `Call`, but the device must not cause side effects.
    DryRun = 0x81,
}

impl TryFrom<u8> for Kind {
    type Error = Error;
    fn try_from(b: u8) -> Result<Self, Error> {
        Ok(match b {
            0x01 => Kind::Call,
            0x02 => Kind::Reply,
            0x03 => Kind::Event,
            0x04 => Kind::Error,
            0x81 => Kind::DryRun,
            other => return Err(Error::UnknownKind(other)),
        })
    }
}

/// Status codes carried in `Error` frames (SPEC §4.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum Status {
    /// Reserved; never sent in an error frame.
    Ok = 0,
    /// Generic refusal (malformed body, unsupported kind, dry-run unsupported).
    Denied = 1,
    /// A parameter is outside its declared range.
    Range = 2,
    /// The device cannot handle the call right now.
    Busy = 3,
    /// No handler is registered for the `intent_id`.
    UnknownIntent = 4,
    /// The caller lacks the required capability.
    CapabilityRequired = 5,
}

impl Status {
    /// Canonical string form used by Bridges when talking to MCP callers.
    pub const fn as_str(self) -> &'static str {
        match self {
            Status::Ok => "ok",
            Status::Denied => "denied",
            Status::Range => "range",
            Status::Busy => "busy",
            Status::UnknownIntent => "unknown_intent",
            Status::CapabilityRequired => "capability_required",
        }
    }

    /// Map a numeric status from the wire. Unknown values become `Denied`,
    /// matching the reference Bridge's fallback.
    pub const fn from_code(code: i64) -> Status {
        match code {
            0 => Status::Ok,
            2 => Status::Range,
            3 => Status::Busy,
            4 => Status::UnknownIntent,
            5 => Status::CapabilityRequired,
            _ => Status::Denied,
        }
    }
}

/// The fixed 6-byte frame header.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Header {
    /// Frame kind.
    pub kind: Kind,
    /// Caller-chosen sequence number, echoed in replies.
    pub seq: u16,
    /// CRC-16 of the intent or event name.
    pub intent_id: u16,
}

impl Header {
    /// Build a header.
    pub const fn new(kind: Kind, seq: u16, intent_id: u16) -> Self {
        Header {
            kind,
            seq,
            intent_id,
        }
    }

    /// Serialize to the 6 on-wire bytes.
    pub const fn to_bytes(&self) -> [u8; HEADER_LEN] {
        let s = self.seq.to_be_bytes();
        let i = self.intent_id.to_be_bytes();
        [WIRE_VERSION, self.kind as u8, s[0], s[1], i[0], i[1]]
    }

    /// Parse the 6-byte header. Rejects `ver != 0x01` (SPEC §8.4).
    pub fn from_bytes(b: &[u8]) -> Result<Self, Error> {
        if b.len() < HEADER_LEN {
            return Err(Error::Truncated);
        }
        if b[0] != WIRE_VERSION {
            return Err(Error::UnsupportedVersion(b[0]));
        }
        Ok(Header {
            kind: Kind::try_from(b[1])?,
            seq: u16::from_be_bytes([b[2], b[3]]),
            intent_id: u16::from_be_bytes([b[4], b[5]]),
        })
    }
}

/// A decoded frame borrowing its CBOR body from the input buffer.
///
/// An empty `body` is equivalent to the empty map `{}` (SPEC §4); use
/// [`crate::cbor::MapReader::new`], which accepts both forms.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Frame<'a> {
    /// The fixed header.
    pub header: Header,
    /// Raw CBOR map bytes (possibly empty).
    pub body: &'a [u8],
}

impl<'a> Frame<'a> {
    /// Decode an unsigned frame (header + body). For signed frames, strip the
    /// tag first with `hmac::verify`.
    pub fn decode(bytes: &'a [u8]) -> Result<Self, Error> {
        let header = Header::from_bytes(bytes)?;
        Ok(Frame {
            header,
            body: &bytes[HEADER_LEN..],
        })
    }

    /// Write `header || body` into `out`, returning the number of bytes used.
    pub fn encode(header: &Header, body: &[u8], out: &mut [u8]) -> Result<usize, Error> {
        let n = HEADER_LEN + body.len();
        let dst = out.get_mut(..n).ok_or(Error::BufferFull)?;
        dst[..HEADER_LEN].copy_from_slice(&header.to_bytes());
        dst[HEADER_LEN..].copy_from_slice(body);
        Ok(n)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn header_roundtrip() {
        let h = Header::new(Kind::DryRun, 0xff01, 0x7a22);
        let b = h.to_bytes();
        assert_eq!(b, [0x01, 0x81, 0xff, 0x01, 0x7a, 0x22]);
        assert_eq!(Header::from_bytes(&b).unwrap(), h);
    }

    #[test]
    fn rejects_other_versions() {
        assert_eq!(
            Header::from_bytes(&[0x02, 0x01, 0, 0, 0, 0]),
            Err(Error::UnsupportedVersion(2))
        );
    }

    #[test]
    fn rejects_unknown_kind() {
        assert_eq!(
            Header::from_bytes(&[0x01, 0x05, 0, 0, 0, 0]),
            Err(Error::UnknownKind(5))
        );
    }
}
