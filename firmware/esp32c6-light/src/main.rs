//! ESP32-C6 RGB light speaking the `mcp-serial` binding over the built-in
//! USB-Serial-JTAG port. The light logic, policy and verification are the
//! same `rgb-light` code the host tests and simulator run.
//!
//! Hardware:
//! - the board's addressable RGB LED (WS2812-type) on [`LED_PIN`];
//! - optional BH1750 light sensor on I2C ([`SDA_PIN`]/[`SCL_PIN`], address
//!   0x23), pointed at the LED. Without it, results stay `unverified`.
//!
//! Nothing else may write to the USB serial port: it carries binary frames
//! for `mcp-gateway`.
#![no_std]
#![no_main]

use esp_hal::Blocking;
use esp_hal::delay::Delay;
use esp_hal::i2c::master::{Config as I2cConfig, I2c};
use esp_hal::rmt::Rmt;
use esp_hal::time::{Instant, Rate};
use esp_hal::usb::usb_serial_jtag::UsbSerialJtag;
use esp_hal_smartled::{RmtSmartLeds, WS2812_TIMING, buffer_size, color_order};
use mcp_serial::DeviceLink;
use rgb_light::{DriverError, Led, LightSensor, Rgb, RgbLight};
use smart_leds::{RGB8, SmartLedsWrite};

esp_bootloader_esp_idf::esp_app_desc!();

// Pin choices, documented here because they're board-specific. On the
// ESP32-C6-DevKitC-1 and DevKitM-1 the RGB LED is on GPIO8; check your board.
// LED_PIN = GPIO8, SDA_PIN = GPIO6, SCL_PIN = GPIO7 (wired below).

/// BH1750 address with ADDR tied low (or floating on most breakout boards).
const BH1750_ADDR: u8 = 0x23;
/// The largest call has six numeric parameters and two control fields.
type Link = DeviceLink<1024, 256>;
/// Bound time away from lease and effect processing even on a slow link.
const TX_TIMEOUT_MS: u64 = 50;

type Ws2812<'d> = RmtSmartLeds<'d, { buffer_size::<RGB8>(1) }, Blocking, RGB8, color_order::Rgb>;

struct OnboardLed<'d>(Ws2812<'d>);

impl Led for OnboardLed<'_> {
    fn write(&mut self, c: Rgb) -> Result<(), DriverError> {
        // If red and green come out swapped on your board, use color_order::Grb above.
        self.0
            .write([RGB8 {
                r: c.r,
                g: c.g,
                b: c.b,
            }])
            .map_err(|_| DriverError)
    }
}

/// BH1750 in continuous high-resolution mode (1 lx resolution, ~120 ms per reading).
struct Bh1750<'d> {
    i2c: I2c<'d, Blocking>,
    present: bool,
}

impl<'d> Bh1750<'d> {
    fn new(i2c: I2c<'d, Blocking>) -> Self {
        let mut s = Bh1750 {
            i2c,
            present: false,
        };
        // Power on, then continuous H-resolution mode.
        s.present =
            s.i2c.write(BH1750_ADDR, &[0x01]).is_ok() && s.i2c.write(BH1750_ADDR, &[0x10]).is_ok();
        s
    }
}

impl LightSensor for Bh1750<'_> {
    fn read_lux(&mut self) -> Option<f64> {
        if !self.present {
            return None;
        }
        let mut b = [0u8; 2];
        self.i2c.read(BH1750_ADDR, &mut b).ok()?;
        Some(u16::from_be_bytes(b) as f64 / 1.2)
    }
}

fn now_ms() -> u64 {
    Instant::now().duration_since_epoch().as_millis()
}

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
    let delay = Delay::new();

    let rmt = Rmt::new(p.RMT, Rate::from_mhz(80)).expect("RMT");
    let led = Ws2812::new(WS2812_TIMING, rmt.channel0, p.GPIO8, Rate::from_mhz(80)).expect("LED");

    let i2c = I2c::new(
        p.I2C0,
        I2cConfig::default().with_frequency(Rate::from_khz(100)),
    )
    .expect("I2C")
    .with_sda(p.GPIO6)
    .with_scl(p.GPIO7);
    let sensor = Bh1750::new(i2c);

    let mut light = RgbLight::new(OnboardLed(led), sensor);
    // Each step waits for a full BH1750 integration period.
    let _ = light.calibrate(&mut || delay.delay_millis(200));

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
