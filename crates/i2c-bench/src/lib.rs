//! MCP tools for setting up I2C sensors: is it connected, does it react, and are
//! its readings steady enough to calibrate it?
//!
//! For a separate program that is on the board only while you set it up. Anyone
//! with access can write to every chip on the bus.
//!
//! Nothing here waits for a sensor. A tool sends the command, [`Device::poll`]
//! fetches the answer when it's due, and `read_state` returns it.
#![no_std]
#![forbid(unsafe_code)]

#[cfg(feature = "sim")]
extern crate std;

use core::fmt::{self, Write};

use embedded_hal::i2c::{Error, ErrorKind, I2c, NoAcknowledgeSource};
use mcp_device::desc::{Field, Param, ParamKind, SafetyClass, Tool, find};
use mcp_device::device::{CallError, CallMeta, Device};
use mcp_device::guard::Decision;
use mcp_device::json::{Escaper, SliceWriter};
use mcp_device::outcome::Outcome;
use mcp_device::units::{self, Unit};
use mcp_device::validate::{ArgValue, Args, Reject, validate};

pub mod ezo;
#[cfg(feature = "sim")]
pub mod sim;

use ezo::{CHIPS, Chip, Point, SHORT_MS};

/// Most readings in one watch, which can't be stopped. Takes about a minute.
pub const MAX_SAMPLES: i64 = 60;
/// Longest read.
pub const MAX_READ: usize = 32;
/// How long a circuit may stay busy after its answer was due.
const PATIENCE_MS: u64 = 2000;
const RETRY_MS: u64 = 100;
/// Addresses that aren't reserved.
const ADDRESSES: core::ops::RangeInclusive<u8> = 0x08..=0x77;

const ADDRESS: Param = Param {
    name: "address",
    description: "7-bit I2C address in decimal, so 99 for 0x63",
    kind: ParamKind::Integer {
        min: 0x08,
        max: 0x77,
        unit: None,
    },
    required: true,
};

const COUNT: Param = Param {
    name: "count",
    description: "Bytes to read",
    kind: ParamKind::Integer {
        min: 1,
        max: MAX_READ as i64,
        unit: None,
    },
    required: true,
};

const fn known(
    name: &'static str,
    description: &'static str,
    min: f64,
    max: f64,
    unit: Unit,
) -> Param {
    Param {
        name,
        description,
        kind: ParamKind::Number { min, max, unit },
        required: false,
    }
}

const CHIP: Param = Param {
    name: "chip",
    description: "Atlas EZO circuit at its default address: pH, conductivity (ec), dissolved oxygen (do) or temperature (rtd)",
    kind: ParamKind::Enum(&["ph", "ec", "do", "rtd"]),
    required: true,
};

const fn byte(name: &'static str, description: &'static str, required: bool) -> Param {
    Param {
        name,
        description,
        kind: ParamKind::Integer {
            min: 0,
            max: 255,
            unit: None,
        },
        required,
    }
}

const ANSWERED: Field = Field {
    name: "answered",
    description: "Whether the chip acknowledged",
    kind: ParamKind::Bool,
};

const JOB: &[Field] = &[Field {
    name: "status",
    description: "running: ask again after ready_in_ms. done: `answer` is the circuit's own text. refused: it didn't accept the command. no_answer: nothing at that address, so check power, wiring and that its LED is blue (I2C mode). bus_error: the wires don't work. cut_off: it stopped listening halfway. not_ready: it stayed busy. no_data: it had no answer. not_a_number: a reading without a number, perhaps because its outputs are turned off. garbled: this isn't an EZO circuit. idle: nothing was asked yet. If `sent` is true, the circuit got the command, whatever happened later",
    kind: ParamKind::Enum(&[
        "idle",
        "running",
        "done",
        "refused",
        "no_answer",
        "bus_error",
        "cut_off",
        "not_ready",
        "no_data",
        "not_a_number",
        "garbled",
    ]),
}];

