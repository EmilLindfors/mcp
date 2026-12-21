//! # dcp-wire
//!
//! A `no_std`, allocation-free implementation of the
//! [Device Context Protocol](https://github.com/device-context-protocol/dcp)
//! (DCP) v0.3 wire format.
//!
//! ```text
//! ┌────────┬────────┬─────────┬──────────────┬────────────────┬──────────────┐
//! │ ver:u8 │ kind:u8│ seq:u16 │ intent_id:u16│ cbor map (opt) │ hmac16 (opt) │
//! └────────┴────────┴─────────┴──────────────┴────────────────┴──────────────┘
//! ```
//!
//! The crate is split into layers that can be used independently:
//!
//! * [`crc`]: CRC-16/CCITT and compile-time [`intent_id`].
//! * [`frame`]: the 6-byte header, [`Kind`], [`Status`], encode/decode.
//! * [`cbor`]: the CBOR map subset DCP puts on the wire (zero-copy reader,
//!   fixed-buffer writer).
//! * [`cobs`]: COBS + CRC framing for byte-stream transports (UART, USB-CDC,
//!   RS-485), including an incremental [`cobs::Deframer`].
//! * `hmac` (feature `hmac`): optional per-frame truncated HMAC-SHA256.
#![no_std]
#![forbid(unsafe_code)]
#![warn(missing_docs)]

pub mod cbor;
pub mod cobs;
pub mod crc;
mod error;
pub mod frame;
#[cfg(feature = "hmac")]
pub mod hmac;

pub use crc::{crc16_ccitt, intent_id};
pub use error::Error;
pub use frame::{Frame, HEADER_LEN, Header, Kind, Status, WIRE_VERSION};

/// Length of the truncated HMAC-SHA256 tag appended when wire signing is on.
pub const HMAC_LEN: usize = 16;
