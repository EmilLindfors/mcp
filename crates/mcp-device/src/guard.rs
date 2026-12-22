//! The policy guard that runs on the device in front of every actuation.
//!
//! Sans-IO: the caller supplies a monotonic clock reading in milliseconds.
//! Fixed capacity, no allocation.
//!
//! Order of checks for a call:
//! 1. an idempotency key seen before replays the recorded outcome (a call
//!    that failed without emitting anything is not recorded, so its key can
//!    be used to try again);
//! 2. hazardous tools need confirmation;
//! 3. the lease request is checked against the tool's [`LeaseSpec`](crate::LeaseSpec);
//! 4. the tool's minimum interval is enforced.
//!
//! After acting, the device calls [`Guard::record`], and polls
//! [`Guard::take_expired`] from its main loop to revert expired leases. Expiry
//! is the device's job, so a crashed gateway or a lost connection can't leave
//! a heater running.

use crate::desc::Tool;
use crate::outcome::Outcome;

/// How long a device waits before it retries a write that must still happen,
/// such as reverting an expired lease.
pub const REVERT_RETRY_MS: u64 = 5_000;

/// Parameters of one admission check.
#[derive(Debug, Clone, Copy)]
pub struct Request<'t> {
    /// The tool being called.
    pub tool: &'t Tool,
    /// Device monotonic time in ms.
    pub now_ms: u64,
    /// Caller-supplied idempotency key (hash it with [`crate::fnv1a64`]).
    pub idempotency_key: Option<u64>,
    /// [`Args::digest`](crate::validate::Args::digest) of the call, to tell a
    /// retry from a key reused for something else.
    pub args_digest: u64,
    /// Requested lease, in ms.
    pub lease_ms: Option<u32>,
    /// Whether a human confirmed this call (for hazardous tools).
    pub confirmed: bool,
}

/// The guard's verdict.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    /// Act now. If `lease_until` is set, the device must revert at that time.
    Proceed {
        /// Monotonic deadline of the lease, if any.
        lease_until: Option<u64>,
    },
    /// Same idempotency key as an earlier call: return this, do not act.
    Replay(Outcome),
    /// Too soon after the previous actuation.
    Deferred {
        /// Milliseconds until the call would be admitted.
        retry_after_ms: u32,
    },
    /// Hazardous tool without confirmation: ask the human (MCP `input_required`).
    NeedsConfirmation,
    /// A lease is required but none was requested and there is no default.
    LeaseRequired,
    /// Lease is zero, exceeds the tool limit or overflows the clock.
    LeaseTooLong {
        /// The maximum the tool allows.
        max_ms: u32,
    },
    /// A lease was requested for a tool that has no lease policy.
    LeaseNotSupported,
    /// The idempotency key was already used for another tool or other arguments.
    KeyReused,
    /// No slot for the requested policy. Do not act without tracking it.
    Capacity,
}

#[derive(Debug, Clone, Copy)]
struct IdemEntry {
    key: u64,
    tool: u16,
    args_digest: u64,
    outcome: Outcome,
}

#[derive(Debug, Clone, Copy)]
struct ToolState {
    tool: u16,
    last_applied_ms: u64,
    lease_until: Option<u64>,
}

/// Device-side policy state. `IDEM` bounds remembered idempotency keys
/// (oldest evicted first). Set `TOOLS` to the number of descriptors with
/// an interval or lease. Slots belong to those tools for the guard's lifetime.
/// Finish each admission with `record` before admitting another action.
#[derive(Debug)]
pub struct Guard<const IDEM: usize, const TOOLS: usize> {
    idem: [Option<IdemEntry>; IDEM],
    next_idem: usize,
    tools: [Option<ToolState>; TOOLS],
}

impl<const IDEM: usize, const TOOLS: usize> Default for Guard<IDEM, TOOLS> {
    fn default() -> Self {
        Self::new()
    }
}

impl<const IDEM: usize, const TOOLS: usize> Guard<IDEM, TOOLS> {
    /// Empty guard.
    pub const fn new() -> Self {
        Guard {
            idem: [None; IDEM],
            next_idem: 0,
            tools: [None; TOOLS],
        }
    }

