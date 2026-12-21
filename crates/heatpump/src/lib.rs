//! # heatpump
//!
//! A Panasonic heat pump (indoor unit driven by IR) as an MCP device, built
//! on [`mcp_device`]. It's the first test device for the device extension
//! because IR is send-and-hope: the unit never acknowledges, so the device
//! has to be honest about *outcome unknown* and report commanded rather than
//! measured state.
//!
//! Policy enforced here, on the device:
//! - strict arguments: whole degrees 16–30 °C, known modes and fan speeds;
//! - optional heating/cooling lease (`for_min`): when it ends the device
//!   restores the state from before the call, even if no gateway is connected;
//! - compressor protection: no power-on within 3 minutes of a power-off;
//! - at most one IR command every 2 s;
//! - idempotency keys: a retried call is answered from memory, not re-sent.
//!
//! The crate is `no_std`. IR encoding is behind the [`IrSink`] trait; with
//! the `panasonic` feature, [`panasonic::PanasonicIr`] produces real frames
//! with the `panasonic-ac` crate.
#![cfg_attr(not(feature = "panasonic"), no_std)]
#![forbid(unsafe_code)]

#[cfg(feature = "panasonic")]
pub mod panasonic;

use core::fmt::{self, Write};

use mcp_device::desc::{Field, LeaseSpec, Param, ParamKind, SafetyClass, Tool, find};
use mcp_device::guard::{Decision, Guard, Request};
use mcp_device::units::{CELSIUS, MINUTE, SECOND};
use mcp_device::validate::{ArgValue, Reject, validate};
use mcp_device::{Observed, Outcome, Source, json};

/// Operating mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// Heating.
    Heat,
    /// Cooling.
    Cool,
    /// Dehumidifying.
    Dry,
    /// Fan only.
    Fan,
    /// Automatic.
    Auto,
}

/// Fan speed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FanSpeed {
    /// Automatic.
    Auto,
    /// Minimum.
    Min,
    /// Low.
    Low,
    /// Medium.
    Medium,
    /// High.
    High,
    /// Maximum.
    Max,
}

const MODES: &[&str] = &["heat", "cool", "dry", "fan", "auto"];
const FANS: &[&str] = &["auto", "min", "low", "medium", "high", "max"];

impl Mode {
    fn parse(s: &str) -> Mode {
        match s {
            "heat" => Mode::Heat,
            "cool" => Mode::Cool,
            "dry" => Mode::Dry,
            "fan" => Mode::Fan,
            _ => Mode::Auto,
        }
    }

    /// Lower-case name.
    pub const fn as_str(self) -> &'static str {
        match self {
            Mode::Heat => "heat",
            Mode::Cool => "cool",
            Mode::Dry => "dry",
            Mode::Fan => "fan",
            Mode::Auto => "auto",
        }
    }
}

impl FanSpeed {
    fn parse(s: &str) -> FanSpeed {
        match s {
            "min" => FanSpeed::Min,
            "low" => FanSpeed::Low,
            "medium" => FanSpeed::Medium,
            "high" => FanSpeed::High,
            "max" => FanSpeed::Max,
            _ => FanSpeed::Auto,
        }
    }

    /// Lower-case name.
    pub const fn as_str(self) -> &'static str {
        match self {
            FanSpeed::Auto => "auto",
            FanSpeed::Min => "min",
            FanSpeed::Low => "low",
            FanSpeed::Medium => "medium",
            FanSpeed::High => "high",
            FanSpeed::Max => "max",
        }
    }
}

/// The full state an IR command carries. Panasonic remotes always send the
/// whole state, never a delta, which is what makes re-sending safe.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Command {
    /// Unit on or off.
    pub power: bool,
    /// Operating mode.
    pub mode: Mode,
    /// Target temperature, whole °C.
    pub target_c: u8,
    /// Fan speed.
    pub fan: FanSpeed,
}

impl Command {
    /// The state assumed at boot: off, heat 20 °C, auto fan.
    pub const OFF: Command = Command {
        power: false,
        mode: Mode::Heat,
        target_c: 20,
        fan: FanSpeed::Auto,
    };
}