/// The tools, in stable order.
pub const TOOLS: &[Tool] = &[
    Tool {
        output: JOB,
        ..Tool::observe(
            "read_state",
            "Read the latest answer",
            "The answer to the latest ezo_* call, or how far it is. After ezo_watch it has the number of samples, last, min, max, mean and trend_per_min of the first value",
        )
    },
    Tool {
        output: &[Field {
            name: "count",
            description: "How many addresses answered. `found` lists them",
            kind: ParamKind::Integer {
                min: 0,
                max: 112,
                unit: None,
            },
        }],
        ..Tool::observe(
            "i2c_scan",
            "Find I2C chips",
            "Find out which addresses answer on the I2C bus. Start here after connecting a sensor. Names are guesses from the address",
        )
    },
    Tool {
        params: &[ADDRESS, COUNT],
        output: &[ANSWERED],
        // Reading can clear a flag or take an answer that was waiting.
        idempotent: false,
        ..Tool::observe(
            "i2c_read",
            "Read from an I2C chip",
            "Read bytes from any chip without choosing a register",
        )
    },
    Tool {
        params: &[
            ADDRESS,
            byte("register", "Sent to the chip first", true),
            COUNT,
        ],
        output: &[ANSWERED],
        // To some chips, that byte is a command.
        safety: SafetyClass::Hazardous,
        idempotent: false,
        ..Tool::observe(
            "i2c_read_register",
            "Read a register of an I2C chip",
            "Read bytes from a register, for example the chip's ID to check that it's the right one. Read several registers at once where possible, since a person must approve each call",
        )
    },
    Tool {
        params: &[
            ADDRESS,
            byte(
                "register",
                "Register, or a command if there is no value",
                true,
            ),
            byte("value", "Value for the register", false),
        ],
        output: &[ANSWERED],
        safety: SafetyClass::Hazardous,
        idempotent: false,
        ..Tool::observe(
            "i2c_write",
            "Write to an I2C chip",
            "Write one byte to a register, or send a one-byte command. Check the chip's datasheet first: some registers can't be undone",
        )
    },
    Tool {
        params: &[
            CHIP,
            Param {
                name: "question",
                description: "status has the last restart's reason and the supply voltage. slope (pH only) has the acid and base slope in percent and the offset in mV: a new probe has over 90 % and under about 15 mV. temperature is the compensation setting. outputs (ec, do) is the order of the values in a reading. probe_constant (ec) must be the K of the probe. salinity and pressure (do) are compensation settings. scale (rtd) is c, k or f",
                kind: ParamKind::Enum(&[
                    "reading",
                    "info",
                    "status",
                    "calibration",
                    "slope",
                    "temperature",
                    "outputs",
                    "probe_constant",
                    "salinity",
                    "pressure",
                    "scale",
                ]),
                required: true,
            },
        ],
        output: JOB,
        ..Tool::observe(
            "ezo_ask",
            "Ask an Atlas circuit",
            "Ask an Atlas EZO circuit something. Get the answer with read_state after ready_in_ms",
        )
    },
    Tool {
        params: &[
            CHIP,
            Param {
                name: "samples",
                description: "Readings to take, one after the other. Each takes 0.6 to 1 second",
                kind: ParamKind::Integer {
                    min: 2,
                    max: MAX_SAMPLES,
                    unit: None,
                },
                required: true,
            },
        ],
        output: JOB,
        ..Tool::observe(
            "ezo_watch",
            "Watch an Atlas probe",
            "Take several readings to see whether they are steady, or react when the probe is moved. Follow it with read_state",
        )
    },
    Tool {
        params: &[
            CHIP,
            Param {
                name: "point",
                description: "ph: mid first, since it erases the others, then low and high. ec: check first that probe_constant is right, then dry, then either single, or low and high. do: zero in a zero-oxygen solution if needed, then air, with temperature, salinity and pressure at their defaults (20 °C, 0, 101.3 kPa). rtd: single, with scale c. clear erases the calibration. Check that with ezo_ask, since pH circuits before version 2.12 don't",
                kind: ParamKind::Enum(&[
                    "mid", "low", "high", "dry", "single", "air", "zero", "clear",
                ]),
                required: true,
            },
            known(
                "ph",
                "True pH of the solution, with at most 2 decimals. For ph: mid, low and high",
                0.0,
                14.0,
                units::PH,
            ),
            known(
                "us_per_cm",
                "True conductivity of the solution in µS/cm (not mS/cm), as a whole number. For ec: single, low and high",
                0.0,
                500_000.0,
                units::US_PER_CM,
            ),
            known(
                "celsius",
                "True temperature, with at most 2 decimals. For rtd: single",
                -100.0,
                500.0,
                units::CELSIUS,
            ),
        ],
        output: JOB,
        safety: SafetyClass::Hazardous,
        idempotent: false,
        ..Tool::observe(
            "ezo_calibrate",
            "Calibrate an Atlas probe",
            "Replace a calibration point, which the circuit keeps without power. First use ezo_watch until the readings are steady with the probe in the right solution. Then check with ezo_watch again",
        )
    },
];

