//! # dcp-device
//!
//! A `no_std`, allocation-free, sans-IO runtime for DCP devices.
//!
//! You describe the device with the [`Device`] trait: a static intent table
//! plus `call` and (optionally) `dry_run` handlers. The runtime does
//! everything else: frame parsing, dispatch, status replies, optional wire
//! HMAC, and COBS/CRC framing for byte streams. It never touches hardware;
//! feed it bytes from any UART, USB-CDC, BLE or MQTT driver and write back
//! what it returns.
//!
//! Two guarantees come from the types rather than from convention:
//!
//! * `dry_run` takes `&self`, so a dry-run handler cannot mutate device
//!   state, and it is only invoked for intents that declare `dry_run`. Other
//!   dry-runs are refused with `denied` before user code runs.
//! * Intent ids are computed at compile time from names with
//!   [`dcp_wire::intent_id`], so the firmware image holds no strings.
//!
//! ```
//! use dcp_device::{Device, IntentDecl, Endpoint};
//! use dcp_wire::{cbor::{MapReader, MapWriter}, intent_id, Status};
//!
//! const SET: u16 = intent_id("set_brightness");
//! const READ: u16 = intent_id("read_brightness");
//!
//! struct Lamp { level: f64 }
//!
//! impl Device for Lamp {
//!     const INTENTS: &'static [IntentDecl] =
//!         &[IntentDecl::new("set_brightness").dry_run(), IntentDecl::new("read_brightness")];
//!
//!     fn call(&mut self, id: u16, p: MapReader<'_>, r: &mut MapWriter<'_>) -> Result<(), Status> {
//!         match id {
//!             SET => { self.level = level(p)?; Ok(()) }
//!             READ => { r.float("value", self.level).map_err(|_| Status::Busy)?; Ok(()) }
//!             _ => Err(Status::UnknownIntent),
//!         }
//!     }
//!
//!     fn dry_run(&self, _id: u16, p: MapReader<'_>, r: &mut MapWriter<'_>) -> Result<(), Status> {
//!         r.float("would_set", level(p)?).map_err(|_| Status::Busy)?;
//!         Ok(())
//!     }
//! }
//!
//! fn level(p: MapReader<'_>) -> Result<f64, Status> {
//!     let v = p.get("level").ok().flatten().and_then(|v| v.as_f64()).ok_or(Status::Range)?;
//!     if (0.0..=100.0).contains(&v) { Ok(v) } else { Err(Status::Range) }
//! }
//!
//! let mut ep = Endpoint::new(Lamp { level: 0.0 });
//! # let _ = &mut ep;
//! ```
#![no_std]
#![forbid(unsafe_code)]
#![warn(missing_docs)]

pub use dcp_wire;

use dcp_wire::cbor::{MapReader, MapWriter};
use dcp_wire::cobs::{Deframer, wrap};
use dcp_wire::{Error, HEADER_LEN, Header, Kind, Status, WIRE_VERSION, intent_id};

#[cfg(feature = "hmac")]
use dcp_wire::HMAC_LEN;
#[cfg(not(feature = "hmac"))]
const HMAC_LEN: usize = 0;

/// One row of the static intent table.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IntentDecl {
    /// `CRC-16/CCITT(name)`.
    pub id: u16,
    /// Whether the intent accepts `dry-run` frames.
    pub dry_run: bool,
}

impl IntentDecl {
    /// Declare an intent by name (hashed at compile time in `const` context).
    pub const fn new(name: &str) -> Self {
        IntentDecl {
            id: intent_id(name),
            dry_run: false,
        }
    }

    /// Mark the intent as supporting dry-run.
    pub const fn dry_run(self) -> Self {
        IntentDecl {
            dry_run: true,
            ..self
        }
    }
}

/// Returns the first pair of intents whose ids collide, if any.
///
/// CRC-16 ids are not collision-free; call this in a test or `const` assert.
pub const fn find_collision(table: &[IntentDecl]) -> Option<(usize, usize)> {
    let mut i = 0;
    while i < table.len() {
        let mut j = i + 1;
        while j < table.len() {
            if table[i].id == table[j].id {
                return Some((i, j));
            }
            j += 1;
        }
        i += 1;
    }
    None
}