/// The IR driver could not transmit; nothing was sent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IrError;

/// Something that can emit an IR command. Returning `Ok` means it was
/// transmitted, not that the unit received it.
pub trait IrSink {
    /// Transmit the full state.
    fn send(&mut self, cmd: &Command) -> Result<(), IrError>;
}

/// Minimum off time before the compressor may start again.
pub const COMPRESSOR_REST_MS: u64 = 3 * 60 * 1000;

/// `set_climate`: power on with a mode, target and fan.
pub const SET_CLIMATE: Tool = Tool {
    name: "set_climate",
    title: "Set heat pump climate",
    description: "Turn the heat pump on with a mode and target temperature. \
                  The unit gives no acknowledgement over IR, so the result reports \
                  outcome 'unknown' and the commanded state; it does not confirm the unit responded. \
                  Use for_min to run temporarily: when it ends, the previous state is restored.",
    params: &[
        Param {
            name: "mode",
            description: "Operating mode",
            kind: ParamKind::Enum(MODES),
            required: true,
        },
        Param {
            name: "target",
            description: "Target room temperature, whole degrees",
            kind: ParamKind::Integer {
                min: 16,
                max: 30,
                unit: Some(CELSIUS),
            },
            required: true,
        },
        Param {
            name: "fan",
            description: "Fan speed (default auto)",
            kind: ParamKind::Enum(FANS),
            required: false,
        },
        Param {
            name: "for_min",
            description: "Run only for this long, then restore the previous state",
            kind: ParamKind::Integer {
                min: 1,
                max: 240,
                unit: Some(MINUTE),
            },
            required: false,
        },
    ],
    output: STATE_FIELDS,
    safety: SafetyClass::Actuate,
    idempotent: true,
    lease: Some(LeaseSpec {
        max_ms: 240 * 60_000,
        default_ms: None,
        required: false,
    }),
    min_interval_ms: 2_000,
};

/// `power_off`: turn the unit off. Always allowed; it's the safe state.
pub const POWER_OFF: Tool = Tool {
    name: "power_off",
    title: "Turn heat pump off",
    description: "Turn the heat pump off and cancel any temporary run. Outcome is 'unknown' (IR has no acknowledgement).",
    params: &[],
    output: STATE_FIELDS,
    safety: SafetyClass::Actuate,
    idempotent: true,
    lease: None,
    min_interval_ms: 0,
};

/// `read_state`: the commanded state, how old it is, and how sure we are.
pub const READ_STATE: Tool = Tool {
    output: STATE_FIELDS,
    ..Tool::observe(
        "read_state",
        "Read heat pump state",
        "The last state the device commanded over IR (not measured), its age, the outcome of the last command, and any running temporary period.",
    )
};

const STATE_FIELDS: &[Field] = &[
    Field {
        name: "power",
        description: "Commanded power",
        kind: ParamKind::Bool,
    },
    Field {
        name: "mode",
        description: "Commanded mode",
        kind: ParamKind::Enum(MODES),
    },
    Field {
        name: "target",
        description: "Commanded target",
        kind: ParamKind::Integer {
            min: 16,
            max: 30,
            unit: Some(CELSIUS),
        },
    },
    Field {
        name: "fan",
        description: "Commanded fan speed",
        kind: ParamKind::Enum(FANS),
    },
    Field {
        name: "source",
        description: "Provenance of the values",
        kind: ParamKind::Enum(&["commanded", "measured", "estimated"]),
    },
    Field {
        name: "outcome",
        description: "Outcome of the last command",
        kind: ParamKind::Enum(&[
            "verified", "applied", "unknown", "rejected", "deferred", "failed",
        ]),
    },
    Field {
        name: "age_s",
        description: "Seconds since the state was commanded",
        kind: ParamKind::Integer {
            min: 0,
            max: i64::MAX,
            unit: Some(SECOND),
        },
    },
    Field {
        name: "lease_s",
        description: "Seconds left of a temporary run (0 if none)",
        kind: ParamKind::Integer {
            min: 0,
            max: i64::MAX,
            unit: Some(SECOND),
        },
    },
];

