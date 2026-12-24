//! A simulated room with an eye in it, for host tests and the stdio demo. The
//! sensor's channels, gains and noise are the typical ones from the AS7343's
//! datasheet. The lamps and objects are simple formulas, not measured ones.

use std::cell::RefCell;
use std::rc::Rc;
use std::string::String;

use crate::{FULL_SCALE, Flicker, Frame, NoAnswer, Sensor, Shot, WAVELENGTHS};

/// Width of the channels in nm at half their height.
const WIDTHS: [f64; 12] = [30., 22., 55., 30., 40., 35., 100., 80., 50., 55., 60., 54.];
/// Counts at the peak of each channel per mW/m² of light, at a gain of 64x.
/// Estimated from two LEDs per channel in the datasheet.
const RESPONSES: [f64; 12] = [
    2.26, 5.04, 1.38, 2.10, 1.78, 2.39, 1.65, 1.94, 2.11, 2.43, 0.49, 6.74,
];
/// Light from the lamp that white paper sends back, in lux at the sensor.
const LAMP_LUX: f64 = 300.0;
/// Part of that which the housing sends back.
const HOUSING: f64 = 0.03;
/// Time to measure all channels.
const SHOT_MS: u64 = 150;

/// What lights the room.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Light {
    /// The sun, or a window.
    Daylight,
    /// A light bulb.
    Incandescent,
    /// White LEDs.
    Led,
}

/// Things that can go wrong.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Fault {
    /// Everything works.
    #[default]
    None,
    /// The eye's own lamp stays dark.
    LampDead,
    /// The sensor answers, but sees nothing.
    Blind,
    /// The sensor doesn't answer.
    NoAnswer,
    /// The sensor never finishes a measurement.
    Stuck,
}

/// Things to hold in front of the eye.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(missing_docs, reason = "they are what they are called")]
pub enum Object {
    White,
    Grey,
    Black,
    Red,
    Yellow,
    Green,
    Blue,
}

impl Object {
    /// All of them, with their colour in daylight next to [`Object::White`]. It was
    /// calculated from the formulas with the CIE's tables, not with this crate.
    pub const ALL: [(Object, &'static str, [u8; 3]); 7] = [
        (Object::White, "white", [0xff, 0xff, 0xff]),
        (Object::Grey, "grey", [0x82, 0x82, 0x82]),
        (Object::Black, "black", [0x33, 0x33, 0x33]),
        (Object::Red, "red", [0xd8, 0x3e, 0x31]),
        (Object::Yellow, "yellow", [0xff, 0xe3, 0x00]),
        (Object::Green, "green", [0x0a, 0xb2, 0x5f]),
        (Object::Blue, "blue", [0x1c, 0x58, 0xad]),
    ];

    /// Part of the light at `nm` that it sends back.
    fn reflectance(self, nm: f64) -> f64 {
        let from = |edge: f64| 1.0 / (1.0 + ((edge - nm) / 12.0).exp());
        match self {
            Object::White => 0.9,
            Object::Grey => 0.2,
            Object::Black => 0.03,
            Object::Red => 0.04 + 0.7 * from(600.0),
            Object::Yellow => 0.05 + 0.75 * from(510.0),
            Object::Green => 0.05 + 0.4 * bell(nm, 530.0, 90.0),
            Object::Blue => 0.05 + 0.35 * bell(nm, 460.0, 80.0),
        }
    }
}

/// A bell curve with this width at half its height.
fn bell(nm: f64, peak: f64, width: f64) -> f64 {
    (-4.0 * f64::ln(2.0) * ((nm - peak) / width).powi(2)).exp()
}

fn white_led(nm: f64) -> f64 {
    0.8 * bell(nm, 450.0, 22.0) + bell(nm, 570.0, 130.0)
}

impl Light {
    fn spectrum(self, nm: f64) -> f64 {
        // Glowing things, by Planck's law.
        let glow = |kelvin: f64| {
            let x = nm / 1000.0;
            x.powi(-5) / ((14_388.0 / (x * 1000.0 * kelvin) * 1000.0).exp() - 1.0)
        };
        match self {
            Light::Daylight => glow(5500.0),
            Light::Incandescent => glow(2700.0),
            Light::Led => white_led(nm),
        }
    }
}

/// Counts per lux of each channel at a gain of 64x.
fn counts(spectrum: impl Fn(f64) -> f64, reflectance: impl Fn(f64) -> f64) -> [f64; 12] {
    let steps = || (380..=1000).step_by(5).map(f64::from);
    // Close enough to how bright people see each wavelength.
    let lux: f64 = steps()
        .map(|nm| 0.683 * 5.0 * spectrum(nm) * bell(nm, 556.0, 100.0))
        .sum();
    core::array::from_fn(|i| {
        let peak = f64::from(WAVELENGTHS[i]);
        let sum: f64 = steps()
            .map(|nm| 5.0 * spectrum(nm) * reflectance(nm) * bell(nm, peak, WIDTHS[i]))
            .sum();
        RESPONSES[i] * sum / lux
    })
}

/// The simulated room.
#[derive(Debug)]
pub struct World {
    /// Time, which whoever polls the eye has to set.
    pub now_ms: u64,
    /// What lights the room.
    pub light: Light,
    /// How bright it is at the eye.
    pub lux: f64,
    /// Something in front of the eye.
    pub object: Option<Object>,
    /// Its distance, compared with that of the paper in the calibration.
    pub distance: f64,
    /// The object keeps the light of the room out.
    pub covered: bool,
    /// Injected fault.
    pub fault: Fault,
    /// When the lamp was lit, to check how often it flashes.
    pub flashes_ms: Vec<u64>,
    noise: u64,
    followed: String,
}

impl World {
    /// Set the room as a file says, if it has changed. Its lines are `object red`
    /// or `object none`, `distance 1.5`, `covered yes`, `light daylight`,
    /// `incandescent` or `led`, `lux 300`, and `fault none`, `lamp`, `blind` or
    /// `no_answer`.
    pub fn follow(&mut self, path: &str) {
        let Ok(text) = std::fs::read_to_string(path) else {
            return;
        };
        if text == self.followed {
            return;
        }
        for line in text.lines().filter(|line| !line.trim().is_empty()) {
            let known = line
                .split_once(' ')
                .and_then(|(name, value)| self.set(name.trim(), value.trim()));
            let result = if known.is_some() { "now" } else { "unknown:" };
            std::eprintln!("[sim] {result} {line}");
        }
        self.followed = text;
    }

