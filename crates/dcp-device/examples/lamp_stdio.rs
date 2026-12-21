//! Run the lamp device over stdin/stdout with UART framing (COBS + CRC).
//!
//! Lets any host-side Bridge drive the Rust runtime as if it were a serial
//! port, e.g. via `socat` or a subprocess. Set `DCP_WIRE_SECRET` (hex) and
//! build with `--features hmac` to enable wire signing.
//!
//! To exercise events, pass a pipe and set `DCP_CONTROL_FD` to its read end:
//! each byte written there acts like a motion-sensor interrupt and emits a
//! `motion_detected` event. (A separate channel is needed because any byte
//! value other than 0x00 can occur inside a COBS frame.)

#[path = "common/lamp.rs"]
mod lamp;

use std::io::{Read, Write};
use std::sync::mpsc;

use dcp_device::StreamEndpoint;
use dcp_wire::cobs::max_wire_len;

const N: usize = 256;

enum Input {
    Rx(u8),
    Motion,
}

fn main() {
    let mut ep = StreamEndpoint::<lamp::Lamp, N>::new(lamp::Lamp::default());

    #[cfg(feature = "hmac")]
    if let Ok(hex) = std::env::var("DCP_WIRE_SECRET") {
        let key: Vec<u8> = (0..hex.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).expect("hex secret"))
            .collect();
        ep.endpoint()
            .set_wire_secret(&key)
            .expect("secret <= 64 bytes");
        eprintln!("lamp: wire signing on");
    }

    let (tx, rx) = mpsc::channel();
    let uart = tx.clone();
    std::thread::spawn(move || {
        for b in std::io::stdin().lock().bytes() {
            let Ok(b) = b else { break };
            if uart.send(Input::Rx(b)).is_err() {
                break;
            }
        }
    });
    if let Some(fd) = std::env::var("DCP_CONTROL_FD")
        .ok()
        .and_then(|s| s.parse().ok())
    {
        use std::os::fd::FromRawFd;
        // SAFETY: the parent process hands us this descriptor for our exclusive use.
        let mut ctl = unsafe { std::fs::File::from_raw_fd(fd) };
        std::thread::spawn(move || {
            let mut b = [0u8; 1];
            while ctl.read_exact(&mut b).is_ok() {
                if tx.send(Input::Motion).is_err() {
                    break;
                }
            }
        });
    } else {
        drop(tx);
    }

    let mut out = [0u8; max_wire_len(N)];
    let mut stdout = std::io::stdout().lock();
    for input in rx {
        let n = match input {
            Input::Rx(b) => ep.push(b, &mut out),
            Input::Motion => ep
                .event(
                    lamp::MOTION_DETECTED,
                    |w| w.float("confidence", 0.87).map(|_| ()),
                    &mut out,
                )
                .ok(),
        };
        if let Some(n) = n {
            stdout
                .write_all(&out[..n])
                .and_then(|()| stdout.flush())
                .expect("stdout");
        }
    }
}