/// All tools, in stable order.
pub const TOOLS: &[Tool] = &[SET_CLIMATE, POWER_OFF, READ_STATE];

/// Per-call context from the transport (MCP `_meta` / the binary binding).
#[derive(Debug, Clone, Copy, Default)]
pub struct CallMeta {
    /// Device monotonic time in ms.
    pub now_ms: u64,
    /// Idempotency key from the caller (hash strings with `mcp_device::fnv1a64`).
    pub idempotency_key: Option<u64>,
    /// Human confirmation was obtained.
    pub confirmed: bool,
}

/// What the device reports after every call.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Snapshot {
    /// Commanded state, with provenance and age.
    pub state: Observed<Command>,
    /// Outcome of the most recent command.
    pub last_outcome: Outcome,
    /// Remaining temporary-run time.
    pub lease_remaining_ms: Option<u64>,
    /// Time of the snapshot.
    pub now_ms: u64,
}

/// A refused call. Maps to an MCP tool error (`isError: true`), except
/// `NeedsConfirmation`, which maps to an `input_required` result.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CallError {
    /// No such tool.
    UnknownTool,
    /// Arguments failed validation.
    Invalid(Reject),
    /// A policy check declined the call.
    Policy(Decision),
    /// The IR driver failed; nothing was transmitted.
    Transmit,
}

impl CallError {
    /// Machine-readable reason.
    pub fn code(&self) -> &'static str {
        match self {
            CallError::UnknownTool => "unknown_tool",
            CallError::Invalid(r) => r.code(),
            CallError::Policy(Decision::Deferred { .. }) => "deferred",
            CallError::Policy(Decision::NeedsConfirmation) => "needs_confirmation",
            CallError::Policy(Decision::LeaseTooLong { .. }) => "lease_too_long",
            CallError::Policy(Decision::LeaseRequired) => "lease_required",
            CallError::Policy(Decision::LeaseNotSupported) => "lease_not_supported",
            CallError::Policy(Decision::KeyReused) => "idempotency_key_reused",
            CallError::Policy(_) => "policy",
            CallError::Transmit => "transmit_failed",
        }
    }
}

/// The heat pump device.
pub struct HeatPump<IR> {
    ir: IR,
    guard: Guard<8, 4>,
    state: Observed<Command>,
    last_outcome: Outcome,
    last_off_ms: Option<u64>,
    /// State to restore when a temporary run ends.
    restore: Option<Command>,
}

impl<IR: IrSink> HeatPump<IR> {
    /// A device assumed off at boot.
    pub const fn new(ir: IR) -> Self {
        HeatPump {
            ir,
            guard: Guard::new(),
            state: Observed {
                value: Command::OFF,
                at_ms: 0,
                source: Source::Commanded,
            },
            last_outcome: Outcome::Unknown,
            last_off_ms: None,
            restore: None,
        }
    }

    /// Access the IR sink (e.g. to inspect a mock).
    pub fn ir(&self) -> &IR {
        &self.ir
    }

    /// Current snapshot.
    pub fn snapshot(&self, now_ms: u64) -> Snapshot {
        Snapshot {
            state: self.state,
            last_outcome: self.last_outcome,
            lease_remaining_ms: self.guard.lease_remaining(&SET_CLIMATE, now_ms),
            now_ms,
        }
    }

