//! A pH meter as an MCP device, with an Atlas Scientific EZO-pH circuit and,
//! if there is one, an EZO-RTD circuit for the temperature.
//!
//! A pH value is only as good as the calibration of the probe. So the state also
//! says when that was done and in which solutions, in an experimental
//! `calibration` object. The circuit doesn't know that, so the meter remembers
//! it. It never guesses: if anything doesn't fit, the date is left out.
//!
//! `calibrate` refuses what would spoil the calibration: a reading that is still
//! moving, a probe that seems to be in another solution, or a wrong order.
#![no_std]
#![forbid(unsafe_code)]

mod date;
mod record;
pub mod sntp;

use core::fmt::{self, Write};

use atlas_ezo::{Chip, Exchange, Line, SHORT_MS, Status, chip};
use embedded_hal::i2c::I2c;
use mcp_device::desc::{Field, Param, ParamKind, SafetyClass, Tool, find};
use mcp_device::device::{CallError, CallMeta, Device};
use mcp_device::guard::Decision;
use mcp_device::outcome::Outcome;
use mcp_device::units;
use mcp_device::validate::{ArgValue, Args, Reject, validate};

pub use date::Day;
use record::{Calibrated, Record};
pub use record::{Memory, RECORD};

/// Time from one reading to the next.
const EVERY_MS: u64 = 2000;
/// A reading older than this says nothing about now.
const FRESH_MS: u64 = 10_000;
/// How often to look for a temperature circuit.
const LOOK_AGAIN_MS: u64 = 30_000;
/// Readings that must agree before a calibration. Takes about 20 seconds.
const STEADY_READINGS: usize = 10;
const STEADY_WITHIN: f64 = 0.02;
/// How far off an uncalibrated probe may be. Solutions are about 3 pH apart.
const PLAUSIBLE: f64 = 1.5;

const POINTS: [&str; 3] = ["low", "mid", "high"];

/// The tools, in stable order.
pub const TOOLS: &[Tool] = &[
    Tool {
        output: STATE,
        ..Tool::observe(
            "read_state",
            "Read the pH",
            "The latest pH, with the temperature if there is a sensor for it. `calibration` tells how far to trust it: `status` is calibrated, overdue, uncalibrated or unknown, `at` is the date of the oldest point and `points` are the solutions that were used. Values far outside these are less certain. `problem` appears if the circuit has stopped answering",
        )
    },
    Tool {
        params: &[
            Param {
                name: "point",
                description: "mid first, since it erases the others, then low, then high",
                kind: ParamKind::Enum(&POINTS),
                required: true,
            },
            Param {
                name: "ph",
                description: "True pH of the solution that the probe is in, with at most 2 decimals. Often 7.00, 4.00 and 10.00, see the bottle",
                kind: ParamKind::Number {
                    min: 1.0,
                    max: 14.0,
                    unit: units::PH,
                },
                required: true,
            },
        ],
        output: STATE,
        safety: SafetyClass::Hazardous,
        idempotent: false,
        ..Tool::observe(
            "calibrate",
            "Calibrate the pH probe",
            "Rinse the probe, put it in a fresh solution of known pH and wait until `steady` is true. The meter refuses if the reading is still moving or far from that pH. Then read the state until `last_calibration.result` isn't running any more",
        )
    },
];

const STATE: &[Field] = &[
    Field {
        name: "ph",
        description: "pH",
        kind: ParamKind::Number {
            min: 0.0,
            max: 14.0,
            unit: units::PH,
        },
    },
    Field {
        name: "steady",
        description: "Whether the last 10 readings, about 20 seconds, agree within 0.02",
        kind: ParamKind::Bool,
    },
    Field {
        name: "source",
        description: "Always measured",
        kind: ParamKind::Enum(&["measured"]),
    },
    Field {
        name: "age_s",
        description: "Seconds since the pH was measured",
        kind: ParamKind::Number {
            min: 0.0,
            max: 10.0,
            unit: units::SECOND,
        },
    },
    Field {
        name: "verification",
        description: "Always unverified: nothing else measures the pH",
        kind: ParamKind::Enum(&["unverified"]),
    },
];