    fn set(&mut self, name: &str, value: &str) -> Option<()> {
        match name {
            "object" if value == "none" => self.object = None,
            "object" => {
                let named = Object::ALL.iter().find(|(_, name, _)| *name == value);
                self.object = Some(named?.0);
            }
            "distance" => self.distance = value.parse().ok().filter(|d| *d > 0.0)?,
            "covered" => self.covered = value == "yes",
            "light" => {
                self.light = match value {
                    "daylight" => Light::Daylight,
                    "incandescent" => Light::Incandescent,
                    "led" => Light::Led,
                    _ => return None,
                }
            }
            "lux" => self.lux = value.parse().ok().filter(|lux| *lux >= 0.0)?,
            "fault" => {
                self.fault = match value {
                    "none" => Fault::None,
                    "lamp" => Fault::LampDead,
                    "blind" => Fault::Blind,
                    "no_answer" => Fault::NoAnswer,
                    _ => return None,
                }
            }
            _ => return None,
        }
        Some(())
    }

    fn see(&mut self, shot: Shot) -> Frame {
        let mut light = counts(|nm| self.light.spectrum(nm), |_| 1.0);
        let lux = if self.covered { 0.0 } else { self.lux };
        light = light.map(|level| level * lux);
        if shot.lamp && self.fault != Fault::LampDead {
            let distance = self.distance;
            let back = |nm| {
                let object = self.object.map_or(0.0, |object| object.reflectance(nm));
                HOUSING + object / 0.9 / distance.powi(2)
            };
            for (sum, level) in light.iter_mut().zip(counts(white_led, back)) {
                *sum += level * LAMP_LUX;
            }
        }
        let full = f64::from(FULL_SCALE);
        let mut saturated = false;
        let counts = light.map(|level| {
            let level = if self.fault == Fault::Blind {
                0.0
            } else {
                level
            };
            // The datasheet's 0.05 % of the full scale.
            let count = level * f64::from(shot.gain.ratio()) + self.jitter() * full * 0.0005;
            saturated |= count >= full;
            count.clamp(0.0, full) as u16
        });
        let flicker = match self.light {
            _ if lux < 5.0 => Flicker::Unknown,
            Light::Daylight => Flicker::Steady,
            Light::Incandescent | Light::Led => Flicker::Hz100,
        };
        Frame {
            counts,
            saturated,
            flicker,
        }
    }

    /// Noise that is the same each time, with a standard deviation of about 1.
    fn jitter(&mut self) -> f64 {
        let mut sum = 0.0;
        for _ in 0..3 {
            // xorshift
            self.noise ^= self.noise << 13;
            self.noise ^= self.noise >> 7;
            self.noise ^= self.noise << 17;
            sum += (self.noise % 2001) as f64 / 1000.0 - 1.0;
        }
        sum
    }
}

/// Handle to a shared world.
pub type Room = Rc<RefCell<World>>;

/// The simulated sensor.
pub struct SimSensor {
    room: Room,
    shot: Option<(Shot, u64)>,
}

/// A room with 200 lux of daylight and nothing in front of the eye.
pub fn room() -> (Room, SimSensor) {
    let room = Rc::new(RefCell::new(World {
        now_ms: 0,
        light: Light::Daylight,
        lux: 200.0,
        object: None,
        distance: 1.0,
        covered: false,
        fault: Fault::None,
        flashes_ms: Vec::new(),
        noise: 0x9e37_79b9_7f4a_7c15,
        followed: String::new(),
    }));
    let sensor = SimSensor {
        room: room.clone(),
        shot: None,
    };
    (room, sensor)
}

impl Sensor for SimSensor {
    fn start(&mut self, shot: Shot) -> Result<(), NoAnswer> {
        let mut world = self.room.borrow_mut();
        if world.fault == Fault::NoAnswer {
            return Err(NoAnswer);
        }
        let now = world.now_ms;
        if shot.lamp {
            world.flashes_ms.push(now);
        }
        self.shot = Some((shot, now));
        Ok(())
    }

    fn take(&mut self) -> Result<Option<Frame>, NoAnswer> {
        let mut world = self.room.borrow_mut();
        let (shot, since) = self.shot.ok_or(NoAnswer)?;
        match world.fault {
            Fault::NoAnswer => return Err(NoAnswer),
            Fault::Stuck => return Ok(None),
            _ if world.now_ms < since + SHOT_MS => return Ok(None),
            _ => self.shot = None,
        }
        Ok(Some(world.see(shot)))
    }
}