#[derive(Debug, Clone, Copy, PartialEq)]
enum Status {
    Running {
        due_ms: u64,
        give_up_ms: u64,
    },
    Done,
    Refused,
    /// The address wasn't acknowledged, so nothing was sent.
    NoAnswer,
    BusError,
    /// Something was sent, or the driver can't tell.
    CutOff,
    NotReady,
    NoData,
    NotANumber,
    Garbled,
}

impl Status {
    fn name(self) -> &'static str {
        match self {
            Status::Running { .. } => "running",
            Status::Done => "done",
            Status::Refused => "refused",
            Status::NoAnswer => "no_answer",
            Status::BusError => "bus_error",
            Status::CutOff => "cut_off",
            Status::NotReady => "not_ready",
            Status::NoData => "no_data",
            Status::NotANumber => "not_a_number",
            Status::Garbled => "garbled",
        }
    }
}

impl<E: Error> From<E> for Status {
    fn from(error: E) -> Self {
        match error.kind() {
            ErrorKind::NoAcknowledge(NoAcknowledgeSource::Address) => Status::NoAnswer,
            ErrorKind::NoAcknowledge(_) => Status::CutOff,
            _ => Status::BusError,
        }
    }
}

/// Short text, without an allocator.
struct Line<const N: usize> {
    bytes: [u8; N],
    len: usize,
}

impl<const N: usize> Line<N> {
    fn new(text: fmt::Arguments<'_>) -> Self {
        let mut bytes = [0; N];
        let mut writer = SliceWriter::new(&mut bytes);
        let _ = writer.write_fmt(text);
        let len = writer.as_bytes().len();
        Self { bytes, len }
    }

    /// An answer, up to its closing zero. Anything unreadable becomes `?`.
    fn from_answer(answer: &[u8]) -> Self {
        let mut line = Self {
            bytes: [0; N],
            len: 0,
        };
        for (to, from) in line.bytes.iter_mut().zip(answer) {
            if *from == 0 {
                break;
            }
            *to = match from {
                b' '..=b'~' => *from,
                _ => b'?',
            };
            line.len += 1;
        }
        line
    }

    fn as_str(&self) -> &str {
        core::str::from_utf8(&self.bytes[..self.len]).unwrap_or("")
    }
}

/// The first value of each reading.
#[derive(Default)]
struct Samples {
    n: u32,
    last: f64,
    min: f64,
    max: f64,
    sum: f64,
    // For the trend: minutes since the start.
    t: f64,
    tt: f64,
    tv: f64,
}

impl Samples {
    fn add(&mut self, value: f64, minutes: f64) {
        if self.n == 0 {
            (self.min, self.max) = (value, value);
        }
        self.n += 1;
        self.last = value;
        self.min = self.min.min(value);
        self.max = self.max.max(value);
        self.sum += value;
        self.t += minutes;
        self.tt += minutes * minutes;
        self.tv += minutes * value;
    }

