//! Static tool descriptions: the single source of truth for validation,
//! policy and the MCP `tools/list` entry.

use crate::units::Unit;

/// How much a tool can affect the physical world. Drives MCP tool
/// annotations and whether a human must confirm a call.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum SafetyClass {
    /// Reads state; no side effects.
    Observe,
    /// Changes a setpoint or preference; easily reversed, low consequence.
    Adjust,
    /// Starts or stops a physical process (energy, motion, heat).
    Actuate,
    /// Can cause harm or loss if wrong (locks, valves, heaters without
    /// cut-off). Requires human confirmation for every call.
    Hazardous,
}

impl SafetyClass {
    /// Lower-case name used in JSON.
    pub const fn as_str(self) -> &'static str {
        match self {
            SafetyClass::Observe => "observe",
            SafetyClass::Adjust => "adjust",
            SafetyClass::Actuate => "actuate",
            SafetyClass::Hazardous => "hazardous",
        }
    }

    /// MCP `readOnlyHint`.
    pub const fn read_only(self) -> bool {
        matches!(self, SafetyClass::Observe)
    }

    /// MCP `destructiveHint`. Physical actuation that cannot be undone by a
    /// later call counts as destructive, so clients prompt before it.
    pub const fn destructive(self) -> bool {
        matches!(self, SafetyClass::Hazardous)
    }

    /// Whether every call needs explicit human confirmation (served through
    /// MCP's multi-round-trip `input_required` result).
    pub const fn requires_confirmation(self) -> bool {
        matches!(self, SafetyClass::Hazardous)
    }
}

/// The type and constraints of one parameter.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ParamKind {
    /// A finite real number in `[min, max]`. Integers are accepted.
    Number {
        /// Inclusive lower bound.
        min: f64,
        /// Inclusive upper bound.
        max: f64,
        /// UCUM unit.
        unit: Unit,
    },
    /// An integer in `[min, max]`. Floats are accepted only if integral.
    Integer {
        /// Inclusive lower bound.
        min: i64,
        /// Inclusive upper bound.
        max: i64,
        /// UCUM unit, if the quantity has one.
        unit: Option<Unit>,
    },
    /// One of a fixed set of strings.
    Enum(&'static [&'static str]),
    /// A boolean (only `true`/`false`; strings are rejected).
    Bool,
}

/// One input parameter.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Param {
    /// Argument name.
    pub name: &'static str,
    /// Human/LLM-facing description.
    pub description: &'static str,
    /// Type and constraints.
    pub kind: ParamKind,
    /// Whether the argument must be present.
    pub required: bool,
}

/// One field of a tool's structured output (`outputSchema`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Field {
    /// Field name.
    pub name: &'static str,
    /// Description.
    pub description: &'static str,
    /// Type and range (ranges document expected values; outputs aren't validated).
    pub kind: ParamKind,
}

/// Something that a device reports by itself, from
/// [`Device::poll`](crate::device::Device::poll), and that clients can wait for.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Event {
    /// The name that `poll` returns.
    pub name: &'static str,
    /// Human-readable title.
    pub title: &'static str,
    /// When it happens, and what to do then. Written for the model.
    pub description: &'static str,
    /// What `poll` writes.
    pub data: &'static [Field],
}

/// Lease policy for an actuation: the device reverts on its own when the
/// lease ends, whether or not anyone is still connected.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LeaseSpec {
    /// Longest lease a caller may request, in milliseconds.
    pub max_ms: u32,
    /// Lease applied when the caller asks for none.
    pub default_ms: Option<u32>,
    /// Whether every call must carry a lease (explicit or default). When
    /// `false` and there is no default, a call without a lease is open-ended.
    pub required: bool,
}

/// A tool exposed by a device.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Tool {
    /// Stable tool name (also hashed into the binary-binding id).
    pub name: &'static str,
    /// Short human-readable title.
    pub title: &'static str,
    /// Description for the model.
    pub description: &'static str,
    /// Input parameters.
    pub params: &'static [Param],
    /// Structured output fields.
    pub output: &'static [Field],
    /// Safety class.
    pub safety: SafetyClass,
    /// Repeating the same call has no further effect.
    pub idempotent: bool,
    /// The device can predict the call's result without acting.
    pub dry_run: bool,
    /// Lease policy, for actuations that must end on their own.
    pub lease: Option<LeaseSpec>,
    /// Minimum time between two applied calls of this tool (0 = no limit).
    pub min_interval_ms: u32,
}

