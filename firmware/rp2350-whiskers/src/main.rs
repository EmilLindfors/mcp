//! The whiskers on an RP2350, for `mcp-gateway` on a computer. They are the same
//! `whiskers` code that the host tests and the simulator run.
#![cfg_attr(target_os = "none", no_std, no_main)]

#[cfg(target_os = "none")]
mod board;

#[cfg(not(target_os = "none"))]
fn main() {}
