//! The spectral eye on an RP2350, for `mcp-gateway` on a computer. It is the same
//! `spectral-eye` code that the host tests and the simulator run.
//!
//! The USB serial port carries binary frames, so nothing else may write to it.
#![cfg_attr(target_os = "none", no_std, no_main)]

#[cfg(target_os = "none")]
mod board;

#[cfg(not(target_os = "none"))]
fn main() {}