/// A DCP device: a static intent table and its handlers.
pub trait Device {
    /// Every intent the device implements, as declared in its manifest.
    const INTENTS: &'static [IntentDecl];

    /// Apply a `call`. Write return values into `reply`; leave it empty for
    /// a plain write acknowledgement. Return `Err(status)` to send an error frame.
    fn call(
        &mut self,
        intent: u16,
        params: MapReader<'_>,
        reply: &mut MapWriter<'_>,
    ) -> Result<(), Status>;

    /// Predict the result of a call without side effects. Only invoked for
    /// intents declared with [`IntentDecl::dry_run`].
    fn dry_run(
        &self,
        intent: u16,
        params: MapReader<'_>,
        reply: &mut MapWriter<'_>,
    ) -> Result<(), Status> {
        let _ = (intent, params, reply);
        Err(Status::Denied)
    }
}

/// Frame-level endpoint, for transports that carry one frame per message
/// (MQTT, BLE GATT, WebSocket, loopback).
pub struct Endpoint<D> {
    device: D,
    #[cfg(feature = "hmac")]
    secret: Option<([u8; 64], usize)>,
}

impl<D: Device> Endpoint<D> {
    /// Wrap a device.
    pub const fn new(device: D) -> Self {
        Endpoint {
            device,
            #[cfg(feature = "hmac")]
            secret: None,
        }
    }

    /// Enable per-frame wire HMAC (SPEC §7). Secrets longer than 64 bytes are rejected.
    #[cfg(feature = "hmac")]
    pub fn set_wire_secret(&mut self, secret: &[u8]) -> Result<(), Error> {
        let mut buf = [0u8; 64];
        buf.get_mut(..secret.len())
            .ok_or(Error::BufferFull)?
            .copy_from_slice(secret);
        self.secret = Some((buf, secret.len()));
        Ok(())
    }

    /// Borrow the device.
    pub fn device(&self) -> &D {
        &self.device
    }

    /// Mutably borrow the device (e.g. to update sensor readings).
    pub fn device_mut(&mut self) -> &mut D {
        &mut self.device
    }

    /// Handle one inbound frame. Writes the response frame into `out` and
    /// returns its length, or `None` if the frame is dropped silently (bad
    /// version, truncated header, failed HMAC).
    pub fn handle_frame(&mut self, frame: &[u8], out: &mut [u8]) -> Option<usize> {
        let frame = self.unsign(frame)?;
        if frame.len() < HEADER_LEN || frame[0] != WIRE_VERSION {
            return None;
        }
        let seq = u16::from_be_bytes([frame[2], frame[3]]);
        let iid = u16::from_be_bytes([frame[4], frame[5]]);
        let kind = match Kind::try_from(frame[1]) {
            Ok(k @ (Kind::Call | Kind::DryRun)) => k,
            _ => return self.error(seq, iid, Status::Denied, out),
        };
        let Some(decl) = D::INTENTS.iter().find(|d| d.id == iid) else {
            return self.error(seq, iid, Status::UnknownIntent, out);
        };
        let params = match MapReader::new(&frame[HEADER_LEN..]) {
            Ok(p) if p.validate().is_ok() => p,
            _ => return self.error(seq, iid, Status::Denied, out),
        };
        if kind == Kind::DryRun && !decl.dry_run {
            return self.error(seq, iid, Status::Denied, out);
        }

        let body_end = out.len().checked_sub(HMAC_LEN)?;
        let result = {
            let mut reply = MapWriter::new(out.get_mut(HEADER_LEN..body_end)?).ok()?;
            let r = match kind {
                Kind::DryRun => self.device.dry_run(iid, params, &mut reply),
                _ => self.device.call(iid, params, &mut reply),
            };
            r.map(|()| reply.finish())
        };
        match result {
            Ok(body_len) => self.finish(Header::new(Kind::Reply, seq, iid), body_len, out),
            Err(status) => self.error(seq, iid, status, out),
        }
    }

