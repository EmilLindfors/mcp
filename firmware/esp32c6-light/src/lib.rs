//! The board, which is the same however a client reaches it.
//!
//! Hardware:
//! - the board's addressable RGB LED (WS2812-type) on GPIO8, as on the
//!   ESP32-C6-DevKitC-1 and DevKitM-1. Check your board;
//! - optional BH1750 light sensor on I2C (SDA on GPIO6, SCL on GPIO7, address
//!   0x23), pointed at the LED. Without it, results stay `unverified`.
#![no_std]

#[cfg(all(feature = "bench", feature = "ph"))]
compile_error!("choose either `bench` or `ph`");

#[cfg(feature = "wifi")]
pub mod flash;
#[cfg(feature = "ph")]
pub mod ph;
#[cfg(feature = "wifi")]
pub mod setup;

use esp_hal::Blocking;
use esp_hal::delay::Delay;
use esp_hal::i2c::master::{Config as I2cConfig, I2c, SoftwareTimeout};
use esp_hal::peripherals::{GPIO6, GPIO7, GPIO8, I2C0, RMT};
use esp_hal::rmt::Rmt;
use esp_hal::time::{Duration, Instant, Rate};
use esp_hal_smartled::{RmtSmartLeds, WS2812_TIMING, buffer_size, color_order};
use rgb_light::{DriverError, Led, LightSensor, Rgb, RgbLight};
use smart_leds::{RGB8, SmartLedsWrite};

/// BH1750 address with ADDR tied low (or floating on most breakout boards).
const BH1750_ADDR: u8 = 0x23;

/// The light, with its LED and sensor.
pub type Light = RgbLight<OnboardLed<'static>, Bh1750<'static>>;

type Ws2812<'d> = RmtSmartLeds<'d, { buffer_size::<RGB8>(1) }, Blocking, RGB8, color_order::Rgb>;

pub struct OnboardLed<'d>(Ws2812<'d>);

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
pub struct Bh1750<'d> {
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

/// Time since the start. Never goes back.
pub fn now_ms() -> u64 {
    Instant::now().duration_since_epoch().as_millis()
}

fn i2c_bus(i2c: I2C0<'static>, sda: GPIO6<'static>, scl: GPIO7<'static>) -> I2c<'static, Blocking> {
    // The network waits meanwhile, so don't wait long for a broken bus.
    let limit = SoftwareTimeout::Transaction(Duration::from_millis(20));
    let config = I2cConfig::default()
        .with_frequency(Rate::from_khz(100))
        .with_software_timeout(limit);
    I2c::new(i2c, config)
        .expect("I2C")
        .with_sda(sda)
        .with_scl(scl)
}

/// Tools for setting up sensors on the I2C pins, instead of the light.
#[cfg(feature = "bench")]
pub type Bench = i2c_bench::Bench<I2c<'static, Blocking>>;

/// Get the I2C pins ready for these tools.
#[cfg(feature = "bench")]
pub fn bench(i2c: I2C0<'static>, sda: GPIO6<'static>, scl: GPIO7<'static>) -> Bench {
    Bench::new(i2c_bus(i2c, sda, scl))
}

/// Set up the light and measure the room. Takes about half a second.
pub fn light(
    rmt: RMT<'static>,
    led: GPIO8<'static>,
    i2c: I2C0<'static>,
    sda: GPIO6<'static>,
    scl: GPIO7<'static>,
) -> Light {
    let rmt = Rmt::new(rmt, Rate::from_mhz(80)).expect("RMT");
    let led = Ws2812::new(WS2812_TIMING, rmt.channel0, led, Rate::from_mhz(80)).expect("LED");
    let i2c = i2c_bus(i2c, sda, scl);
    let mut light = RgbLight::new(OnboardLed(led), Bh1750::new(i2c));
    // Each step waits for a full BH1750 integration period.
    let _ = light.calibrate(&mut || Delay::new().delay_millis(200));
    light
}
