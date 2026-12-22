//! A simulated bus with Atlas circuits. They behave as the real ones did in
//! published logs: a new pH probe is off by half a unit, readings approach
//! their value slowly, and an answer can be read once.

use std::cell::RefCell;
use std::format;
use std::rc::Rc;
use std::string::{String, ToString};
use std::vec;
use std::vec::Vec;

use embedded_hal::i2c::{ErrorKind, ErrorType, I2c, NoAcknowledgeSource, Operation};

use crate::{CHIPS, Chip, SHORT_MS};

/// What's wrong with the setup.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub enum Fault {
    /// Nothing.
    #[default]
    None,
    /// The circuits were never switched from UART to I2C.
    UartMode,
    /// SDA is shorted to ground.
    BusStuck,
    /// The pH probe is worn or dirty.
    WornProbe,
    /// Every other transfer that reads or commands is cut off halfway.
    LooseWire,
    /// Answers get lost, so the circuits never have one.
    Forgetful,
    /// Calibration is refused.
    Refuses,
    /// The pH circuit never has an answer about its slope.
    NoSlope,
}

/// One circuit with its probe.
pub struct SimChip {
    kind: &'static Chip,
    /// What the probe is in now, and what it was in before.
    truth: f64,
    before: f64,
    moved_ms: u64,
    calibrated: Vec<&'static str>,
    mids: u8,
    answer: Option<(u64, u8, String)>,
}

/// Everything outside the bench.
pub struct World {
    /// Set it before each call, as the clock of the circuits.
    pub now_ms: u64,
    /// What's wrong.
    pub fault: Fault,
    /// Commands that arrived, for tests.
    pub log: Vec<String>,
    chips: Vec<SimChip>,
    transfers: u32,
    followed: String,
}

/// The simulated bus. A clone is the same bus, for example after a restart.
#[derive(Clone)]
pub struct SimBus(Rc<RefCell<World>>);

/// A bus with all four circuits. The probes are in air, or in pH 7 buffer.
pub fn bus(fault: Fault) -> (Rc<RefCell<World>>, SimBus) {
    let chips = CHIPS
        .iter()
        .map(|kind| {
            let truth = match kind.name {
                "ph" => 7.0,
                "do" => 9.09,
                "rtd" => 21.5,
                _ => 0.0,
            };
            SimChip {
                kind,
                truth,
                before: truth,
                moved_ms: 0,
                calibrated: vec![],
                mids: 0,
                answer: None,
            }
        })
        .collect();
    let world = Rc::new(RefCell::new(World {
        now_ms: 0,
        fault,
        log: vec![],
        chips,
        transfers: 0,
        followed: String::new(),
    }));
    (world.clone(), SimBus(world))
}

impl World {
    /// Move probes as a file says, with lines such as `ph 4.00`, if it has changed.
    pub fn follow(&mut self, path: &str) {
        let Ok(text) = std::fs::read_to_string(path) else {
            return;
        };
        if text == self.followed {
            return;
        }
        for line in text.lines() {
            let probe = line.split_once(' ');
            if let Some((chip, Ok(value))) = probe.map(|(c, v)| (c, v.trim().parse())) {
                std::eprintln!("[sim] {chip} probe is now in {value}");
                self.put(chip, value);
            }
        }
        self.followed = text;
    }

    /// Remove a circuit from the bus.
    pub fn unplug(&mut self, chip: &str) {
        self.chips.retain(|c| c.kind.name != chip);
    }

    /// Move a probe to another solution.
    pub fn put(&mut self, chip: &str, truth: f64) {
        let now = self.now_ms;
        if let Some(chip) = self.chips.iter_mut().find(|c| c.kind.name == chip) {
            chip.before = chip.sensed(now);
            chip.truth = truth;
            chip.moved_ms = now;
        }
    }
}

impl SimChip {
    fn sensed(&self, now: u64) -> f64 {
        let seconds = now.saturating_sub(self.moved_ms) as f64 / 1000.0;
        self.truth + (self.before - self.truth) * (-seconds / 10.0).exp()
    }

    /// Slopes in percent for acid and base.
    fn slopes(&self, fault: Fault) -> (f64, f64) {
        match fault {
            Fault::WornProbe => (74.8, 68.9),
            _ => (99.8, 97.5),
        }
    }

    fn reading(&self, now: u64, fault: Fault) -> String {
        let sensed = self.sensed(now);
        match self.kind.name {
            "ph" => {
                let (acid, base) = self.slopes(fault);
                let (slope, point) = match sensed < 7.0 {
                    true => (acid, "low"),
                    false => (base, "high"),
                };
                let slope = match self.calibrated.contains(&point) {
                    true => 1.0,
                    false => slope / 100.0,
                };
                let offset = match self.calibrated.contains(&"mid") {
                    true => 0.0,
                    false => 0.46,
                };
                format!("{:.3}", 7.0 + offset + (sensed - 7.0) * slope)
            }
            "do" => format!("{sensed:.2}"),
            "rtd" => format!("{sensed:.3}"),
            _ => format!("{sensed:.2}"),
        }
    }

