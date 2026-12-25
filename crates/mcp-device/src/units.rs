//! Units as [UCUM](https://ucum.org/ucum) case-sensitive codes.
//!
//! UCUM is the established machine-readable standard for units (also used by HL7
//! FHIR and the W3C Web of Things), so `Cel` means degrees Celsius everywhere and an LLM or a
//! gateway can convert units without guessing.

/// A UCUM unit code.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Unit(pub &'static str);

impl Unit {
    /// The UCUM code, e.g. `"Cel"`.
    pub const fn code(&self) -> &'static str {
        self.0
    }
}

/// Degrees Celsius.
pub const CELSIUS: Unit = Unit("Cel");
/// Kelvin.
pub const KELVIN: Unit = Unit("K");
/// Percent.
pub const PERCENT: Unit = Unit("%");
/// Dimensionless ratio (0..1).
pub const RATIO: Unit = Unit("1");
/// Milliseconds.
pub const MILLISECOND: Unit = Unit("ms");
/// Seconds.
pub const SECOND: Unit = Unit("s");
/// Minutes.
pub const MINUTE: Unit = Unit("min");
/// Lux.
pub const LUX: Unit = Unit("lx");
/// Watts.
pub const WATT: Unit = Unit("W");
/// Milligrams per litre (e.g. dissolved oxygen).
pub const MG_PER_L: Unit = Unit("mg/L");
/// Metres.
pub const METRE: Unit = Unit("m");
/// Centimetres.
pub const CENTIMETRE: Unit = Unit("cm");
/// Plane angle in degrees (e.g. hue).
pub const DEGREE: Unit = Unit("deg");
/// Hertz.
pub const HERTZ: Unit = Unit("Hz");
/// pH.
pub const PH: Unit = Unit("[pH]");
/// Microsiemens per centimetre, for conductivity.
pub const US_PER_CM: Unit = Unit("uS/cm");
