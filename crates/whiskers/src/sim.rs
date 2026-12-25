//! A simulated wall and an object in front of the whiskers, for host tests and the
//! stdio demo. The reach and the noise are those of a VL53L5CX in its datasheet, for
//! the inner directions at 15 Hz. What it doesn't say is noted where it's used.

use std::cell::RefCell;
use std::rc::Rc;
use std::string::String;

use crate::{Frame, SIDE, Sensor, Zone};

/// Time from one frame to the next.
const FRAME_MS: u64 = 200;
/// Half of what it covers at a distance of 1, for 45° in all.
const HALF_WIDTH: f64 = 0.414;

/// How well something reflects infrared light.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Surface {
    /// Reflects 88 %, like white paper.
    White,
    /// Reflects 17 %.
    Grey,
    /// Reflects about 5 %. The datasheet has no reach for that, so it's a guess.
    Black,
}

impl Surface {
    /// How far away it can be, in mm.
    fn reach(self, sunny: bool) -> f64 {
        match (self, sunny) {
            (Surface::White, false) => 3500.0,
            (Surface::White, true) => 1100.0,
            (Surface::Grey, false) => 1300.0,
            (Surface::Grey, true) => 800.0,
            (Surface::Black, false) => 700.0,
            (Surface::Black, true) => 400.0,
        }
    }
}

/// Something square, with this side.
#[derive(Debug, Clone, Copy)]
#[allow(missing_docs, reason = "they are what they are called")]
pub struct Object {
    pub surface: Surface,
    pub distance_cm: f64,
    pub size_cm: f64,
    /// From the middle, as the whiskers look.
    pub right_cm: f64,
    pub up_cm: f64,
}

/// Things that can go wrong.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Fault {
    /// Everything works.
    #[default]
    None,
    /// The sensor doesn't answer.
    NoAnswer,
    /// The sensor answers, but its laser is dead.
    NoLaser,
}

/// What the whiskers are in.
#[derive(Debug)]
pub struct World {
    /// Time, which whoever polls the whiskers has to set.
    pub now_ms: u64,
    /// Distance to a white wall, if there is one.
    pub wall_cm: Option<f64>,
    /// Something in front of the wall.
    pub object: Option<Object>,
    /// Bright daylight, 5000 lux, instead of darkness.
    pub sunny: bool,
    /// Something lies on the sensor.
    pub covered: bool,
    /// Injected fault.
    pub fault: Fault,
    noise: u64,
    followed: String,
}

/// A white square of 20 cm, half a metre away and in the middle.
pub const OBJECT: Object = Object {
    surface: Surface::White,
    distance_cm: 50.0,
    size_cm: 20.0,
    right_cm: 0.0,
    up_cm: 0.0,
};

impl World {
    /// Set the world as a file says, if it has changed. Its lines are `wall 120` or
    /// `wall none`, `object white`, `grey`, `black` or `none`, and then `distance 50`,
    /// `size 20`, `right -10` and `up 5` for the object, all in cm. There also are
    /// `light dark` or `sunny`, `covered yes`, and `fault none`, `no_answer` or
    /// `no_laser`.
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
        let number = || value.parse().ok().filter(|n: &f64| n.is_finite());
        let positive = || number().filter(|n| *n > 0.0);
        match name {
            "wall" if value == "none" => self.wall_cm = None,
            "wall" => self.wall_cm = Some(positive()?),
            "object" if value == "none" => self.object = None,
            "object" => {
                let surface = match value {
                    "white" => Surface::White,
                    "grey" => Surface::Grey,
                    "black" => Surface::Black,
                    _ => return None,
                };
                self.object.get_or_insert(OBJECT).surface = surface;
            }
            "distance" => self.object.as_mut()?.distance_cm = positive()?,
            "size" => self.object.as_mut()?.size_cm = positive()?,
            "right" => self.object.as_mut()?.right_cm = number()?,
            "up" => self.object.as_mut()?.up_cm = number()?,
            "light" => {
                self.sunny = match value {
                    "dark" => false,
                    "sunny" => true,
                    _ => return None,
                }
            }
            "covered" => self.covered = value == "yes",
            "fault" => {
                self.fault = match value {
                    "none" => Fault::None,
                    "no_answer" => Fault::NoAnswer,
                    "no_laser" => Fault::NoLaser,
                    _ => return None,
                }
            }
            _ => return None,
        }
        Some(())
    }

    fn frame(&mut self) -> Frame {
        core::array::from_fn(|i| self.zone(i))
    }

    fn zone(&mut self, i: usize) -> Zone {
        if self.fault == Fault::NoLaser {
            return Zone::Nothing;
        }
        if self.covered {
            // The datasheet starts at 2 cm, so this is a guess.
            return Zone::Mm((self.jitter().abs() * 5.0) as u16);
        }
        // From the middle, for a distance of 1.
        let half = SIDE as f64 / 2.0;
        let right = ((i % SIDE) as f64 + 0.5 - half) / half * HALF_WIDTH;
        let up = (half - (i / SIDE) as f64 - 0.5) / half * HALF_WIDTH;
        let object = self.object.filter(|o| {
            let hit =
                |angle: f64, middle: f64| (angle * o.distance_cm - middle).abs() <= o.size_cm / 2.0;
            hit(right, o.right_cm) && hit(up, o.up_cm)
        });
        let (surface, mm) = match (object, self.wall_cm) {
            (Some(object), _) => (object.surface, object.distance_cm * 10.0),
            (None, Some(wall)) => (Surface::White, wall * 10.0),
            (None, None) => return Zone::Nothing,
        };
        // Its limits aren't sharp. How much, is a guess.
        let part = mm / surface.reach(self.sunny) + self.jitter() * 0.05;
        if part > 1.1 {
            return Zone::Nothing;
        }
        if part > 0.95 {
            return Zone::Unsure;
        }
        // The datasheet has the limits for 99.3 % of all readings, which is 2.7 sigma.
        let limit = match mm {
            ..=200.0 => 15.0,
            _ if self.sunny => mm * 0.08,
            _ => mm * 0.05,
        };
        Zone::Mm((mm + self.jitter() * limit / 2.7).max(0.0) as u16)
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
    next_ms: u64,
}

/// A dark room with a white wall 120 cm away and nothing in front of it.
pub fn room() -> (Room, SimSensor) {
    let room = Rc::new(RefCell::new(World {
        now_ms: 0,
        wall_cm: Some(120.0),
        object: None,
        sunny: false,
        covered: false,
        fault: Fault::None,
        noise: 0x9e37_79b9_7f4a_7c15,
        followed: String::new(),
    }));
    let sensor = SimSensor {
        room: room.clone(),
        next_ms: 0,
    };
    (room, sensor)
}

impl Sensor for SimSensor {
    fn take(&mut self) -> Option<Frame> {
        let mut world = self.room.borrow_mut();
        if world.fault == Fault::NoAnswer || world.now_ms < self.next_ms {
            return None;
        }
        self.next_ms = world.now_ms + FRAME_MS;
        Some(world.frame())
    }
}
