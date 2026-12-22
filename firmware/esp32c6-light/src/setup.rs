//! Setting up the board over USB, with `board-setup` on the computer.
//!
//! It's always possible, since whoever has the USB port can also flash other
//! firmware.

use core::fmt;

use board_setup::{ANSWER, Error, LINE, Request, SIZE, Settings, make};
use embassy_time::Timer;
use esp_hal::peripherals::USB_DEVICE;
use esp_hal::rng::Trng;
use esp_hal::system::software_reset;
use esp_hal::usb::usb_serial_jtag::UsbSerialJtag;
use esp_println::println;
use mbedtls_rs::Tls;
use static_cell::StaticCell;

use crate::flash::{Aligned, Sector};

/// What is stored, if the board has been set up.
pub fn load(sector: &Sector) -> Option<Settings<'static>> {
    static BYTES: StaticCell<[u8; SIZE]> = StaticCell::new();
    Settings::from_bytes(BYTES.init(sector.read::<SIZE>()?.0))
}

/// Wait for a request, carry it out and restart.
#[embassy_executor::task]
pub async fn listen(
    usb: USB_DEVICE<'static>,
    sector: Sector,
    tls: &'static Tls<'static>,
    is_set_up: bool,
) {
    let mut usb = UsbSerialJtag::new(usb);
    static BUFFER: StaticCell<[u8; LINE]> = StaticCell::new();
    let line = BUFFER.init([0; LINE]);
    // More than `LINE` if it's too long.
    let mut length = 0;
    let mut waited_ms = 0u32;
    loop {
        while let Ok(byte) = usb.read_byte() {
            if byte != b'\n' {
                if let Some(to) = line.get_mut(length) {
                    *to = byte;
                }
                length = (length + 1).min(LINE + 1);
                continue;
            }
            let text = line.get(..length).unwrap_or(&[]);
            let request = core::str::from_utf8(text).ok().and_then(Request::parse);
            let result = request.map(|request| set_up(&request?, &sector, tls));
            length = 0;
            match result {
                None => {}
                Some(Ok(())) => {
                    // Let the computer read the answer.
                    Timer::after_millis(500).await;
                    software_reset()
                }
                Some(Err(problem)) => println!("board-setup failed: {problem}"),
            }
        }
        // The port holds back what doesn't fit yet.
        Timer::after_millis(10).await;
        waited_ms += 10;
        if !is_set_up && waited_ms.is_multiple_of(5000) {
            println!("Not set up yet. Run board-setup on the computer");
        }
    }
}

enum Problem {
    Tls(Error),
    Other(&'static str),
}

impl From<&'static str> for Problem {
    fn from(problem: &'static str) -> Self {
        Self::Other(problem)
    }
}

impl fmt::Display for Problem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Tls(Error(code)) => write!(f, "can't make a certificate, Mbed TLS error {code}"),
            Self::Other(problem) => f.write_str(problem),
        }
    }
}

fn set_up(request: &Request, sector: &Sector, tls: &Tls<'_>) -> Result<(), Problem> {
    let random = Trng::try_new().map_err(|_| "no source of random numbers")?;
    let mut fill = |bytes: &mut [u8]| random.read(bytes);
    let made = make(tls, request, &mut fill).map_err(Problem::Tls)?;
    let bytes = made.settings(request).to_bytes();
    let bytes = Aligned(bytes.ok_or("the settings are too long")?);
    // Before the old settings are gone.
    let mut buffer = [0; ANSWER];
    let answer = made.answer(&mut buffer).ok_or("the answer is too long")?;
    if !sector.erase() || !sector.write(&bytes) {
        return Err(Problem::Other("can't write to the flash memory"));
    }
    println!("{answer}");
    Ok(())
}