    /// Slope of the line that fits best.
    fn trend(&self) -> f64 {
        let n = f64::from(self.n);
        let spread = n * self.tt - self.t * self.t;
        if spread > 0.0 {
            (n * self.tv - self.t * self.sum) / spread
        } else {
            0.0
        }
    }
}

/// What a circuit was last told, and what came back.
struct Job {
    chip: &'static Chip,
    command: Line<24>,
    wait_ms: u32,
    /// Whether this changes the calibration.
    calibrates: bool,
    started_ms: u64,
    status: Status,
    /// The circuit has the whole command.
    sent: bool,
    /// Only in a watch: ask for the reading again, since it's lost.
    again: bool,
    answer: Line<48>,
    answered_ms: u64,
    /// Of a watch: readings still to come, including this one.
    left: u32,
    samples: Option<Samples>,
}

impl Job {
    /// Time until the last answer, while there is one to wait for.
    fn ready_in_ms(&self, now: u64) -> Option<u64> {
        let Status::Running { due_ms, .. } = self.status else {
            return None;
        };
        let more = u64::from(self.left.saturating_sub(1)) * u64::from(self.wait_ms);
        Some(due_ms.saturating_sub(now) + more)
    }

    /// Whether it ended without saying if the command was carried out.
    fn may_have_changed(&self) -> bool {
        !matches!(
            self.status,
            Status::Running { .. } | Status::Done | Status::Refused | Status::NoAnswer
        ) || (self.status == Status::NoAnswer && self.sent)
    }

    fn write(&self, now: u64, w: &mut dyn Write) -> fmt::Result {
        write!(
            w,
            "{{\"status\":\"{}\",\"chip\":\"{}\",\"command\":\"{}\",\"sent\":{}",
            self.status.name(),
            self.chip.name,
            self.command.as_str(),
            self.sent
        )?;
        if let Some(ready) = self.ready_in_ms(now) {
            write!(w, ",\"ready_in_ms\":{ready}")?;
        }
        if self.calibrates && self.may_have_changed() {
            w.write_str(",\"hint\":\"The calibration may have changed. Check it with ezo_ask and ezo_watch\"")?;
        }
        if self.answer.len > 0 {
            w.write_str(",\"answer\":\"")?;
            Escaper(&mut &mut *w).write_str(self.answer.as_str())?;
            let age = now.saturating_sub(self.answered_ms);
            write!(w, "\",\"answer_age_ms\":{age}")?;
        }
        if let Some(s) = self.samples.as_ref().filter(|s| s.n > 0) {
            write!(
                w,
                ",\"samples\":{},\"last\":{},\"min\":{},\"max\":{},\"mean\":{:.4},\"trend_per_min\":{:.4}",
                s.n,
                s.last,
                s.min,
                s.max,
                s.sum / f64::from(s.n),
                s.trend()
            )?;
        }
        w.write_char('}')
    }
}

/// The tools on one I2C bus.
pub struct Bench<I> {
    i2c: I,
    job: Option<Job>,
}

impl<I: I2c> Bench<I> {
    /// Uses the bus only when a tool is called.
    pub const fn new(i2c: I) -> Self {
        Self { i2c, job: None }
    }

    /// Tell a circuit something. Its answer comes later.
    fn start(&mut self, order: Order, now: u64) {
        let mut job = Job {
            chip: order.chip,
            command: order.command,
            wait_ms: order.wait_ms,
            calibrates: order.calibrates,
            started_ms: now,
            status: Status::Done,
            sent: false,
            again: false,
            answer: Line::from_answer(&[]),
            answered_ms: now,
            left: order.samples.unwrap_or(1),
            samples: order.samples.map(|_| Samples::default()),
        };
        job.status = self.send(&mut job, now, now + u64::from(order.wait_ms) + PATIENCE_MS);
        self.job = Some(job);
    }

