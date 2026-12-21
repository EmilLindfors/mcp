//! The policy guard that runs on the device in front of every actuation.
//!
//! Sans-IO: the caller supplies a monotonic clock reading in milliseconds.
//! Fixed capacity, no allocation.
//!
//! Order of checks for a call:
//! 1. an idempotency key seen before replays the recorded outcome;
//! 2. hazardous tools need confirmation;
//! 3. the lease request is checked against the tool's [`LeaseSpec`];
//! 4. the tool's minimum interval is enforced.
//!
//! After acting, the device calls [`Guard::record`], and polls
//! [`Guard::take_expired`] from its main loop to revert expired leases. Expiry
//! is the device's job, so a crashed gateway or a lost connection can't leave
//! a heater running.

use crate::desc::Tool;
use crate::outcome::Outcome;

/// Parameters of one admission check.
#[derive(Debug, Clone, Copy)]
pub struct Request<'t> {
    /// The tool being called.
    pub tool: &'t Tool,
    /// Device monotonic time in ms.
    pub now_ms: u64,
    /// Caller-supplied idempotency key (hash it with [`crate::fnv1a64`]).
    pub idempotency_key: Option<u64>,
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
    /// Requested lease is zero or longer than the tool allows.
    LeaseTooLong {
        /// The maximum the tool allows.
        max_ms: u32,
    },
    /// A lease was requested for a tool that has no lease policy.
    LeaseNotSupported,
    /// The idempotency key was already used for a different tool.
    KeyReused,
}

#[derive(Debug, Clone, Copy)]
struct IdemEntry {
    key: u64,
    tool: u16,
    outcome: Outcome,
}

#[derive(Debug, Clone, Copy)]
struct ToolState {
    tool: u16,
    last_applied_ms: Option<u64>,
    lease_until: Option<u64>,
}

/// Device-side policy state. `IDEM` bounds remembered idempotency keys
/// (oldest evicted first); `TOOLS` bounds tools with interval or lease state.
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
            if let Some(e) = self.idem.iter().flatten().find(|e| e.key == key) {
                return if e.tool == id {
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
            (Some(spec), Some(ms)) if ms == 0 || ms > spec.max_ms => {
                return Decision::LeaseTooLong {
                    max_ms: spec.max_ms,
                };
            }
            (Some(_), Some(ms)) => Some(req.now_ms + ms as u64),
            (Some(spec), None) => match (spec.default_ms, spec.required) {
                (Some(ms), _) => Some(req.now_ms + ms as u64),
                (None, true) => return Decision::LeaseRequired,
                (None, false) => None,
            },
        };
        if req.tool.min_interval_ms > 0 {
            if let Some(last) = self.state(id).and_then(|s| s.last_applied_ms) {
                let elapsed = req.now_ms.saturating_sub(last);
                let min = req.tool.min_interval_ms as u64;
                if elapsed < min {
                    return Decision::Deferred {
                        retry_after_ms: (min - elapsed) as u32,
                    };
                }
            }
        }
        Decision::Proceed { lease_until }
    }

    /// Record what happened after acting on a `Proceed` decision. Returns
    /// `false` if the tool table is full (interval and lease not tracked).
    pub fn record(&mut self, req: &Request<'_>, decision: Decision, outcome: Outcome) -> bool {
        if let Some(key) = req.idempotency_key {
            self.idem[self.next_idem] = Some(IdemEntry {
                key,
                tool: req.tool.id(),
                outcome,
            });
            self.next_idem = (self.next_idem + 1) % IDEM.max(1);
        }
        if !outcome.may_have_acted() {
            return true;
        }
        let lease_until = match decision {
            Decision::Proceed { lease_until } => lease_until,
            _ => None,
        };
        match self.state_mut(req.tool.id()) {
            Some(s) => {
                s.last_applied_ms = Some(req.now_ms);
                s.lease_until = lease_until;
                true
            }
            None => false,
        }
    }

    /// Pop one tool whose lease has expired at `now_ms`. Call until `None`
    /// and revert each returned tool's effect.
    pub fn take_expired(&mut self, now_ms: u64) -> Option<u16> {
        for s in self.tools.iter_mut().flatten() {
            if matches!(s.lease_until, Some(t) if t <= now_ms) {
                s.lease_until = None;
                return Some(s.tool);
            }
        }
        None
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

    fn state_mut(&mut self, id: u16) -> Option<&mut ToolState> {
        let pos = match self
            .tools
            .iter()
            .position(|s| matches!(s, Some(s) if s.tool == id))
        {
            Some(p) => p,
            None => {
                let free = self.tools.iter().position(Option::is_none)?;
                self.tools[free] = Some(ToolState {
                    tool: id,
                    last_applied_ms: None,
                    lease_until: None,
                });
                free
            }
        };
        self.tools[pos].as_mut()
    }
}
