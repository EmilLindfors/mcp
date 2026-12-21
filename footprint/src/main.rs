//! Footprint probe: a bare-metal "UART echo" baseline versus the same loop
//! running the DCP lamp device. Build with and without `--features dcp`
//! (and `hmac`) and diff the section sizes. Mirrors the reference repo's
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