    fn send(&mut self, job: &mut Job, now: u64, give_up_ms: u64) -> Status {
        let command = job.command.as_str().as_bytes();
        let result = self.i2c.write(job.chip.address, command);
        job.sent = result.is_ok();
        match result {
            Ok(()) => Status::Running {
                due_ms: now + u64::from(job.wait_ms),
                give_up_ms,
            },
            Err(error) => error.into(),
        }
    }

    /// Fetch an answer that is due, or in a watch, ask again if that failed.
    fn receive(&mut self, job: &mut Job, give_up_ms: u64, now: u64) {
        let mut frame = [0; 40];
        if job.again {
            let status = self.send(job, now, give_up_ms);
            job.again = !job.sent;
            job.status = or_retry(status, give_up_ms, now);
            return;
        }
        let result = self.i2c.read(job.chip.address, &mut frame);
        let [code, answer @ ..] = &frame;
        let status = match (result, code) {
            (Err(error), _) => or_retry(error.into(), give_up_ms, now),
            (Ok(()), 1) => Status::Done,
            (Ok(()), 2) => Status::Refused,
            (Ok(()), 254) => or_retry(Status::NotReady, give_up_ms, now),
            // After a failed read, the answer may be gone.
            (Ok(()), 255) if job.samples.is_some() => {
                job.again = true;
                or_retry(Status::NoData, give_up_ms, now)
            }
            (Ok(()), 255) => Status::NoData,
            _ => Status::Garbled,
        };
        job.status = status;
        if status != Status::Done {
            return;
        }
        job.answer = Line::from_answer(answer);
        job.answered_ms = now;
        job.left = job.left.saturating_sub(1);
        let Some(samples) = &mut job.samples else {
            return;
        };
        let first = job.answer.as_str().split(',').next().unwrap_or("");
        let Ok(value) = first.trim().parse() else {
            job.status = Status::NotANumber;
            return;
        };
        let ms = now.saturating_sub(job.started_ms);
        samples.add(value, ms as f64 / 60_000.0);
        if job.left > 0 {
            let give_up_ms = now + u64::from(job.wait_ms) + PATIENCE_MS;
            let status = self.send(job, now, give_up_ms);
            job.again = !job.sent;
            job.status = or_retry(status, give_up_ms, now);
        }
    }

    fn scan(&mut self, out: &mut dyn Write) -> fmt::Result {
        let (mut count, mut errors) = (0, 0);
        out.write_str("{\"found\":[")?;
        for address in ADDRESSES {
            // Only the address, so that nothing changes in the chip.
            match self.i2c.write(address, &[]).map_err(Status::from) {
                Ok(()) => {
                    count += 1;
                    if count <= 16 {
                        let comma = if count > 1 { "," } else { "" };
                        write!(
                            out,
                            "{comma}\"{address} (0x{address:02x}){}\"",
                            Guess(address)
                        )?;
                    }
                }
                Err(Status::NoAnswer | Status::CutOff) => {}
                Err(_) => errors += 1,
            }
            // Each may take until a timeout, and the bus won't recover.
            if errors == 3 {
                break;
            }
        }
        write!(out, "],\"count\":{count}")?;
        let hint = if errors > 0 {
            "The bus doesn't work. SDA or SCL may be shorted, or the pull-up resistors to 3.3 V may be missing"
        } else if count == 0 {
            "Nothing answered. Check power and ground, that SDA and SCL aren't swapped, and the pull-up resistors. Atlas circuits come in UART mode (green LED) and must be switched to I2C mode (blue LED)"
        } else if count > 100 {
            "Every address seems to answer, so SDA is probably held low"
        } else {
            return out.write_char('}');
        };
        write!(out, ",\"hint\":\"{hint}\"}}")
    }

