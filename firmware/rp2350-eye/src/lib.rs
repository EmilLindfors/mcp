//! The AS7343 as the sensor of a [`spectral_eye::Eye`].
#![no_std]
#![forbid(unsafe_code)]

use core::cell::RefCell;

use as7343::{
    Active, As7343, ChannelData, Config, Enable, Error, FdStatus, FlickerConfig, Gain, Led,
    LedCurrent, Uninit,
};
use embedded_hal::i2c::{ErrorType, I2c, Operation};
use spectral_eye::{Flicker, Frame, NoAnswer, Sensor, Shot};

/// Current through the white LED next to the sensor.
const LAMP: LedCurrent = LedCurrent::MA_12;

/// Three times 50 ms, 15 ms in which the sensor finds its zero, and some more
/// because its clock isn't exact. The datasheet doesn't say when a new measurement
/// clears the old "data valid" flag, so it isn't trusted before.
const MEASURE_MS: u64 = 180;

/// An I2C bus that can be handed out more than once.
pub struct Bus<'a, I>(pub &'a RefCell<I>);

impl<I> Clone for Bus<'_, I> {
    fn clone(&self) -> Self {
        Self(self.0)
    }
}

impl<I: ErrorType> ErrorType for Bus<'_, I> {
    type Error = I::Error;
}

impl<I: I2c> I2c for Bus<'_, I> {
    fn transaction(
        &mut self,
        address: u8,
        operations: &mut [Operation<'_>],
    ) -> Result<(), Self::Error> {
        self.0.borrow_mut().transaction(address, operations)
    }
}

/// The sensor. It is set up anew for each measurement, so it can be connected at
/// any time.
pub struct Chip<I, C> {
    i2c: I,
    now_ms: C,
    running: Option<Running<I>>,
}

struct Running<I> {
    chip: As7343<I, Active>,
    since_ms: u64,
    /// Until this measurement started.
    flicker: Flicker,
}

impl<I: I2c + Clone, C: Fn() -> u64> Chip<I, C> {
    /// A sensor on this bus, and a clock in milliseconds.
    pub const fn new(i2c: I, now_ms: C) -> Self {
        Self {
            i2c,
            now_ms,
            running: None,
        }
    }

    fn begin(&mut self, shot: Shot) -> Result<Running<I>, Error<I::Error>> {
        let flicker = flicker(&mut As7343::new(self.i2c.clone()))?;
        let step = shot.gain.step();
        let gain = Gain::from_raw(step).unwrap_or_default();
        let config = Config {
            gain,
            flicker_enabled: true,
            ..Config::default()
        };
        // This also stops a measurement that is still running.
        let mut chip = As7343::with_config(self.i2c.clone(), config).init()?;
        chip.set_led(if shot.lamp { Led::on(LAMP) } else { Led::OFF })?;
        chip.configure_flicker(&FlickerConfig {
            // The detector sees all colours at once, so it needs less.
            gain: Gain::from_raw(step.saturating_sub(2)).unwrap_or_default(),
            ..FlickerConfig::default()
        })?;
        Ok(Running {
            chip: chip.start()?,
            since_ms: (self.now_ms)(),
            flicker,
        })
    }
}

/// What the detector found since the last measurement.
fn flicker<I: I2c>(chip: &mut As7343<I, Uninit>) -> Result<Flicker, I::Error> {
    let status: FdStatus = chip.read_register()?;
    chip.write_register(&status)?; // clears it
    Ok(if !status.is_valid() {
        Flicker::Unknown
    } else if status.has_100hz_flicker() {
        Flicker::Hz100
    } else if status.has_120hz_flicker() {
        Flicker::Hz120
    } else if status.fd_100hz_flicker_valid && status.fd_120hz_flicker_valid {
        Flicker::Steady
    } else {
        Flicker::Unknown
    })
}

impl<I: I2c> Running<I> {
    fn finish(&mut self) -> Result<Option<ChannelData>, I::Error> {
        if !self.chip.data_available()? {
            return Ok(None);
        }
        let data = self.chip.read_spectral_data()?.to_channel_data();
        self.chip.write_register(&Led::OFF)?;
        // The detector may need longer than a measurement takes, so it goes on.
        self.chip.write_register(&Enable {
            pon: true,
            fden: true,
            ..Enable::default()
        })?;
        Ok(Some(data))
    }
}

impl<I: I2c + Clone, C: Fn() -> u64> Sensor for Chip<I, C> {
    fn start(&mut self, shot: Shot) -> Result<(), NoAnswer> {
        self.running = None;
        self.running = Some(self.begin(shot).map_err(|_| NoAnswer)?);
        Ok(())
    }

    fn take(&mut self) -> Result<Option<Frame>, NoAnswer> {
        let running = self.running.as_mut().ok_or(NoAnswer)?;
        if (self.now_ms)() < running.since_ms + MEASURE_MS {
            return Ok(None);
        }
        let flicker = running.flicker;
        let data = running.finish();
        if let Ok(None) = data {
            return Ok(None);
        }
        self.running = None;
        let Ok(Some(data)) = data else {
            return Err(NoAnswer);
        };
        let channels = data.as_array();
        Ok(Some(Frame {
            // Both are in the order of the wavelengths, and VIS and FD come last.
            counts: core::array::from_fn(|i| channels[i].value()),
            saturated: data.saturated,
            flicker,
        }))
    }
}
