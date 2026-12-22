//! ESP32-C6 RGB light speaking the `mcp-serial` binding over the built-in
//! USB-Serial-JTAG port, for `mcp-gateway` on a computer. The light logic,
//! policy and verification are the same `rgb-light` code the host tests and
//! simulator run.
//!
//! Nothing else may write to the USB serial port: it carries binary frames.
#![no_std]
#![no_main]

use esp_hal::Blocking;
use esp_hal::usb::usb_serial_jtag::UsbSerialJtag;
use esp32c6_light::now_ms;
use mcp_serial::DeviceLink;

esp_bootloader_esp_idf::esp_app_desc!();

/// The largest call has six numeric parameters and two control fields.
type Link = DeviceLink<1024, 256>;
/// Bound time away from lease and effect processing even on a slow link.
const TX_TIMEOUT_MS: u64 = 50;

/// Write without blocking forever when no host is reading the port.
fn send(usb: &mut UsbSerialJtag<'_, Blocking>, bytes: &[u8]) {
    let start = now_ms();
    for &b in bytes {
        loop {
            match usb.write_byte_nb(b) {
                Ok(()) => break,
                Err(nb::Error::WouldBlock) if now_ms() - start < TX_TIMEOUT_MS => {}
                Err(_) => return, // host gone: drop the rest of the frame
            }
        }
    }
    while let Err(nb::Error::WouldBlock) = usb.flush_tx_nb() {
        if now_ms() - start >= TX_TIMEOUT_MS {
            return;
        }
    }
}

#[esp_hal::main]
fn main() -> ! {
    let p = esp_hal::init(esp_hal::Config::default());
    let mut light = esp32c6_light::light(p.RMT, p.GPIO8, p.I2C0, p.GPIO6, p.GPIO7);

    let mut usb = UsbSerialJtag::new(p.USB_DEVICE);
    let mut link = Link::new();
    let mut out = [0u8; Link::OUT_LEN];

    loop {
        // Poll even during a continuous stream of incoming bytes.
        for _ in 0..64 {
            let Ok(b) = usb.read_byte() else { break };
            if let Some(n) = link.push(&mut light, b, now_ms(), &mut out) {
                send(&mut usb, &out[..n]);
                break;
            }
        }
        if let Some(n) = link.poll(&mut light, now_ms(), &mut out) {
            send(&mut usb, &out[..n]);
        }
    }
}

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    esp_hal::system::software_reset()
}
