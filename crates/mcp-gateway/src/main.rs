//! `mcp-gateway --port /dev/ttyACM0 [--remember FILE]`
//!
//! Serves a device on a serial port as an MCP server on stdio: the RGB light,
//! the eye, the whiskers or the camera. Add it to an MCP client, for example:
//!
//! ```sh
//! claude mcp add esp32-light -- /path/to/mcp-gateway --port /dev/ttyACM0
//! ```
//!
//! With `--remember`, the camera keeps its last picture in that file. `look` then
//! returns that one, too, so that an agent sees what has changed.

use std::time::Duration;

use camera::remember::Remembering;
use mcp_device::device::Device;
use mcp_gateway::SerialDevice;
use mcp_rs::host::{Host, serve_stdio};

fn main() {
    let mut args = std::env::args().skip(1);
    let mut port = String::from(if cfg!(target_os = "macos") {
        "/dev/cu.usbmodem101"
    } else {
        "/dev/ttyACM0"
    });
    let mut remember = None;
    while let Some(a) = args.next() {
        match a.as_str() {
            "--port" | "-p" => port = args.next().expect("--port needs a path"),
            "--remember" => remember = Some(args.next().expect("--remember needs a file")),
            "--help" | "-h" => {
                eprintln!("usage: mcp-gateway [--port PATH] [--remember FILE]");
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
    let (name, version) = device.info();
    eprintln!("[gateway] connected to {name} {version} on {port}; serving MCP on stdio");
    let Some(file) = remember else {
        return serve_stdio(Host::new(device), |_, _| {});
    };
    if name != "camera" {
        eprintln!("[gateway] --remember is only for the camera");
        std::process::exit(2);
    }
    match Remembering::new(device, file.clone().into()) {
        Ok(camera) => serve_stdio(Host::new(camera), |_, _| {}),
        Err(e) => {
            eprintln!("[gateway] can't remember pictures in {file}: {e}");
            std::process::exit(1);
        }
    }
}
