//! A simulated heat pump on the official Rust SDK, over stdio.
//! `HEATPUMP_SIM_FAULT` is `blocked` (IR never arrives, which nobody can tell)
//! or `driver_error`.

use heatpump::{Command, HeatPump, IrError, IrSink};

struct SimIr {
    blocked: bool,
    broken: bool,
}

impl IrSink for SimIr {
    fn send(&mut self, command: &Command) -> Result<(), IrError> {
        if self.broken {
            return Err(IrError);
        }
        let arrived = if self.blocked { "never " } else { "" };
        eprintln!("[sim] unit {arrived}received {command:?}");
        Ok(())
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let fault = std::env::var("HEATPUMP_SIM_FAULT").unwrap_or_default();
    if !["", "blocked", "driver_error"].contains(&fault.as_str()) {
        return Err(format!("unknown HEATPUMP_SIM_FAULT '{fault}'").into());
    }
    let ir = SimIr {
        blocked: fault == "blocked",
        broken: fault == "driver_error",
    };
    device_rmcp_server::serve_stdio(move || HeatPump::new(ir)).await
}
