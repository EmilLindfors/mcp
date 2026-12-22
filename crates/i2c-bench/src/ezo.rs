//! Atlas Scientific EZO circuits in I2C mode.
//!
//! A command is text. The answer is read later, and starts with a status byte.
//! Reading too early gives "not ready". The commands and times are those of
//! Atlas' own library and of measurements on real circuits.
//!
//! `Sleep`, `Factory` and commands that change the address or leave I2C mode
//! aren't offered. A pH circuit with firmware 2.15 didn't wake from `Sleep` until
//! its power was cut.

/// A kind of circuit, at its default address.
#[derive(Debug, PartialEq)]
pub struct Chip {
    /// As in the tools.
    pub name: &'static str,
    /// What it measures.
    pub title: &'static str,
    /// Default I2C address.
    pub address: u8,
    /// Time for a reading.
    pub reading_ms: u32,
    /// Time to calibrate.
    pub calibrate_ms: u32,
    /// Decimals of a calibration value.
    pub decimals: usize,
    /// The tool parameter for that value.
    pub value: &'static str,
    /// How it can be calibrated.
    pub points: &'static [Point],
    /// What it can be asked besides [`COMMON`].
    pub questions: &'static [(&'static str, &'static str)],
}

/// A way to calibrate.
#[derive(Debug, PartialEq)]
pub struct Point {
    /// As in the tools.
    pub name: &'static str,
    /// The command, without its value.
    pub command: &'static str,
    /// The values that make sense, if it takes one.
    pub range: Option<(f64, f64)>,
}

const fn point(name: &'static str, command: &'static str, range: Option<(f64, f64)>) -> Point {
    Point {
        name,
        command,
        range,
    }
}

/// Time for everything but readings and calibration.
pub const SHORT_MS: u32 = 300;

/// Questions that every circuit answers.
pub const COMMON: &[(&str, &str)] = &[
    ("reading", "R"),
    ("info", "i"),
    ("status", "Status"),
    ("calibration", "Cal,?"),
];

const TEMPERATURE: (&str, &str) = ("temperature", "T,?");
const OUTPUTS: (&str, &str) = ("outputs", "O,?");
const CLEAR: Point = point("clear", "Cal,clear", None);

/// The circuits that the tools know.
pub const CHIPS: &[Chip] = &[
    Chip {
        name: "ph",
        title: "pH",
        address: 0x63,
        reading_ms: 900,
        calibrate_ms: 900,
        decimals: 2,
        value: "ph",
        points: &[
            point("mid", "Cal,mid", Some((6.0, 8.0))),
            point("low", "Cal,low", Some((1.0, 6.0))),
            point("high", "Cal,high", Some((8.0, 14.0))),
            CLEAR,
        ],
        questions: &[("slope", "Slope,?"), TEMPERATURE],
    },
    Chip {
        name: "ec",
        title: "conductivity",
        address: 0x64,
        reading_ms: 600,
        calibrate_ms: 600,
        decimals: 0,
        value: "us_per_cm",
        points: &[
            point("dry", "Cal,dry", None),
            point("single", "Cal", Some((10.0, 500_000.0))),
            point("low", "Cal,low", Some((10.0, 500_000.0))),
            point("high", "Cal,high", Some((10.0, 500_000.0))),
            CLEAR,
        ],
        questions: &[TEMPERATURE, OUTPUTS, ("probe_constant", "K,?")],
    },
    Chip {
        name: "do",
        title: "dissolved oxygen",
        address: 0x61,
        reading_ms: 600,
        calibrate_ms: 1300,
        decimals: 0,
        value: "",
        points: &[
            point("zero", "Cal,0", None),
            point("air", "Cal", None),
            CLEAR,
        ],
        questions: &[
            TEMPERATURE,
            OUTPUTS,
            ("salinity", "S,?"),
            ("pressure", "P,?"),
        ],
    },
    Chip {
        name: "rtd",
        title: "temperature",
        address: 0x66,
        reading_ms: 600,
        calibrate_ms: 600,
        decimals: 2,
        value: "celsius",
        points: &[point("single", "Cal", Some((-100.0, 500.0))), CLEAR],
        questions: &[("scale", "S,?")],
    },
];

/// The circuit with this name.
pub fn chip(name: &str) -> Option<&'static Chip> {
    CHIPS.iter().find(|chip| chip.name == name)
}

impl Chip {
    /// The command for a question, if this circuit can answer it.
    pub fn question(&self, name: &str) -> Option<&'static str> {
        COMMON
            .iter()
            .chain(self.questions)
            .find(|(question, _)| *question == name)
            .map(|(_, command)| *command)
    }

    /// Find a way to calibrate.
    pub fn point(&self, name: &str) -> Option<&'static Point> {
        self.points.iter().find(|point| point.name == name)
    }
}