    fn command(&mut self, command: &str, now: u64, fault: Fault) {
        let lower = command.to_ascii_lowercase();
        let points = self.kind.points;
        let point = points.iter().find(|point| {
            let rest = lower.strip_prefix(&point.command.to_ascii_lowercase());
            match (rest, point.range) {
                (Some(rest), Some(_)) => rest
                    .strip_prefix(',')
                    .is_some_and(|value| value.parse::<f64>().is_ok()),
                (Some(rest), None) => rest.is_empty(),
                _ => false,
            }
        });
        let mut wait = SHORT_MS;
        if fault == Fault::NoSlope && lower == "slope,?" {
            self.answer = None;
            return;
        }
        if fault == Fault::Refuses && point.is_some() {
            self.answer = Some((now + u64::from(wait), 2, String::new()));
            return;
        }
        let known = ["info", "status", "calibration"].map(|q| self.kind.question(q));
        let own = |q: &str| self.kind.question(q).map(str::to_ascii_lowercase);
        let compensated = lower
            .strip_prefix("rt,")
            .is_some_and(|t| t.parse::<f64>().is_ok());
        let answer = if lower == "r" || (compensated && self.kind.name == "ph") {
            wait = self.kind.reading_ms;
            Some(self.reading(now, fault))
        } else if let Some(point) = point {
            match point.name {
                "clear" => self.calibrated.clear(),
                name => {
                    wait = self.kind.calibrate_ms;
                    if name == "mid" {
                        self.mids += 1;
                        self.calibrated.clear();
                    }
                    if !self.calibrated.contains(&name) {
                        self.calibrated.push(name);
                    }
                }
            }
            Some(String::new())
        } else if Some(command) == known[0] {
            let name = match self.kind.name {
                "ph" => "pH",
                "ec" => "EC",
                "do" => "DO",
                _ => "RTD",
            };
            Some(format!("?i,{name},2.16"))
        } else if Some(command) == known[1] {
            Some("?Status,P,3.29".to_string())
        } else if Some(command) == known[2] {
            Some(format!("?Cal,{}", self.calibrated.len()))
        } else if Some(&lower) == own("slope").as_ref() {
            let (acid, base) = self.slopes(fault);
            let has = |point| self.calibrated.contains(&point);
            let acid = if has("low") { acid } else { 100.0 };
            let base = if has("high") { base } else { 100.0 };
            // A little different each time.
            let offset = match self.mids {
                0 => 0.0,
                n => -28.46 - 0.1 * f64::from(n),
            };
            Some(format!("?Slope,{acid:.1},{base:.1},{offset:.2}"))
        } else if Some(&lower) == own("temperature").as_ref() {
            Some("?T,25.00".to_string())
        } else if Some(&lower) == own("probe_constant").as_ref() {
            Some("?K,1.00".to_string())
        } else if Some(&lower) == own("scale").as_ref() {
            Some("?S,c".to_string())
        } else {
            None
        };
        let (code, text) = match answer {
            Some(text) => (1, text),
            None => (2, String::new()),
        };
        self.answer = Some((now + u64::from(wait), code, text));
    }

    fn read(&mut self, buf: &mut [u8], now: u64) {
        buf.fill(0);
        let (code, text) = match self.answer.take() {
            None => (255, String::new()),
            Some(answer) if now < answer.0 => {
                self.answer = Some(answer);
                (254, String::new())
            }
            Some((_, code, text)) => (code, text),
        };
        let bytes = [code].into_iter().chain(text.bytes());
        for (to, from) in buf.iter_mut().zip(bytes) {
            *to = from;
        }
    }
}

impl ErrorType for SimBus {
    type Error = ErrorKind;
}

impl I2c for SimBus {
    fn transaction(
        &mut self,
        address: u8,
        operations: &mut [Operation<'_>],
    ) -> Result<(), ErrorKind> {
        let world = &mut *self.0.borrow_mut();
        let (now, fault) = (world.now_ms, world.fault);
        let nobody = ErrorKind::NoAcknowledge(NoAcknowledgeSource::Address);
        match fault {
            Fault::BusStuck => return Err(ErrorKind::Bus),
            Fault::UartMode => return Err(nobody),
            _ => {}
        }
        let quiet = matches!(operations, [Operation::Write([])]);
        if fault == Fault::LooseWire && !quiet {
            world.transfers += 1;
            if world.transfers % 2 == 0 {
                return Err(ErrorKind::NoAcknowledge(NoAcknowledgeSource::Data));
            }
        }
        let chip = world
            .chips
            .iter_mut()
            .find(|chip| chip.kind.address == address)
            .ok_or(nobody)?;
        for operation in operations {
            match operation {
                Operation::Write([]) => {}
                Operation::Write(bytes) => {
                    let command = String::from_utf8_lossy(bytes).into_owned();
                    chip.command(&command, now, fault);
                    world.log.push(command);
                }
                Operation::Read(buf) => {
                    if fault == Fault::Forgetful {
                        chip.answer = None;
                    }
                    chip.read(buf, now);
                }
            }
        }
        Ok(())
    }
}