/// Settings of a meter.
#[derive(Debug, Clone, Copy)]
pub struct Config {
    /// Seconds since 1970, if the meter knows the time.
    pub unix_time: fn() -> Option<u64>,
    /// How long a calibration is good for. It depends on the use, so there is no
    /// default.
    pub calibrate_every_days: Option<u16>,
}

/// What an exchange is for.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Ask {
    Calibration,
    Slope,
    Scale,
    Temperature,
    Ph { compensated: bool },
    Calibrate,
}

#[derive(Debug, Clone, Copy)]
struct Reading {
    value: f64,
    at_ms: u64,
}

impl Reading {
    fn is_fresh(&self, now: u64) -> bool {
        now.saturating_sub(self.at_ms) < FRESH_MS
    }
}

/// The latest calibration since the start.
#[derive(Debug, Clone, Copy)]
struct Attempt {
    point: usize,
    centi_ph: u16,
    result: &'static str,
}

const RUNNING: &str = "running";

/// A pH meter.
pub struct PhMeter<I, M> {
    i2c: I,
    memory: M,
    config: Config,
    ph_chip: &'static Chip,
    rtd_chip: &'static Chip,

    exchange: Option<(Ask, Exchange)>,
    /// When to start on the next reading.
    next_ms: u64,

    ph: Option<Reading>,
    compensated: bool,
    /// Whether the circuit knows how to correct for the temperature.
    can_compensate: bool,
    recent: [f64; STEADY_READINGS],
    readings: usize,
    problem: Option<Status>,

    temperature: Option<Reading>,
    /// Whether the temperature circuit is there and measures in Celsius.
    celsius: bool,
    look_ms: u64,

    /// Points that the circuit has, if it has said so since the last change.
    points: Option<u8>,
    slope: Option<Line<48>>,
    record: Record,
    /// `record` is newer than what is saved.
    unsaved: bool,
    /// Accepted, but the circuit is still busy with a reading.
    waiting: bool,
    attempt: Option<Attempt>,
}

impl<I: I2c, M: Memory> PhMeter<I, M> {
    /// Starts with the first [`poll`](Device::poll).
    pub fn new(i2c: I, mut memory: M, config: Config) -> Self {
        let record = Record::from_bytes(&memory.load()).unwrap_or_default();
        Self {
            i2c,
            memory,
            config,
            ph_chip: chip("ph").expect("in the table"),
            rtd_chip: chip("rtd").expect("in the table"),
            exchange: None,
            next_ms: 0,
            ph: None,
            compensated: false,
            can_compensate: true,
            recent: [0.0; STEADY_READINGS],
            readings: 0,
            problem: None,
            temperature: None,
            celsius: false,
            look_ms: 0,
            points: None,
            slope: None,
            record,
            unsaved: false,
            waiting: false,
            attempt: None,
        }
    }

    fn is_steady(&self) -> bool {
        let fold = |f: fn(f64, f64) -> f64| self.recent.iter().copied().reduce(f);
        let (min, max) = (fold(f64::min), fold(f64::max));
        self.readings >= STEADY_READINGS
            && matches!((min, max), (Some(min), Some(max)) if max - min <= STEADY_WITHIN)
    }

    fn is_calibrating(&self) -> bool {
        self.attempt.is_some_and(|a| a.result == RUNNING)
    }

    fn today(&self) -> Option<Day> {
        (self.config.unix_time)().and_then(Day::from_unix)
    }

    /// The record, if it describes the calibration that the circuit has.
    fn known(&self) -> Option<&Record> {
        // Without a slope to compare, someone else may have calibrated it.
        let slope = self.slope.as_ref()?.as_str();
        if slope.is_empty() {
            return None;
        }
        let slope = Record::slope_of(slope);
        let fits = self.record.count() == usize::from(self.points?) && self.record.slope == slope;
        (fits && self.record.count() > 0).then_some(&self.record)
    }

