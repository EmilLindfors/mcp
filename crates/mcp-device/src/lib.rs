//! # mcp-device
//!
//! Physical-world semantics for MCP tools that drive real devices, in a
//! `no_std`, allocation-free crate that runs on the device itself.
//!
//! The premise: validation in a gateway is a convenience, but limits that
//! protect hardware or people must be enforced where the actuator is. So the
//! same static description of a tool drives three things:
//!
//! 1. **Strict argument checking on the device** ([`validate`]): no NaN, no
//!    silent truncation, no string-to-bool coercion, no unknown parameters.
//! 2. **The policy guard** ([`guard`]): leases that the device itself
//!    expires, idempotency keys deduplicated on the device, and minimum
//!    intervals between actuations.
//! 3. **The MCP `tools/list` entry** ([`json`]): JSON Schema with UCUM units,
//!    MCP tool annotations derived from the [`SafetyClass`], and an extension
//!    block under [`EXTENSION_ID`]. It's written with `core::fmt::Write`, so it
//!    can be generated at build time and stored in flash.
//!
//! Results distinguish *applied* from *outcome unknown* ([`Outcome`]), because
//! many actuators (IR, RF, relays without feedback) are send-and-hope.
#![no_std]
#![forbid(unsafe_code)]
#![warn(missing_docs)]

pub mod desc;
pub mod device;
pub mod guard;
pub mod json;
pub mod outcome;
pub mod units;
pub mod validate;

pub use desc::{Event, Field, Fnv, LeaseSpec, Param, ParamKind, SafetyClass, Tool};
pub use guard::{Decision, Guard};
pub use outcome::{Observed, Outcome, Source};
pub use units::Unit;
pub use validate::{ArgValue, Reject};

/// Identifier of this extension in MCP capability negotiation and `_meta`.
///
/// Uses the reverse-DNS form MCP extensions require. A standardised version
/// would live under `io.modelcontextprotocol/`.
pub const EXTENSION_ID: &str = "no.lindfors/device";

/// FNV-1a 64-bit, used to turn idempotency-key strings into fixed-size keys
/// on devices without an allocator. Usable in `const` context.
pub const fn fnv1a64(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    let mut i = 0;
    while i < bytes.len() {
        h ^= bytes[i] as u64;
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
        i += 1;
    }
    h
}

// Tests the example in the README.
#[cfg(doctest)]
#[doc = include_str!("../README.md")]
struct Readme;
