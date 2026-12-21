//! What actually happened, and how sure the device is about it.

use crate::validate::Reject;

/// The result of an actuation, as the device knows it.
///
/// DCP and most tool APIs report success or failure. Many actuators can't
/// know either: an IR blaster gets no acknowledgement, and a timeout after a
/// send means "may have happened". `Unknown` makes that explicit so callers
/// read back state instead of retrying a non-idempotent action.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    /// Applied, and a reading confirmed the new state.
    Verified,
    /// Applied by the device itself (e.g. it switched its own GPIO), with no
    /// independent confirmation.
    Applied,
    /// The command was emitted but the effect could not be observed.
    Unknown,
    /// The command was emitted, but a reading contradicts the expected effect
    /// (dead channel, unplugged load, external override).
    Mismatch,
    /// Refused before anything was emitted.
    Rejected(Reject),
    /// Not done now; may be retried after the given delay.
    Deferred {
        /// Milliseconds until the call would be admitted.
        retry_after_ms: u32,
    },
    /// Emission failed locally (driver error); nothing was sent.
    Failed,
}

impl Outcome {
    /// Machine-readable name used in results.
    pub const fn as_str(&self) -> &'static str {
        match self {
            Outcome::Verified => "verified",
            Outcome::Applied => "applied",
            Outcome::Unknown => "unknown",
            Outcome::Mismatch => "mismatch",
            Outcome::Rejected(_) => "rejected",
            Outcome::Deferred { .. } => "deferred",
            Outcome::Failed => "failed",
        }
    }

    /// Whether the physical command may have taken effect. Callers must
    /// treat `true` as "state may have changed" for retries and audit.
    pub const fn may_have_acted(&self) -> bool {
        matches!(
            self,
            Outcome::Verified | Outcome::Applied | Outcome::Unknown | Outcome::Mismatch
        )
    }

    /// Whether the call should be reported to MCP as a tool error.
    pub const fn is_error(&self) -> bool {
        matches!(
            self,
            Outcome::Rejected(_) | Outcome::Failed | Outcome::Mismatch
        )
    }
}

/// Where a reported value comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    /// Read from a sensor.
    Measured,
    /// The last value the device commanded; the actuator may disagree.
    Commanded,
    /// Derived or modelled.
    Estimated,
}

impl Source {
    /// Lower-case name used in JSON.
    pub const fn as_str(self) -> &'static str {
        match self {
            Source::Measured => "measured",
            Source::Commanded => "commanded",
            Source::Estimated => "estimated",
        }
    }
}

/// A value with its provenance and age, so readers can judge staleness.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Observed<T> {
    /// The value.
    pub value: T,
    /// Device monotonic time (ms) when the value was produced.
    pub at_ms: u64,
    /// Provenance.
    pub source: Source,
}

impl<T> Observed<T> {
    /// Age in milliseconds at `now_ms`.
    pub fn age_ms(&self, now_ms: u64) -> u64 {
        now_ms.saturating_sub(self.at_ms)
    }
}