    /// Start on whatever comes next.
    fn next(&mut self, now: u64) {
        let ask = if self.waiting {
            self.waiting = false;
            Ask::Calibrate
        } else if self.points.is_none() && self.problem.is_none() {
            Ask::Calibration
        } else if self.slope.is_none() && self.problem.is_none() {
            Ask::Slope
        } else if now < self.next_ms {
            return;
        } else if !self.celsius && now >= self.look_ms {
            self.look_ms = now + LOOK_AGAIN_MS;
            Ask::Scale
        } else if self.celsius && !self.temperature.is_some_and(|t| now < t.at_ms + EVERY_MS) {
            Ask::Temperature
        } else {
            self.next_ms = now + EVERY_MS;
            // Water, not a sensor that lies in the frost.
            let usable = |t: Reading| t.is_fresh(now) && (0.0..=100.0).contains(&t.value);
            let fresh = self.temperature.is_some_and(usable);
            Ask::Ph {
                compensated: fresh && self.can_compensate,
            }
        };
        let exchange = self.ask(ask, now);
        self.exchange = Some((ask, exchange));
    }

    fn ask(&mut self, ask: Ask, now: u64) -> Exchange {
        let (i2c, ph, rtd) = (&mut self.i2c, self.ph_chip, self.rtd_chip);
        // As integers, since formatting a float takes over 1 KB of stack.
        let temperature = self.temperature.map_or(25.0, |t| t.value);
        let centi = (temperature * 100.0 + 0.5) as u16;
        let (chip, command, wait) = match ask {
            Ask::Calibration => (ph, Line::new(format_args!("Cal,?")), SHORT_MS),
            Ask::Slope => (ph, Line::new(format_args!("Slope,?")), SHORT_MS),
            Ask::Scale => (rtd, Line::new(format_args!("S,?")), SHORT_MS),
            Ask::Temperature => (rtd, Line::new(format_args!("R")), rtd.reading_ms),
            Ask::Ph { compensated: false } => (ph, Line::new(format_args!("R")), ph.reading_ms),
            Ask::Ph { compensated: true } => {
                let command = Line::new(format_args!("RT,{}.{:02}", centi / 100, centi % 100));
                (ph, command, ph.reading_ms)
            }
            Ask::Calibrate => {
                let attempt = self.attempt.unwrap_or(Attempt {
                    point: 1,
                    centi_ph: 700,
                    result: RUNNING,
                });
                let (name, centi) = (POINTS[attempt.point], attempt.centi_ph);
                let command = Line::new(format_args!(
                    "Cal,{name},{}.{:02}",
                    centi / 100,
                    centi % 100
                ));
                // Never twice.
                return Exchange::once(i2c, ph, command, ph.calibrate_ms, now);
            }
        };
        Exchange::repeatable(i2c, chip, command, wait, now)
    }

