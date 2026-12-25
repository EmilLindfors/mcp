//! What the eye needs from its sensor, and typical values from the AS7343's
//! datasheet (DS001046).

/// Peak wavelengths in nm, in the order of [`Frame::counts`]. The datasheet calls
/// them F1, F2, FZ, F3, F4, F5, FY, FXL, F6, F7, F8 and NIR.
pub const WAVELENGTHS: [u16; 12] = [405, 425, 450, 475, 515, 550, 555, 600, 640, 690, 745, 855];

/// Highest count at the integration time that [`Sensor`] asks for.
pub const FULL_SCALE: u16 = 18_000;

/// Counts per lux at a gain of 64x. The channel at 555 nm sees colours nearly as
/// bright as people do, so this is within 3 % for daylight, bulbs, LEDs and
/// fluorescent lamps. But chips differ by up to 25 %.
pub(crate) const PER_LUX: f32 = 2.38;
/// How much more the channel at 855 nm counts than the one at 550 nm, in light
/// with the same power at every wavelength.
pub(crate) const INFRARED_RESPONSE: f32 = 4.37;

pub(crate) const GREEN: usize = 5;
pub(crate) const LUX: usize = 6;
pub(crate) const INFRARED: usize = 11;

/// Relative to 64x. They aren't exact powers of two.
const RATIOS: [f32; 13] = [
    0.0079, 0.0158, 0.0316, 0.064, 0.124, 0.247, 0.5, 1.0, 2.0, 4.1, 8.6, 16.9, 34.75,
];

/// Gain step of the sensor, from 0 for 0.5x to 12 for 2048x.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Gain(u8);

impl Gain {
    /// 64x.
    pub const MIDDLE: Gain = Gain(7);
    /// 2048x.
    pub const MAX: Gain = Gain(RATIOS.len() as u8 - 1);

    /// The step with this number, if there is one.
    pub const fn new(step: u8) -> Option<Gain> {
        if step <= Gain::MAX.0 {
            Some(Gain(step))
        } else {
            None
        }
    }

    /// Number of the step, as the chip counts them.
    pub const fn step(self) -> u8 {
        self.0
    }

    /// Typical gain, relative to 64x.
    pub fn ratio(self) -> f32 {
        RATIOS[usize::from(self.0)]
    }

    /// A gain that suits this light better, if there is one.
    pub(crate) fn better(self, frame: &Frame) -> Option<Gain> {
        if frame.is_saturated() {
            return (self.0 > 0).then(|| Gain(self.0.saturating_sub(2)));
        }
        let peak = f32::from(frame.peak().max(1));
        if peak >= f32::from(FULL_SCALE) / 5.0 {
            return None;
        }
        let fits = |gain: &Gain| peak * gain.ratio() / self.ratio() <= f32::from(FULL_SCALE) / 2.0;
        (self.0 + 1..=Gain::MAX.0).rev().map(Gain).find(fits)
    }
}

/// One measurement to take.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Shot {
    /// Light the sensor's own lamp, only while this is measured.
    pub lamp: bool,
    /// Gain of all channels.
    pub gain: Gain,
}

/// Whether the light flickers, as lamps on mains power do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Flicker {
    /// The sensor can't tell, for example because it's too dark.
    Unknown,
    /// It doesn't.
    Steady,
    /// Where mains power has 50 Hz.
    Hz100,
    /// Where mains power has 60 Hz.
    Hz120,
}

/// One measurement.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Frame {
    /// Counts of the channels, in the order of [`WAVELENGTHS`].
    pub counts: [u16; 12],
    /// The sensor says that there was too much light.
    pub saturated: bool,
    /// Flicker of the light.
    pub flicker: Flicker,
}

impl Frame {
    fn peak(&self) -> u16 {
        self.counts.into_iter().max().unwrap_or(0)
    }

    pub(crate) fn is_saturated(&self) -> bool {
        self.saturated || self.peak() >= FULL_SCALE
    }
}

/// The sensor didn't answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NoAnswer;

/// An AS7343 with a white lamp next to it that lights what is in front. It must
/// not wait for a measurement.
///
/// Each channel has to be measured for 50 ms (`ATIME` 29, `ASTEP` 599). That is a
/// whole number of flickers of lamps at 100 and 120 Hz, so they look steady. With
/// all channels, one after the other, a measurement takes 150 ms.
pub trait Sensor {
    /// Start a measurement. One that is still running is given up.
    fn start(&mut self, shot: Shot) -> Result<(), NoAnswer>;

    /// The measurement, once it's done. The lamp is off by then, also after an
    /// error.
    fn take(&mut self) -> Result<Option<Frame>, NoAnswer>;
}