    /// Build an unsolicited event frame (`seq` 0, as the reference firmware does).
    pub fn event(
        &mut self,
        event_id: u16,
        payload: impl FnOnce(&mut MapWriter<'_>) -> Result<(), Error>,
        out: &mut [u8],
    ) -> Result<usize, Error> {
        let body_end = out.len().checked_sub(HMAC_LEN).ok_or(Error::BufferFull)?;
        let mut w = MapWriter::new(out.get_mut(HEADER_LEN..body_end).ok_or(Error::BufferFull)?)?;
        payload(&mut w)?;
        let n = w.finish();
        self.finish(Header::new(Kind::Event, 0, event_id), n, out)
            .ok_or(Error::BufferFull)
    }

    fn error(&self, seq: u16, iid: u16, status: Status, out: &mut [u8]) -> Option<usize> {
        let body_end = out.len().checked_sub(HMAC_LEN)?;
        let mut w = MapWriter::new(out.get_mut(HEADER_LEN..body_end)?).ok()?;
        w.int("status", status as i64).ok()?;
        let n = w.finish();
        self.finish(Header::new(Kind::Error, seq, iid), n, out)
    }

    fn finish(&self, header: Header, body_len: usize, out: &mut [u8]) -> Option<usize> {
        out.get_mut(..HEADER_LEN)?
            .copy_from_slice(&header.to_bytes());
        #[allow(unused_mut)]
        let mut len = HEADER_LEN + body_len;
        #[cfg(feature = "hmac")]
        if let Some((key, klen)) = &self.secret {
            len = dcp_wire::hmac::sign_in_place(&key[..*klen], out, len).ok()?;
        }
        Some(len)
    }

    #[cfg(feature = "hmac")]
    fn unsign<'f>(&self, frame: &'f [u8]) -> Option<&'f [u8]> {
        match &self.secret {
            Some((key, klen)) => dcp_wire::hmac::verify(&key[..*klen], frame).ok(),
            None => Some(frame),
        }
    }

    #[cfg(not(feature = "hmac"))]
    fn unsign<'f>(&self, frame: &'f [u8]) -> Option<&'f [u8]> {
        Some(frame)
    }
}

/// Byte-stream endpoint for UART, RS-485 and USB-CDC: COBS + CRC framing
/// on top of [`Endpoint`]. `N` bounds the frame size in both directions.
pub struct StreamEndpoint<D, const N: usize> {
    endpoint: Endpoint<D>,
    rx: Deframer<N>,
    scratch: [u8; N],
}

impl<D: Device, const N: usize> StreamEndpoint<D, N> {
    /// Wrap a device.
    pub const fn new(device: D) -> Self {
        StreamEndpoint {
            endpoint: Endpoint::new(device),
            rx: Deframer::new(),
            scratch: [0; N],
        }
    }

    /// The frame-level endpoint (for `set_wire_secret`, device access).
    pub fn endpoint(&mut self) -> &mut Endpoint<D> {
        &mut self.endpoint
    }

    /// Feed one received byte. When it completes a frame that needs an
    /// answer, the wire bytes to transmit are written to `out` and their
    /// length returned. `out` should hold [`dcp_wire::cobs::max_wire_len`]`(N)`.
    pub fn push(&mut self, byte: u8, out: &mut [u8]) -> Option<usize> {
        let frame = self.rx.push(byte)?.ok()?;
        let n = self.endpoint.handle_frame(frame, &mut self.scratch)?;
        wrap(&self.scratch[..n], out).ok()
    }

    /// Build the wire bytes of an event.
    pub fn event(
        &mut self,
        event_id: u16,
        payload: impl FnOnce(&mut MapWriter<'_>) -> Result<(), Error>,
        out: &mut [u8],
    ) -> Result<usize, Error> {
        let n = self.endpoint.event(event_id, payload, &mut self.scratch)?;
        wrap(&self.scratch[..n], out)
    }
}