    /// Use an answer, or the lack of one.
    fn finish(&mut self, ask: Ask, exchange: &Exchange, now: u64) -> Option<&'static str> {
        let status = exchange.status();
        let done = status == Status::Done;
        // An answer that can't be read isn't one.
        let problem = if done { Status::Garbled } else { status };
        let reading = exchange
            .number()
            .filter(|_| done)
            .map(|value| Reading { value, at_ms: now });
        match ask {
            Ask::Scale => {
                let answer = exchange.answer();
                self.celsius = done && answer.eq_ignore_ascii_case("?S,c");
            }
            Ask::Temperature => {
                self.celsius = reading.is_some();
                self.temperature = reading;
            }
            Ask::Ph { compensated: true } if status == Status::Refused => {
                self.can_compensate = false;
                self.next_ms = now;
            }
            Ask::Ph { compensated } => {
                self.problem = reading.is_none().then_some(problem);
                if let Some(reading) = reading {
                    self.recent[self.readings % STEADY_READINGS] = reading.value;
                    self.readings += 1;
                    self.ph = Some(reading);
                    self.compensated = compensated;
                } else {
                    // The circuit may have been replaced or restarted.
                    self.forget_answers();
                }
            }
            Ask::Calibration => {
                let count = exchange.answer().rsplit(',').next();
                self.points = count.filter(|_| done).and_then(|n| n.trim().parse().ok());
                self.problem = self.points.is_none().then_some(problem);
            }
            Ask::Slope => {
                // Old firmware may not know the question.
                if done || status == Status::Refused {
                    self.slope = Some(Line::new(format_args!("{}", exchange.answer())));
                    self.save();
                } else {
                    self.problem = Some(status);
                }
            }
            Ask::Calibrate => {
                self.calibrated(exchange);
                return Some("calibration");
            }
        }
        None
    }

    fn forget_answers(&mut self) {
        (self.points, self.slope, self.readings) = (None, None, 0);
    }

    /// The circuit has answered a calibration, or hasn't.
    fn calibrated(&mut self, exchange: &Exchange) {
        let day = self.today();
        // Never build on a record of another calibration.
        let known = self.known().copied().unwrap_or_default();
        let Some(attempt) = &mut self.attempt else {
            return;
        };
        attempt.result = match exchange.status() {
            Status::Done => "done",
            Status::Refused => "refused",
            _ if exchange.is_unclear() => "unclear",
            _ => "failed",
        };
        self.record = match attempt.result {
            "done" => {
                let mut record = match POINTS[attempt.point] {
                    "mid" => Record::default(),
                    _ => known,
                };
                let centi_ph = attempt.centi_ph;
                record.points[attempt.point] = Some(Calibrated { centi_ph, day });
                record
            }
            "unclear" => Record::default(),
            // It still has the old calibration, but that isn't saved any more.
            _ => known,
        };
        self.unsaved = true;
        self.forget_answers();
    }

    /// Save a new record, now that the slope that belongs to it is known.
    fn save(&mut self) {
        if !self.unsaved {
            return;
        }
        self.unsaved = false;
        let slope = self.slope.as_ref().map_or("", |slope| slope.as_str());
        self.record.slope = Record::slope_of(slope);
        self.memory.save(&self.record.to_bytes());
    }

    fn calibrate(&mut self, args: &Args<'_>, meta: &CallMeta) -> Result<(), CallError> {
        let reject = |reject| Err(CallError::Invalid(reject));
        let point = args.variant("point").unwrap_or("");
        let Some(index) = POINTS.iter().position(|name| *name == point) else {
            return reject(Reject::Missing("point"));
        };
        let Some(ph) = args.number("ph") else {
            return reject(Reject::Missing("ph"));
        };
        // Never calibrate with another number than the person approved.
        let centi_ph = (ph * 100.0 + 0.5) as u16;
        if f64::from(centi_ph) / 100.0 != ph {
            return reject(Reject::Range("ph"));
        }
        let range = self.ph_chip.point(point).and_then(|point| point.range);
        if !range.is_some_and(|(min, max)| (min..=max).contains(&ph)) {
            return reject(Reject::Range("ph"));
        }
        let defer = |retry_after_ms| Err(CallError::Policy(Decision::Deferred { retry_after_ms }));
        let (Some(points), false) = (self.points, self.is_calibrating()) else {
            return defer(EVERY_MS as u32);
        };
        // The circuit takes them in this order.
        let needs = match point {
            "mid" => 0,
            "low" => 1,
            _ => 2,
        };
        if points < needs {
            return reject(Reject::Conflict("point"));
        }
        if !self.is_steady() {
            let missing = STEADY_READINGS.saturating_sub(self.readings).max(1);
            return defer(missing as u32 * EVERY_MS as u32);
        }
        // Surely the wrong solution, or a dead probe.
        let reading = self.ph.map_or(f64::INFINITY, |reading| reading.value);
        if (reading - ph).abs() > PLAUSIBLE {
            return reject(Reject::Conflict("ph"));
        }
        if !meta.confirmed {
            return Err(CallError::Policy(Decision::NeedsConfirmation));
        }
        // If the power fails halfway, the old date must not be believed.
        if !self.memory.forget() {
            return Err(CallError::Transmit);
        }
        self.waiting = true;
        self.attempt = Some(Attempt {
            point: index,
            centi_ph,
            result: RUNNING,
        });
        Ok(())
    }

    fn write_calibration(&self, w: &mut dyn Write) -> fmt::Result {
        let known = self.known();
        let at = known.and_then(Record::oldest);
        let due = at.and_then(|at| Some(at.plus(self.config.calibrate_every_days?)));
        let overdue = matches!((due, self.today()), (Some(due), Some(today)) if today > due);
        let status = match self.points {
            None => "unknown",
            Some(0) => "uncalibrated",
            Some(_) if overdue => "overdue",
            Some(_) => "calibrated",
        };
        write!(w, "{{\"ph\":{{\"status\":\"{status}\"")?;
        if let Some(at) = at {
            write!(w, ",\"at\":\"{at}\"")?;
        }
        if let Some(due) = due {
            write!(w, ",\"due\":\"{due}\"")?;
        }
        if let Some(record) = known {
            w.write_str(",\"points\":[")?;
            for (i, point) in record.points.iter().flatten().enumerate() {
                let comma = if i > 0 { "," } else { "" };
                write!(w, "{comma}{}", f64::from(point.centi_ph) / 100.0)?;
            }
            w.write_char(']')?;
        }
        if self.points.is_some_and(|points| points >= 2) {
            if let Some([acid, base, offset]) = self.slope.as_ref().and_then(slope) {
                write!(
                    w,
                    ",\"slope_percent\":[{acid},{base}],\"offset_mv\":{offset}"
                )?;
            }
        }
        w.write_char('}')?;
        if self.celsius {
            // The circuit can't tell when, or whether that was the factory.
            w.write_str(",\"temperature\":{\"status\":\"unknown\"}")?;
        }
        w.write_char('}')
    }

    fn write_state(&self, reading: Reading, now: u64, w: &mut dyn Write) -> fmt::Result {
        let age = now.saturating_sub(reading.at_ms) / 1000;
        write!(
            w,
            "{{\"ph\":{},\"steady\":{}",
            reading.value,
            self.is_steady()
        )?;
        if let Some(t) = self.temperature.filter(|t| t.is_fresh(now)) {
            let compensated = self.compensated;
            write!(
                w,
                ",\"temperature\":{},\"temperature_compensated\":{compensated}",
                t.value
            )?;
        }
        write!(
            w,
            ",\"source\":\"measured\",\"age_s\":{age},\"verification\":\"unverified\",\"calibration\":"
        )?;
        self.write_calibration(w)?;
        if let Some(attempt) = self.attempt {
            write!(
                w,
                ",\"last_calibration\":{{\"point\":\"{}\",\"ph\":{},\"result\":\"{}\"}}",
                POINTS[attempt.point],
                f64::from(attempt.centi_ph) / 100.0,
                attempt.result
            )?;
        }
        if let Some(problem) = self.problem {
            write!(w, ",\"problem\":\"{}\"", problem.name())?;
        }
        w.write_char('}')
    }
}

