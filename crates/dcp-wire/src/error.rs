use core::fmt;

/// Errors produced while encoding or decoding DCP frames.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Error {
    /// Input ended before a complete structure was read.
    Truncated,
    /// The output buffer is too small.
    BufferFull,
    /// The `ver` byte is not one this implementation understands.
    UnsupportedVersion(u8),
    /// The `kind` byte is not a known [`crate::Kind`].
    UnknownKind(u8),
    /// The body is not a CBOR map, or uses CBOR this crate does not support.
    Cbor,
    /// A map has more entries than the DCP subset allows (23).
    TooManyEntries,
    /// A text string is not valid UTF-8.
    Utf8,
    /// COBS stuffing is malformed.
    Cobs,
    /// The UART CRC-16 trailer does not match.
    Crc,
    /// The wire HMAC is missing or does not verify.
    Hmac,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Truncated => f.write_str("input truncated"),
            Error::BufferFull => f.write_str("output buffer full"),
            Error::UnsupportedVersion(v) => write!(f, "unsupported wire version {v}"),
            Error::UnknownKind(k) => write!(f, "unknown frame kind 0x{k:02x}"),
            Error::Cbor => f.write_str("malformed or unsupported CBOR"),
            Error::TooManyEntries => f.write_str("CBOR map exceeds 23 entries"),
            Error::Utf8 => f.write_str("invalid UTF-8 in text string"),
            Error::Cobs => f.write_str("malformed COBS encoding"),
            Error::Crc => f.write_str("CRC mismatch"),
            Error::Hmac => f.write_str("wire HMAC verification failed"),
        }
    }
}

impl core::error::Error for Error {}
