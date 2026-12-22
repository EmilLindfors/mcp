//! Atlas Scientific EZO circuits in I2C mode, for programs that mustn't wait.
//!
//! A command is text. The answer is read later, and starts with a status byte.
//! Reading too early gives "not ready". An [`Exchange`] sends one command and
//! fetches the answer when it's due.
//!
//! The commands and times are those of Atlas' own library and of measurements on
//! real circuits.
#![no_std]
#![forbid(unsafe_code)]

#[cfg(feature = "sim")]
extern crate std;

mod chips;
mod exchange;
mod line;
#[cfg(feature = "sim")]
pub mod sim;

pub use chips::{CHIPS, COMMON, Chip, Point, SHORT_MS, chip};
pub use exchange::{Exchange, PATIENCE_MS, Status, decimal};
pub use line::Line;
