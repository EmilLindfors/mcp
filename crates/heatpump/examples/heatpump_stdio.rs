//! A simulated heat pump served over MCP stdio.
//!
//! ```sh
//! cargo run -p heatpump --example heatpump_stdio
//! ```
//!
//! `HEATPUMP_SIM_FAULT` injects a fault from the start:
//! - `blocked`: IR is transmitted but never reaches the unit. The MCP client
//!   sees exactly the same as without the fault, because IR has no
//!   acknowledgement. Only this simulator's log on stderr tells them apart;
//! - `driver_error`: the IR LED driver fails and nothing is transmitted.

use heatpump::{Command, HeatPump, IrError, IrSink};
use mcp_rs::host::{Host, serve_stdio};

#[derive(Debug, Clone, Copy, PartialEq)]
enum Fault {
    None,
    Blocked,
    DriverError,
}

struct SimIr(Fault);

impl IrSink for SimIr {
    fn send(&mut self, cmd: &Command) -> Result<(), IrError> {
        match self.0 {
            Fault::None => eprintln!("[sim] unit received {cmd:?}"),
            Fault::Blocked => eprintln!("[sim] unit never received {cmd:?}"),
            Fault::DriverError => return Err(IrError),
        }
        Ok(())
    }
}

fn main() {
    let fault = match std::env::var("HEATPUMP_SIM_FAULT").as_deref() {
        Err(_) | Ok("") => Fault::None,
        Ok("blocked") => Fault::Blocked,
        Ok("driver_error") => Fault::DriverError,
        Ok(other) => {
            eprintln!("[sim] unknown HEATPUMP_SIM_FAULT '{other}'");
            std::process::exit(2);
        }
    };
    eprintln!("[sim] fault: {fault:?}");
    serve_stdio(Host::new(HeatPump::new(SimIr(fault))), |_, _| {});
}
