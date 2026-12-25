//! The interface between a device and whatever serves it (an MCP host over
//! stdio or HTTP, or a binary binding on a serial link).
//!
//! Object-safe and allocation-free: arguments arrive as an iterator of
//! [`ArgValue`]s and results are written as JSON into a `core::fmt::Write`.

use core::fmt;

use crate::desc::{Event, Tool};
use crate::guard::Decision;
use crate::outcome::Outcome;
use crate::validate::{ArgValue, Reject};

/// Per-call context supplied by the transport (from MCP `_meta`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CallMeta {
    /// Device monotonic time in ms.
    pub now_ms: u64,
    /// Idempotency key (hash strings with [`crate::fnv1a64`]).
    pub idempotency_key: Option<u64>,
    /// A human confirmed this specific call.
    pub confirmed: bool,
    /// Predict the result without acting.
    pub dry_run: bool,
}

/// A call without a successful tool result. Maps to an MCP tool error (`isError: true`),
/// except `NeedsConfirmation`, which a host turns into an `input_required`
/// result when the client can ask a human.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CallError {
    /// No such tool.
    UnknownTool,
    /// Arguments failed validation.
    Invalid(Reject),
    /// A policy check declined the call.
    Policy(Decision),
    /// The tool does not support dry-run.
    DryRunUnsupported,
    /// The driver failed without emitting an action.
    Transmit,
    /// The transport could not confirm what happened. The device may have acted.
    UnknownDelivery,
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
            CallError::Policy(Decision::Capacity) => "policy_capacity",
            CallError::Policy(_) => "policy",
            CallError::DryRunUnsupported => "dry_run_unsupported",
            CallError::Transmit => "transmit_failed",
            CallError::UnknownDelivery => "delivery_unknown",
        }
    }

    /// The outcome to report for this error.
    pub fn outcome(&self) -> Outcome {
        match *self {
            CallError::Policy(Decision::Deferred { retry_after_ms }) => {
                Outcome::Deferred { retry_after_ms }
            }
            CallError::Invalid(r) => Outcome::Rejected(r),
            CallError::Transmit => Outcome::Failed,
            CallError::UnknownDelivery => Outcome::Unknown,
            _ => Outcome::Rejected(Reject::UnknownParam),
        }
    }
}

/// A device that can be served over MCP.
pub trait Device {
    /// The device's tools, in stable order.
    fn tools(&self) -> &'static [Tool];

    /// The events that clients can wait for, in stable order. The device may
    /// report others, which are only logged.
    fn events(&self) -> &'static [Event] {
        &[]
    }

    /// Short name and version for `serverInfo`.
    fn info(&self) -> (&'static str, &'static str);

    /// Run a tool. On success, write the `structuredContent` JSON object to
    /// `out` and return the outcome.
    fn call<'a>(
        &mut self,
        tool: &str,
        args: &mut dyn Iterator<Item = (&'a str, ArgValue<'a>)>,
        meta: CallMeta,
        out: &mut dyn fmt::Write,
    ) -> Result<Outcome, CallError>;

    /// The picture that belongs to the result of the latest call, as a whole JPEG
    /// file. It has to stay the same until the next call.
    fn jpeg(&self) -> Option<&[u8]> {
        None
    }

    /// An older picture to compare that one with. Only if there is a [`jpeg`](Self::jpeg).
    fn previous_jpeg(&self) -> Option<&[u8]> {
        None
    }

    /// Drive time-based behaviour (leases, effects, verification). When
    /// something noteworthy happens, write a JSON object describing it to
    /// `out` and return the event name.
    fn poll(&mut self, now_ms: u64, out: &mut dyn fmt::Write) -> Option<&'static str>;
}
