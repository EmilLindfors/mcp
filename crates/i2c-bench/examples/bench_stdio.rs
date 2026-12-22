//! The I2C tools with simulated Atlas circuits, over MCP stdio.
//!
//! ```sh
//! cargo run -p i2c-bench --features sim --example bench_stdio
//! ```
//!
//! The pH probe starts in pH 7 buffer. To move a probe while it runs, write a
//! line such as `ph 4.00` to the file that `BENCH_SIM_PROBES` names.
//!
//! `BENCH_SIM_FAULT=uart_mode|bus_stuck|worn_probe|loose_wire` breaks something.

use i2c_bench::Bench;
use i2c_bench::sim::{Fault, bus};
use mcp_host::{Host, serve_stdio};

fn main() {
    let fault = match std::env::var("BENCH_SIM_FAULT").as_deref() {
        Err(_) | Ok("") => Fault::None,
        Ok("uart_mode") => Fault::UartMode,
        Ok("bus_stuck") => Fault::BusStuck,
        Ok("worn_probe") => Fault::WornProbe,
        Ok("loose_wire") => Fault::LooseWire,
        Ok(other) => panic!("unknown BENCH_SIM_FAULT {other}"),
    };
    let probes = std::env::var("BENCH_SIM_PROBES").ok();
    let mut seen = String::new();
    let (world, i2c) = bus(fault);
    serve_stdio(Host::new(Bench::new(i2c)), move |_, now| {
        let mut world = world.borrow_mut();
        world.now_ms = now;
        let Some(text) = probes
            .as_ref()
            .and_then(|p| std::fs::read_to_string(p).ok())
        else {
            return;
        };
        if text != seen {
            for line in text.lines() {
                if let Some((chip, value)) = line.split_once(' ') {
                    if let Ok(value) = value.trim().parse() {
                        eprintln!("[sim] {chip} probe is now in {value}");
                        world.put(chip, value);
                    }
                }
            }
            seen = text;
        }
    });
}