    /// Call a tool by name.
    pub fn call<'a>(
        &mut self,
        tool: &str,
        args: impl IntoIterator<Item = (&'a str, ArgValue<'a>)>,
        meta: CallMeta,
    ) -> Result<Snapshot, CallError> {
        let tool = find(TOOLS, tool).ok_or(CallError::UnknownTool)?;
        let args = validate(tool, args).map_err(CallError::Invalid)?;
        let now = meta.now_ms;

        if tool.safety.read_only() {
            return Ok(self.snapshot(now));
        }

        let lease_ms = args.int("for_min").map(|m| (m as u32) * 60_000);
        let req = Request {
            tool,
            now_ms: now,
            idempotency_key: meta.idempotency_key,
            lease_ms,
            confirmed: meta.confirmed,
        };
        let decision = self.guard.admit(&req);
        match decision {
            Decision::Proceed { .. } => {}
            Decision::Replay(_) => return Ok(self.snapshot(now)),
            other => return Err(CallError::Policy(other)),
        }

        let next = if tool.name == POWER_OFF.name {
            Command {
                power: false,
                ..self.state.value
            }
        } else {
            let next = Command {
                power: true,
                mode: Mode::parse(args.variant("mode").unwrap_or("auto")),
                target_c: args.int("target").unwrap_or(20) as u8,
                fan: FanSpeed::parse(args.variant("fan").unwrap_or("auto")),
            };
            // Compressor protection: only applies when starting from off.
            if !self.state.value.power {
                if let Some(off) = self.last_off_ms {
                    let rest = now.saturating_sub(off);
                    if rest < COMPRESSOR_REST_MS {
                        let d = Decision::Deferred {
                            retry_after_ms: (COMPRESSOR_REST_MS - rest) as u32,
                        };
                        return Err(CallError::Policy(d));
                    }
                }
            }
            next
        };

        let previous = self.state.value;
        let outcome = self.transmit(next, now);
        self.guard.record(&req, decision, outcome);
        if outcome == Outcome::Failed {
            return Err(CallError::Transmit);
        }

        if tool.name == POWER_OFF.name {
            self.guard.cancel_lease(&SET_CLIMATE);
            self.restore = None;
        } else if lease_ms.is_some() {
            // Nested temporary runs restore the state from before the first one.
            self.restore.get_or_insert(previous);
        } else {
            // An open-ended setting replaces any temporary run.
            self.guard.cancel_lease(&SET_CLIMATE);
            self.restore = None;
        }
        Ok(self.snapshot(now))
    }

    /// Drive time-based policy. Call regularly from the main loop. Returns a
    /// snapshot when a temporary run ended and the previous state was restored.
    pub fn poll(&mut self, now_ms: u64) -> Option<Snapshot> {
        let id = self.guard.take_expired(now_ms)?;
        if id != SET_CLIMATE.id() {
            return None;
        }
        // Restoring is the safe direction, so it bypasses the rate limit.
        // (power_off cancels the lease, so the unit is still on here and a
        // restore never cold-starts the compressor.)
        let back = self.restore.take().unwrap_or(Command::OFF);
        self.transmit(back, now_ms);
        Some(self.snapshot(now_ms))
    }

    fn transmit(&mut self, cmd: Command, now: u64) -> Outcome {
        let outcome = match self.ir.send(&cmd) {
            Ok(()) => Outcome::Unknown, // IR: emitted, never acknowledged
            Err(IrError) => Outcome::Failed,
        };
        if outcome.may_have_acted() {
            if self.state.value.power && !cmd.power {
                self.last_off_ms = Some(now);
            }
            self.state = Observed {
                value: cmd,
                at_ms: now,
                source: Source::Commanded,
            };
        }
        self.last_outcome = outcome;
        outcome
    }
}

impl Snapshot {
    /// Write the MCP `structuredContent` object for this snapshot.
    pub fn write_json(&self, w: &mut impl Write) -> fmt::Result {
        let c = self.state.value;
        write!(
            w,
            "{{\"power\":{},\"mode\":\"{}\",\"target\":{},\"fan\":\"{}\",\"source\":\"{}\",\"outcome\":\"{}\",\"age_s\":{},\"lease_s\":{}}}",
            c.power,
            c.mode.as_str(),
            c.target_c,
            c.fan.as_str(),
            self.state.source.as_str(),
            self.last_outcome.as_str(),
            self.state.age_ms(self.now_ms) / 1000,
            self.lease_remaining_ms.unwrap_or(0) / 1000,
        )
    }
}

/// Write the device's `tools/list` result.
pub fn write_tools_list(w: &mut impl Write) -> fmt::Result {
    json::tools_list_result(w, TOOLS, 24 * 3600 * 1000)
}