    fn read(&mut self, args: &Args<'_>, out: &mut dyn Write) -> Result<Outcome, CallError> {
        let address = byte_arg(args, "address")?;
        let count = usize::from(byte_arg(args, "count")?).min(MAX_READ);
        let mut buf = [0; MAX_READ];
        let bytes = &mut buf[..count];
        let result = match args.tool().name {
            "i2c_read" => self.i2c.read(address, bytes),
            _ => {
                let register = [byte_arg(args, "register")?];
                self.i2c.write_read(address, &register, bytes)
            }
        };
        let result = result.map_err(Status::from);
        let _ = write_read(result, bytes, out);
        Ok(match result {
            Ok(()) => Outcome::Applied,
            // The register may have been sent.
            Err(_) => Outcome::Unknown,
        })
    }

    fn write(&mut self, args: &Args<'_>, out: &mut dyn Write) -> Result<Outcome, CallError> {
        let address = byte_arg(args, "address")?;
        let register = byte_arg(args, "register")?;
        let result = match args.int("value") {
            Some(_) => self
                .i2c
                .write(address, &[register, byte_arg(args, "value")?]),
            None => self.i2c.write(address, &[register]),
        };
        let result = result.map_err(Status::from);
        let _ = write_read(result, &[], out);
        Ok(match result {
            Ok(()) => Outcome::Applied,
            Err(Status::NoAnswer) => Outcome::Failed,
            // Part of it may have arrived.
            Err(_) => Outcome::Unknown,
        })
    }

    fn write_state(&self, now: u64, w: &mut dyn Write) -> fmt::Result {
        match &self.job {
            Some(job) => job.write(now, w),
            None => w.write_str("{\"status\":\"idle\"}"),
        }
    }
}

/// What to tell a circuit.
struct Order {
    chip: &'static Chip,
    command: Line<24>,
    wait_ms: u32,
    calibrates: bool,
    samples: Option<u32>,
}

impl Order {
    /// The command for an `ezo_*` call. Fails if it doesn't suit the circuit.
    fn new(args: &Args<'_>) -> Result<Self, Reject> {
        let chip = args
            .variant("chip")
            .and_then(ezo::chip)
            .ok_or(Reject::Missing("chip"))?;
        let mut order = Order {
            chip,
            command: Line::new(format_args!("R")),
            wait_ms: chip.reading_ms,
            calibrates: false,
            samples: args.int("samples").and_then(|n| u32::try_from(n).ok()),
        };
        if let Some(question) = args.variant("question") {
            let command = chip
                .question(question)
                .ok_or(Reject::Conflict("question"))?;
            order.command = Line::new(format_args!("{command}"));
            if question != "reading" {
                order.wait_ms = SHORT_MS;
            }
        }
        if let Some(point) = args.variant("point") {
            let point = chip.point(point).ok_or(Reject::Conflict("point"))?;
            order.command = calibration(chip, point, args)?;
            order.calibrates = true;
            order.wait_ms = match point.name {
                "clear" => SHORT_MS,
                _ => chip.calibrate_ms,
            };
        }
        Ok(order)
    }
}

fn calibration(chip: &Chip, point: &Point, args: &Args<'_>) -> Result<Line<24>, Reject> {
    for name in ["ph", "us_per_cm", "celsius"] {
        let wanted = point.range.is_some() && name == chip.value;
        if !wanted && args.number(name).is_some() {
            return Err(Reject::Conflict(name));
        }
    }
    let Some((min, max)) = point.range else {
        return Ok(Line::new(format_args!("{}", point.command)));
    };
    let value = args.number(chip.value).ok_or(Reject::Missing(chip.value))?;
    let text: Line<16> = Line::new(format_args!("{value:.*}", chip.decimals));
    // Never calibrate with another number than the person approved.
    if !(min..=max).contains(&value) || text.as_str().parse() != Ok(value) {
        return Err(Reject::Range(chip.value));
    }
    Ok(Line::new(format_args!(
        "{},{}",
        point.command,
        text.as_str()
    )))
}

/// Try again soon after a failure, as long as there is time.
fn or_retry(status: Status, give_up_ms: u64, now: u64) -> Status {
    match status {
        Status::Running { .. } => status,
        _ if now >= give_up_ms => status,
        _ => Status::Running {
            due_ms: now + RETRY_MS,
            give_up_ms,
        },
    }
}

