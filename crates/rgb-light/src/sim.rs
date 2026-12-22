//! A simulated room with one RGB LED and one light sensor, for host tests
//! and the stdio demo. Faults can be injected at any time.

use std::cell::RefCell;
use std::rc::Rc;

use crate::{DriverError, Led, LightSensor, Rgb};

/// Things that can go wrong.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Fault {
    /// Everything works.
    #[default]
    None,
    /// The LED strip is unplugged: the driver accepts writes, nothing lights up.
    Unplugged,
    /// The green channel is dead.
    DeadGreen,
    /// The sensor stopped answering.
    SensorDead,
    /// The LED driver reports an error.
    DriverError,
}

/// Shared state of the simulated room.
#[derive(Debug)]
pub struct World {
    /// What the driver was last told to output.
    pub led: Rgb,
    /// Mains to the strip (a wall switch).
    pub powered: bool,
    /// Daylight and other light, in lux.
    pub ambient_lux: f64,
    /// Lux the LED adds at full white.
    pub gain_lux: f64,
    /// The LED keeps its colour, although the driver accepts writes.
    pub stuck: bool,
    /// What the sensor sees instead of the LED's light now, to simulate one
    /// that takes time to react.
    pub seen: Option<Rgb>,
    /// Injected fault.
    pub fault: Fault,
    /// Number of LED writes (to check that nothing was driven).
    pub writes: u32,
    noise: u64,
}

impl Default for World {
    fn default() -> Self {
        World {
            led: Rgb::OFF,
            powered: true,
            ambient_lux: 40.0,
            gain_lux: 400.0,
            stuck: false,
            seen: None,
            fault: Fault::None,
            writes: 0,
            noise: 0x9e37_79b9_7f4a_7c15,
        }
    }
}

impl World {
    /// The light actually emitted.
    pub fn emitted(&self) -> Rgb {
        if !self.powered || self.fault == Fault::Unplugged {
            return Rgb::OFF;
        }
        let mut c = self.led;
        if self.fault == Fault::DeadGreen {
            c.g = 0;
        }
        c
    }

    fn jitter(&mut self) -> f64 {
        // xorshift: deterministic ±1.5 % sensor noise
        self.noise ^= self.noise << 13;
        self.noise ^= self.noise >> 7;
        self.noise ^= self.noise << 17;
        ((self.noise % 3001) as f64 / 1000.0 - 1.5) / 100.0
    }
}

/// Handle to a shared world.
pub type Room = Rc<RefCell<World>>;

/// Create a room plus its LED and sensor.
pub fn room() -> (Room, SimLed, SimSensor) {
    let w: Room = Rc::default();
    (w.clone(), SimLed(w.clone()), SimSensor(w))
}

/// Simulated LED.
pub struct SimLed(pub Room);

impl Led for SimLed {
    fn write(&mut self, rgb: Rgb) -> Result<(), DriverError> {
        let mut w = self.0.borrow_mut();
        if w.fault == Fault::DriverError {
            return Err(DriverError);
        }
        if !w.stuck {
            w.led = rgb;
        }
        w.writes += 1;
        Ok(())
    }
}

/// Simulated light sensor.
pub struct SimSensor(pub Room);

impl LightSensor for SimSensor {
    fn read_lux(&mut self) -> Option<f64> {
        let mut w = self.0.borrow_mut();
        if w.fault == Fault::SensorDead {
            return None;
        }
        let lux = w.ambient_lux + w.gain_lux * w.seen.unwrap_or(w.emitted()).luminance();
        let j = w.jitter();
        Some(lux * (1.0 + j))
    }
}