impl Tool {
    /// A read-only tool with no parameters and no policy.
    pub const fn observe(
        name: &'static str,
        title: &'static str,
        description: &'static str,
    ) -> Self {
        Tool {
            name,
            title,
            description,
            params: &[],
            output: &[],
            safety: SafetyClass::Observe,
            idempotent: true,
            dry_run: false,
            lease: None,
            min_interval_ms: 0,
        }
    }

    /// 16-bit id for binary bindings: CRC-16/CCITT of the name.
    pub const fn id(&self) -> u16 {
        let b = self.name.as_bytes();
        let mut crc: u16 = 0xFFFF;
        let mut i = 0;
        while i < b.len() {
            crc ^= (b[i] as u16) << 8;
            let mut k = 0;
            while k < 8 {
                crc = if crc & 0x8000 != 0 {
                    (crc << 1) ^ 0x1021
                } else {
                    crc << 1
                };
                k += 1;
            }
            i += 1;
        }
        crc
    }

    /// Find a parameter by name.
    pub fn param(&self, name: &str) -> Option<(usize, &'static Param)> {
        self.params.iter().enumerate().find(|(_, p)| p.name == name)
    }
}

/// Look up a tool by name in a table.
pub fn find<'t>(tools: &'t [Tool], name: &str) -> Option<&'t Tool> {
    tools.iter().find(|t| t.name == name)
}

/// First pair of tools in `tools` whose names or 16-bit ids collide.
pub const fn find_collision(tools: &[Tool]) -> Option<(usize, usize)> {
    let mut i = 0;
    while i < tools.len() {
        let mut j = i + 1;
        while j < tools.len() {
            if tools[i].id() == tools[j].id() {
                return Some((i, j));
            }
            j += 1;
        }
        i += 1;
    }
    None
}

/// Digest of a tool table: names, ids, safety classes and parameter
/// constraints. A gateway compares it with the device's to detect firmware
/// built from a different description (drift) before forwarding any call.
pub fn table_digest(tools: &[Tool]) -> u64 {
    let mut h = Fnv::default();
    for t in tools {
        h.bytes(t.name.as_bytes());
        h.bytes(&t.id().to_be_bytes());
        h.bytes(t.safety.as_str().as_bytes());
        h.bytes(&[t.idempotent as u8, t.dry_run as u8]);
        for p in t.params {
            h.bytes(p.name.as_bytes());
            h.bytes(&[p.required as u8]);
            match p.kind {
                ParamKind::Number { min, max, unit } => {
                    h.bytes(b"n");
                    h.bytes(&min.to_bits().to_be_bytes());
                    h.bytes(&max.to_bits().to_be_bytes());
                    h.bytes(unit.code().as_bytes());
                }
                ParamKind::Integer { min, max, unit } => {
                    h.bytes(b"i");
                    h.bytes(&min.to_be_bytes());
                    h.bytes(&max.to_be_bytes());
                    h.bytes(unit.map_or("", |u| u.code()).as_bytes());
                }
                ParamKind::Enum(vs) => {
                    h.bytes(b"e");
                    for v in vs {
                        h.bytes(v.as_bytes());
                        h.bytes(&[0]);
                    }
                }
                ParamKind::Bool => h.bytes(b"b"),
            }
        }
        h.bytes(&[0xff]);
    }
    h.0
}

/// Digest of all that a device offers. The same as [`table_digest`] if it has no
/// events. Otherwise a gateway could offer events that the firmware never sends.
pub fn digest(tools: &[Tool], events: &[Event]) -> u64 {
    let mut h = Fnv(table_digest(tools));
    for event in events {
        h.bytes(event.name.as_bytes());
        h.bytes(&[0xff]);
    }
    h.0
}

/// [`fnv1a64`](crate::fnv1a64), given the bytes in several parts.
#[derive(Debug, Clone)]
pub struct Fnv(pub(crate) u64);

impl Default for Fnv {
    fn default() -> Self {
        Fnv(crate::fnv1a64(&[]))
    }
}

impl Fnv {
    /// Hash of the bytes so far.
    pub fn finish(&self) -> u64 {
        self.0
    }

    /// Add more bytes.
    pub fn bytes(&mut self, b: &[u8]) {
        for &x in b {
            self.0 ^= x as u64;
            self.0 = self.0.wrapping_mul(0x0000_0100_0000_01b3);
        }
    }
}