/// What usually has this address.
struct Guess(u8);

impl fmt::Display for Guess {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let Some(chip) = CHIPS.iter().find(|chip| chip.address == self.0) {
            return write!(f, " maybe Atlas EZO {}", chip.title);
        }
        f.write_str(match self.0 {
            0x23 => " maybe BH1750 light sensor",
            0x62 => " maybe Atlas EZO ORP",
            0x6c => " maybe Atlas EZO oxygen gas",
            _ => "",
        })
    }
}

fn write_read(result: Result<(), Status>, bytes: &[u8], out: &mut dyn Write) -> fmt::Result {
    write!(out, "{{\"answered\":{}", result.is_ok())?;
    if let Err(status) = result {
        write!(out, ",\"error\":\"{}\"", status.name())?;
    } else if !bytes.is_empty() {
        out.write_str(",\"hex\":\"")?;
        for (i, byte) in bytes.iter().enumerate() {
            let space = if i > 0 { " " } else { "" };
            write!(out, "{space}{byte:02x}")?;
        }
        out.write_char('"')?;
    }
    out.write_char('}')
}

fn byte_arg(args: &Args<'_>, name: &'static str) -> Result<u8, CallError> {
    args.int(name)
        .and_then(|value| u8::try_from(value).ok())
        .ok_or(CallError::Invalid(Reject::Missing(name)))
}

impl<I: I2c> Device for Bench<I> {
    fn tools(&self) -> &'static [Tool] {
        TOOLS
    }

    fn info(&self) -> (&'static str, &'static str) {
        ("i2c-bench", env!("CARGO_PKG_VERSION"))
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
        let now = meta.now_ms;
        if meta.dry_run {
            return Err(CallError::DryRunUnsupported);
        }
        if tool.name == "read_state" {
            let _ = self.write_state(now, out);
            return Ok(Outcome::Applied);
        }
        // Before a person is asked, so that nobody approves what can't be done.
        let order = match tool.name.starts_with("ezo_") {
            true => Some(Order::new(&args).map_err(CallError::Invalid)?),
            false => None,
        };
        // Anything else on the bus could take the answer that is awaited.
        if let Some(ready) = self.job.as_ref().and_then(|job| job.ready_in_ms(now)) {
            let retry_after_ms = u32::try_from(ready.max(RETRY_MS)).unwrap_or(u32::MAX);
            return Err(CallError::Policy(Decision::Deferred { retry_after_ms }));
        }
        if tool.safety.requires_confirmation() && !meta.confirmed {
            return Err(CallError::Policy(Decision::NeedsConfirmation));
        }
        let Some(order) = order else {
            return match tool.name {
                "i2c_write" => self.write(&args, out),
                "i2c_scan" => {
                    let _ = self.scan(out);
                    Ok(Outcome::Applied)
                }
                _ => self.read(&args, out),
            };
        };
        self.start(order, now);
        let _ = self.write_state(now, out);
        Ok(match (&self.job, tool.safety.read_only()) {
            (_, true) => Outcome::Applied,
            (Some(job), false) if job.status == Status::NoAnswer => Outcome::Failed,
            // It has the command, but hasn't said whether it accepts it.
            _ => Outcome::Unknown,
        })
    }

    fn poll(&mut self, now_ms: u64, out: &mut dyn Write) -> Option<&'static str> {
        let mut job = self.job.take()?;
        if let Status::Running { due_ms, give_up_ms } = job.status {
            if now_ms >= due_ms {
                self.receive(&mut job, give_up_ms, now_ms);
                let finished = !matches!(job.status, Status::Running { .. });
                self.job = Some(job);
                if finished {
                    let _ = self.write_state(now_ms, out);
                    return Some("answer");
                }
                return None;
            }
        }
        self.job = Some(job);
        None
    }
}