    /// Decide whether a call may act.
    pub fn admit(&self, req: &Request<'_>) -> Decision {
        let id = req.tool.id();
        if let Some(key) = req.idempotency_key {
            if IDEM == 0 {
                return Decision::Capacity;
            }
            if let Some(e) = self.idem.iter().flatten().find(|e| e.key == key) {
                return if e.tool == id && e.args_digest == req.args_digest {
                    Decision::Replay(e.outcome)
                } else {
                    Decision::KeyReused
                };
            }
        }
        if req.tool.safety.requires_confirmation() && !req.confirmed {
            return Decision::NeedsConfirmation;
        }
        let lease_until = match (req.tool.lease, req.lease_ms) {
            (None, None) => None,
            (None, Some(_)) => return Decision::LeaseNotSupported,
            (Some(spec), requested) => match requested.or(spec.default_ms) {
                Some(ms) => {
                    let until = req.now_ms.checked_add(u64::from(ms));
                    if ms == 0 || ms > spec.max_ms || until.is_none() {
                        return Decision::LeaseTooLong {
                            max_ms: spec.max_ms,
                        };
                    }
                    until
                }
                None if spec.required => return Decision::LeaseRequired,
                None => None,
            },
        };
        if needs_state(req.tool) {
            if let Some(state) = self.state(id) {
                let elapsed = req.now_ms.saturating_sub(state.last_applied_ms);
                let min = u64::from(req.tool.min_interval_ms);
                if elapsed < min {
                    return Decision::Deferred {
                        retry_after_ms: (min - elapsed) as u32,
                    };
                }
            } else if self.tools.iter().all(Option::is_some) {
                return Decision::Capacity;
            }
        }
        Decision::Proceed { lease_until }
    }

    /// Record a completed action. Returns false for a non-Proceed decision
    /// or if the caller interleaved admissions and exhausted the table.
    pub fn record(&mut self, req: &Request<'_>, decision: Decision, outcome: Outcome) -> bool {
        let Decision::Proceed { lease_until } = decision else {
            return false;
        };
        let id = req.tool.id();
        if let Some(key) = req.idempotency_key.filter(|_| outcome.may_have_acted()) {
            let Some(slot) = self.idem.get_mut(self.next_idem) else {
                return false;
            };
            *slot = Some(IdemEntry {
                key,
                tool: id,
                args_digest: req.args_digest,
                outcome,
            });
            self.next_idem = (self.next_idem + 1) % IDEM.max(1);
        }
        if outcome.may_have_acted() && needs_state(req.tool) {
            // Slots are never freed, so the first vacancy follows all occupied slots.
            let Some(slot) = self
                .tools
                .iter_mut()
                .find(|s| s.is_none_or(|s| s.tool == id))
            else {
                return false;
            };
            *slot = Some(ToolState {
                tool: id,
                last_applied_ms: req.now_ms,
                lease_until,
            });
        }
        true
    }

    /// Pop one tool whose lease has expired at `now_ms`. Call until `None`
    /// and revert each returned tool's effect. If reverting fails, call
    /// [`Guard::retry_expired`], or the effect outlives its lease.
    pub fn take_expired(&mut self, now_ms: u64) -> Option<u16> {
        for s in self.tools.iter_mut().flatten() {
            if matches!(s.lease_until, Some(t) if t <= now_ms) {
                s.lease_until = None;
                return Some(s.tool);
            }
        }
        None
    }

    /// Report `tool` as expired again after [`REVERT_RETRY_MS`], because the
    /// driver could not revert it now. Until then a new lease or
    /// [`Guard::cancel_lease`] supersedes the retry, as for a running lease.
    pub fn retry_expired(&mut self, tool: &Tool, now_ms: u64) {
        if let Some(s) = self
            .tools
            .iter_mut()
            .flatten()
            .find(|s| s.tool == tool.id())
        {
            s.lease_until = Some(now_ms.saturating_add(REVERT_RETRY_MS));
        }
    }

    /// Cancel a tool's lease (e.g. superseded by an explicit stop).
    pub fn cancel_lease(&mut self, tool: &Tool) {
        if let Some(s) = self
            .tools
            .iter_mut()
            .flatten()
            .find(|s| s.tool == tool.id())
        {
            s.lease_until = None;
        }
    }

    /// Milliseconds left on a tool's lease.
    pub fn lease_remaining(&self, tool: &Tool, now_ms: u64) -> Option<u64> {
        self.state(tool.id())?
            .lease_until
            .map(|t| t.saturating_sub(now_ms))
    }

    fn state(&self, id: u16) -> Option<&ToolState> {
        self.tools.iter().flatten().find(|s| s.tool == id)
    }
}

fn needs_state(tool: &Tool) -> bool {
    tool.min_interval_ms != 0 || tool.lease.is_some()
}
