//! The Arducam Mega. It keeps the picture in its own memory, so it can be read at any
//! speed. The registers are those in Arducam's SDK 3.0.0.

use camera::{Problem, Size};
use embedded_hal_async::delay::DelayNs;
use embedded_hal_async::spi::{Operation, SpiDevice};

// Registers.
const MEMORY: u8 = 0x04;
const RESET: u8 = 0x07;
const SENSOR_ADDRESS: u8 = 0x0A;
const FORMAT: u8 = 0x20;
const RESOLUTION: u8 = 0x21;
const MODEL: u8 = 0x40;
const STATE: u8 = 0x44;
/// The first of three.
const LENGTH: u8 = 0x45;

/// Added to a register's address to write it.
const WRITE: u8 = 0x80;
const READ_PICTURE: u8 = 0x3C;
/// Arducam's own code reads as many bytes at once.
const BLOCK: usize = 255;

const JPEG: u8 = 1;
/// What a JPEG file starts with.
const JPEG_START: &[u8] = &[0xFF, 0xD8];

/// The first cameras have other numbers for the resolutions.
const NEWER: u8 = 0x85;

/// For the exposure to settle after the start or a new resolution. Arducam doesn't say
/// how long that takes, so it's a guess.
const SETTLE_MS: u32 = 500;
const LOOK_MS: u32 = 1;

/// A camera that has started.
pub struct Mega<S, D> {
    spi: S,
    delay: D,
    model: u8,
    size: Option<Size>,
}

impl<S: SpiDevice, D: DelayNs> Mega<S, D> {
    /// Reset the camera, whatever state it's in. Waits as long as it doesn't answer.
    pub async fn start(spi: S, delay: D) -> Result<Self, Problem> {
        let mut mega = Self {
            spi,
            delay,
            model: 0,
            size: None,
        };
        mega.set(RESET, 0x40).await?;
        mega.model = mega.read(MODEL).await?;
        // Without a camera, it would be 0 or 0xFF.
        if !(0x81..=0x87).contains(&mega.model) {
            return Err(Problem::NoAnswer);
        }
        mega.set(SENSOR_ADDRESS, 0x78).await?;
        mega.set(FORMAT, JPEG).await?;
        Ok(mega)
    }

    /// Whether it's still the camera that was started.
    pub async fn check(&mut self) -> Result<(), Problem> {
        if self.read(MODEL).await? == self.model {
            Ok(())
        } else {
            Err(Problem::NoAnswer)
        }
    }

    /// Take a picture and return its length.
    pub async fn shoot(&mut self, size: Size, buffer: &mut [u8]) -> Result<usize, Problem> {
        self.check().await?;
        if self.size != Some(size) {
            self.size = None;
            let resolution = match (size, self.model >= NEWER) {
                (Size::Small, true) => 0x03,
                (Size::Normal, true) => 0x05,
                (Size::Large, true) => 0x0A,
                (Size::Small, false) => 0x01,
                (Size::Normal, false) => 0x02,
                (Size::Large, false) => 0x06,
            };
            self.set(RESOLUTION, resolution).await?;
            self.delay.delay_ms(SETTLE_MS).await;
            self.size = Some(size);
        }
        self.write(MEMORY, 1).await?; // Forget the last picture.
        self.write(MEMORY, 2).await?; // Take one.
        while self.read(STATE).await? & 4 == 0 {
            self.delay.delay_ms(LOOK_MS).await;
        }
        let mut length = 0;
        for i in (0..3).rev() {
            length = length << 8 | usize::from(self.read(LENGTH + i).await?);
        }
        // If it was just disconnected, all of that was wrong.
        self.check().await?;
        let picture = buffer.get_mut(..length).ok_or(Problem::TooLarge)?;
        for (i, block) in picture.chunks_mut(BLOCK).enumerate() {
            // The first time, there is an extra byte.
            let command: &[u8] = match i {
                0 => &[READ_PICTURE, 0],
                _ => &[READ_PICTURE],
            };
            self.transfer(command, block).await?;
        }
        if !picture.starts_with(JPEG_START) {
            return Err(Problem::Damaged);
        }
        Ok(length)
    }

    /// Write a register that the camera passes on to its sensor, and wait for that.
    async fn set(&mut self, register: u8, value: u8) -> Result<(), Problem> {
        self.write(register, value).await?;
        while self.read(STATE).await? & 3 != 2 {
            self.delay.delay_ms(LOOK_MS).await;
        }
        Ok(())
    }

    async fn write(&mut self, register: u8, value: u8) -> Result<(), Problem> {
        let write = self.spi.write(&[register | WRITE, value]).await;
        write.map_err(|_| Problem::NoAnswer)
    }

    async fn read(&mut self, register: u8) -> Result<u8, Problem> {
        let mut value = [0];
        self.transfer(&[register, 0], &mut value).await?;
        Ok(value[0])
    }

    async fn transfer(&mut self, command: &[u8], answer: &mut [u8]) -> Result<(), Problem> {
        let ops = &mut [Operation::Write(command), Operation::Read(answer)];
        self.spi
            .transaction(ops)
            .await
            .map_err(|_| Problem::NoAnswer)
    }
}
