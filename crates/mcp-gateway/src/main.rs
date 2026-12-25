//! `mcp-gateway --port /dev/ttyACM0`
//!
//! Serves a device on a serial port as an MCP server on stdio: the RGB light or
//! the spectral eye. Add it to an MCP client, for example:
//!
//! ```sh
//! claude mcp add esp32-light -- /path/to/mcp-gateway --port /dev/ttyACM0
//! ```

use std::time::Duration;

use mcp_gateway::SerialDevice;
use mcp_rs::host::{Host, serve_stdio};

fn main() {
    let mut args = std::env::args().skip(1);
    let mut port = String::from(if cfg!(target_os = "macos") {
        "/dev/cu.usbmodem101"
    } else {
        "/dev/ttyACM0"
    });
    while let Some(a) = args.next() {
        match a.as_str() {
            "--port" | "-p" => port = args.next().expect("--port needs a path"),
            "--help" | "-h" => {
                eprintln!("usage: mcp-gateway [--port PATH]");
                return;
            }
            other => {
                eprintln!("unknown argument {other}");
                std::process::exit(2);
            }
        }
    }

    let serial = serialport::new(&port, 115_200)
        .timeout(Duration::from_millis(20))
        // Toggling DTR/RTS can reset an ESP32's USB-Serial-JTAG into the bootloader.
        .dtr_on_open(false)
        .open()
        .unwrap_or_else(|e| {
            eprintln!("[gateway] can't open {port}: {e}");
            std::process::exit(1);
        });

    let known = [
        (rgb_light::TOOLS, [].as_slice()),
        (spectral_eye::TOOLS, spectral_eye::EVENTS),
        (whiskers::TOOLS, whiskers::EVENTS),
        (camera::TOOLS, &[]),
    ];
    let device = match SerialDevice::connect(serial, &known, Duration::from_millis(1_500)) {
        Ok(d) => d,
        Err(e) => {
            eprintln!("[gateway] {e}");
            std::process::exit(1);
        }
    };
    use mcp_device::device::Device;
    let (name, version) = device.info();
    eprintln!("[gateway] connected to {name} {version} on {port}; serving MCP on stdio");
    serve_stdio(Host::new(device), |_, _| {});
}
