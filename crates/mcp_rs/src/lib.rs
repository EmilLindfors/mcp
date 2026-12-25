//! # mcp_rs
//!
//! An MCP server that runs on the device itself: `no_std`, no allocator and no
//! `unsafe`. It serves a [`Device`](mcp_device::device::Device) with the device
//! extension.
//!
//! - [`Server::handle`] takes one JSON-RPC message and returns a [`Reply`]. It
//!   serves 2026-07-28 and older versions that start with `initialize`. Nothing
//!   about a client is remembered, except questions that wait for a person.
//! - [`Server::poll`] drives the device and keeps its latest events. Clients that
//!   support the [events extension](https://github.com/modelcontextprotocol/ext-events)
//!   ask for them, which can wake an agent.
//! - [`http`] puts that behind Streamable HTTP. It works on bytes, so it runs
//!   on any network stack.
//! - `net` serves it on a microcontroller with `embassy-net`, if that feature is
//!   enabled.
//! - `host` serves it on a computer, over stdio or HTTP, if the feature `std` is
//!   enabled.
//!
//! A message is read where it was received. A reply is written on demand with
//! [`fmt::Display`], and [`fill`] cuts it into pieces that fit a send buffer.
//! The only memory needed is one buffer for the request and one for the
//! device's state.
#![cfg_attr(not(feature = "std"), no_std)]
#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod events;
#[cfg(feature = "std")]
pub mod host;
pub mod http;
pub mod json;
#[cfg(feature = "embassy-net")]
pub mod net;
mod reply;
mod server;

/// Describes a device and its tools.
pub use mcp_device;
pub use reply::Reply;
pub use server::{Headers, Server};

use core::fmt::{self, Write};

/// The current protocol version.
pub const MODERN: &str = "2026-07-28";
/// Older versions, which start with `initialize`.
pub const LEGACY: &[&str] = &["2025-11-25", "2025-06-18", "2025-03-26"];
/// The extension for events.
pub const EVENTS_ID: &str = "io.modelcontextprotocol/events";
/// The resource with the device's current state.
pub const STATE_URI: &str = "device://local/state";

/// Write the part of `value` that starts at byte `offset` into `buf`. Returns
/// the length. It's shorter than `buf` only at the end.
///
/// Each call formats `value` from the start, so memory is saved at the cost of
/// time.
pub fn fill(value: &impl fmt::Display, offset: usize, buf: &mut [u8]) -> usize {
    struct Window<'b> {
        skip: usize,
        buf: &'b mut [u8],
        len: usize,
    }
    impl Write for Window<'_> {
        fn write_str(&mut self, s: &str) -> fmt::Result {
            let skipped = self.skip.min(s.len());
            self.skip -= skipped;
            let rest = &s.as_bytes()[skipped..];
            let free = &mut self.buf[self.len..];
            let n = rest.len().min(free.len());
            free[..n].copy_from_slice(&rest[..n]);
            self.len += n;
            // Stop formatting once the buffer is full.
            if n < rest.len() {
                Err(fmt::Error)
            } else {
                Ok(())
            }
        }
    }
    let mut window = Window {
        skip: offset,
        buf,
        len: 0,
    };
    let _ = write!(window, "{value}");
    window.len
}

/// The length of `value` in bytes.
pub(crate) fn length(value: &impl fmt::Display) -> usize {
    struct Count(usize);
    impl Write for Count {
        fn write_str(&mut self, s: &str) -> fmt::Result {
            self.0 += s.len();
            Ok(())
        }
    }
    let mut count = Count(0);
    let _ = write!(count, "{value}");
    count.0
}

// Tests the example in the README.
#[cfg(all(doctest, feature = "std"))]
#[doc = include_str!("../README.md")]
struct Readme;
