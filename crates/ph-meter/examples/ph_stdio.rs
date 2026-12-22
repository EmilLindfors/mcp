//! The pH meter with simulated Atlas circuits, over MCP stdio.
//!
//! ```sh
//! cargo run -p ph-meter --example ph_stdio
//! ```
//!
//! The probe starts in pH 7 buffer. To move it while the meter runs, write a line
//! such as `ph 4.00` to the file that `PH_SIM_PROBES` names. Nothing is remembered
//! when it stops.

use std::time::{SystemTime, UNIX_EPOCH};

use atlas_ezo::sim::{Fault, bus};
use mcp_rs::host::{Host, serve_stdio};
use ph_meter::{Config, Memory, PhMeter, RECORD};

struct Forgetful;

impl Memory for Forgetful {
    fn load(&mut self) -> [u8; RECORD] {
        [0xff; RECORD]
    }

    fn forget(&mut self) -> bool {
        true
    }

    fn save(&mut self, _: &[u8; RECORD]) {}
}

fn main() {
    let probes = std::env::var("PH_SIM_PROBES").ok();
    let (world, i2c) = bus(Fault::None);
    let config = Config {
        unix_time: || Some(SystemTime::now().duration_since(UNIX_EPOCH).ok()?.as_secs()),
        calibrate_every_days: Some(30),
    };
    let meter = PhMeter::new(i2c, Forgetful, config);
    serve_stdio(Host::new(meter), move |_, now| {
        let mut world = world.borrow_mut();
        world.now_ms = now;
        if let Some(path) = &probes {
            world.follow(path);
        }
    });
}