/// Acid and base slope in percent, and the offset in mV.
fn slope(answer: &Line<48>) -> Option<[f64; 3]> {
    let mut parts = answer.as_str().split(',').skip(1);
    let mut next = || {
        parts
            .next()?
            .trim()
            .parse()
            .ok()
            .filter(|n: &f64| n.is_finite())
    };
    Some([next()?, next()?, next()?])
}

impl<I: I2c, M: Memory> Device for PhMeter<I, M> {
    fn tools(&self) -> &'static [Tool] {
        TOOLS
    }

    fn info(&self) -> (&'static str, &'static str) {
        ("ph-meter", env!("CARGO_PKG_VERSION"))
    }

    fn call<'a>(
        &mut self,
        tool: &str,
        args: &mut dyn Iterator<Item = (&'a str, ArgValue<'a>)>,
        meta: CallMeta,
        out: &mut dyn Write,
    ) -> Result<Outcome, CallError> {
        let tool = find(TOOLS, tool).ok_or(CallError::UnknownTool)?;
        let args = validate(tool, args).map_err(CallError::Invalid)?;
        if meta.dry_run {
            return Err(CallError::DryRunUnsupported);
        }
        let now = meta.now_ms;
        // An old value says nothing about now.
        let reading = self.ph.filter(|reading| reading.is_fresh(now));
        let reading = reading.ok_or(CallError::Transmit)?;
        let outcome = if tool.safety.read_only() {
            Outcome::Applied
        } else {
            self.calibrate(&args, &meta)?;
            // It starts after the reading that is under way.
            Outcome::Applied
        };
        let _ = self.write_state(reading, now, out);
        Ok(outcome)
    }

    fn poll(&mut self, now_ms: u64, out: &mut dyn Write) -> Option<&'static str> {
        let Some((ask, mut exchange)) = self.exchange.take() else {
            self.next(now_ms);
            return None;
        };
        if !exchange.poll(&mut self.i2c, now_ms) && exchange.due_in_ms(now_ms).is_some() {
            self.exchange = Some((ask, exchange));
            return None;
        }
        let event = self.finish(ask, &exchange, now_ms)?;
        let _ = write!(out, "{{\"event\":\"{event}\"}}");
        Some(event)
    }
}
