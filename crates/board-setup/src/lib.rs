//! Gives a board what it needs to be on the network, without building it into the
//! firmware.
//!
//! A program on the computer sends one line over USB: the WiFi network, and the
//! names and addresses that clients use for the board. The board makes a token, a
//! TLS key and a certificate, stores them, and answers with the token and the
//! certificate. The key never leaves the board.
//!
//! Both lines are JSON, since the board also prints other text there.
#![no_std]
#![deny(unsafe_code)]

mod answer;
#[cfg(feature = "make")]
mod make;
mod request;
mod settings;

pub use answer::{ANSWER, checked};
#[cfg(feature = "make")]
pub use make::{Error, Made, make};
pub use request::{Name, Request, names};
pub use settings::{SIZE, Settings};

/// Longest line that the board has to read, without the line ending.
pub const LINE: usize = 1024;
