//! Footprint probe: a bare-metal "UART echo" baseline versus the same loop
//! running the DCP lamp device. Build with and without `--features dcp`
//! (and `hmac`), or with `mcp` for the MCP server with the RGB light, and diff the section sizes. Mirrors the reference repo's
//! methodology: DCP layer measured over a baseline empty program.
#![no_std]
#![no_main]

#[cfg(feature = "dcp")]
#[path = "../../crates/dcp-device/examples/common/lamp.rs"]
mod lamp;

use core::ptr::{read_volatile, write_volatile};

// Fake MMIO registers; the program is never run, only measured.
const RX: *const u32 = 0x4000_0000 as *const u32;
const TX: *mut u32 = 0x4000_0004 as *mut u32;

fn rx() -> u8 {
    unsafe { read_volatile(RX) as u8 }
}

fn tx(b: u8) {
    unsafe { write_volatile(TX, b as u32) }
}

#[cfg(feature = "dcp")]
const N: usize = 256; // same frame budget as the reference firmware (MAX_FRAME_BYTES)

#[cfg(feature = "dcp")]
static mut EP: dcp_device::StreamEndpoint<lamp::Lamp, N> =
    dcp_device::StreamEndpoint::new(lamp::Lamp {
        level: 0.0,
        fade_ms: 0.0,
        writes: 0,
    });

#[cfg(feature = "dcp")]
static mut OUT: [u8; dcp_wire::cobs::max_wire_len(N)] = [0; dcp_wire::cobs::max_wire_len(N)];

#[cfg(feature = "mcp")]
mod mcp {
    use core::fmt::Write;

    use mcp_rs::Server;
    use mcp_rs::http::{Config, Progress, Receiver, answer, refuse};
    use mcp_rs::mcp_device::device::Device;
    use rgb_light::{DriverError, Led, LightSensor, Rgb, RgbLight};

    struct Pins;

    impl Led for Pins {
        fn write(&mut self, rgb: Rgb) -> Result<(), DriverError> {
            [rgb.r, rgb.g, rgb.b].map(super::tx);
            Ok(())
        }
    }

    impl LightSensor for Pins {
        fn read_lux(&mut self) -> Option<f64> {
            Some(f64::from(super::rx()))
        }
    }

    struct Tx;

    impl Write for Tx {
        fn write_str(&mut self, s: &str) -> core::fmt::Result {
            s.bytes().for_each(super::tx);
            Ok(())
        }
    }

    pub fn run() -> ! {
        let mut server = Server::new(RgbLight::new(Pins, Pins), |b| b.fill_with(super::rx));
        let config = Config {
            path: "/mcp",
            token: "0123456789abcdef",
        };
        let mut request = Receiver::<4096>::new();
        let mut state = [0; 1024];
        let mut now = 0;
        loop {
            now += 1;
            let _ = server.device_mut().poll(now, &mut Tx);
            request.space()[0] = super::rx();
            let _ = match request.received(1, &config) {
                Progress::More => continue,
                Progress::Ready => write!(Tx, "{}", answer(&mut server, &request, now, &mut state)),
                Progress::Refused(status) => write!(Tx, "{}", refuse(status)),
            };
            request.clear();
        }
    }
}

#[cfg(feature = "mcp")]
fn run() -> ! {
    mcp::run()
}

#[cfg(not(feature = "mcp"))]
fn run() -> ! {
    #[cfg(feature = "hmac")]
    unsafe {
        let ep = &mut *core::ptr::addr_of_mut!(EP);
        let _ = ep
            .endpoint()
            .set_wire_secret(b"footprint-probe-wire-secret-32by");
    }
    loop {
        let b = rx();
        #[cfg(not(feature = "dcp"))]
        tx(b);
        #[cfg(feature = "dcp")]
        unsafe {
            let ep = &mut *core::ptr::addr_of_mut!(EP);
            let out = &mut *core::ptr::addr_of_mut!(OUT);
            let n = if b == 0xff {
                ep.event(
                    lamp::MOTION_DETECTED,
                    |w| w.float("confidence", 1.0).map(|_| ()),
                    out,
                )
                .ok()
            } else {
                ep.push(b, out)
            };
            if let Some(n) = n {
                for &x in &out[..n] {
                    tx(x);
                }
            }
        }
    }
}

#[cfg(target_arch = "arm")]
#[cortex_m_rt::entry]
fn main() -> ! {
    run()
}

#[cfg(target_arch = "riscv32")]
#[riscv_rt::entry]
fn main() -> ! {
    run()
}

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    loop {}
}
