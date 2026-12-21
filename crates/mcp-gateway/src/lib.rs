//! # mcp-gateway
//!
//! Presents a device on a serial link as an [`mcp_device::Device`], so
//! [`mcp_host`] can serve it to MCP clients. The device speaks the
//! [`mcp_serial`] binary binding; the gateway:
//!
//! - checks the device's tool-table digest against the description it was
//!   built with, and refuses to start on a mismatch (firmware drift);
//! - forwards calls, including idempotency keys, dry-run and a person's
//!   confirmation (which [`mcp_host`] obtained through `input_required`);
//! - reports an actuating call without a conclusive reply as outcome `unknown`
//!   (the device may have acted), never as success or a plain failure;
//! - queues device events for the host's poll loop.

use std::collections::{HashMap, VecDeque};
use std::fmt;
use std::io::{self, Read, Write};
use std::time::{Duration, Instant};

use dcp_wire::cobs::Deframer;
use mcp_device::Outcome;
use mcp_device::desc::{Tool, table_digest};
use mcp_device::device::{CallError, CallMeta, Device};
use mcp_device::guard::Decision;
use mcp_device::validate::{ArgValue, Reject};
use mcp_serial::host::{self, Incoming};

/// Why the gateway couldn't attach to the device.
#[derive(Debug)]
pub enum GatewayError {
    /// I/O error on the port.
    Io(io::Error),
    /// No answer to `server/discover`.
    NoAnswer,
    /// The device runs firmware built from a different tool description.
    Drift {
        /// Digest the device reported.
        device: u64,
        /// Digest of the description this gateway was built with.
        expected: u64,
    },
}

impl fmt::Display for GatewayError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            GatewayError::Io(e) => write!(f, "serial I/O: {e}"),
            GatewayError::NoAnswer => f.write_str("the device did not answer server/discover"),
            GatewayError::Drift { device, expected } => write!(
                f,
                "tool description mismatch: device {device:016x}, gateway {expected:016x}; rebuild one of them"
            ),
        }
    }
}

impl std::error::Error for GatewayError {}

impl From<io::Error> for GatewayError {
    fn from(e: io::Error) -> Self {
        GatewayError::Io(e)
    }
}

/// A device reached over a byte stream with a read timeout.
pub struct SerialDevice<P> {
    port: P,
    tools: &'static [Tool],
    name: &'static str,
    version: &'static str,
    rx: Deframer<4096>,
    seq: u16,
    timeout: Duration,
    events: VecDeque<(&'static str, String)>,
    interned: HashMap<String, &'static str>,
}

impl<P: Read + Write> SerialDevice<P> {
    /// Attach: send `server/discover` and check the tool-table digest.
    pub fn connect(
        port: P,
        tools: &'static [Tool],
        timeout: Duration,
    ) -> Result<Self, GatewayError> {
        let mut d = SerialDevice {
            port,
            tools,
            name: "device",
            version: "?",
            rx: Deframer::new(),
            seq: 0,
            timeout,
            events: VecDeque::new(),
            interned: HashMap::new(),
        };
        let seq = d.next_seq();
        d.port.write_all(&host::discover(seq))?;
        d.port.flush()?;
        match d.wait(seq)? {
            Some(Incoming::Discover {
                name,
                version,
                digest,
                ..
            }) => {
                let expected = table_digest(tools);
                if digest != expected {
                    return Err(GatewayError::Drift {
                        device: digest,
                        expected,
                    });
                }
                d.name = Box::leak(name.into_boxed_str());
                d.version = Box::leak(version.into_boxed_str());
                Ok(d)
            }
            _ => Err(GatewayError::NoAnswer),
        }
    }

    fn next_seq(&mut self) -> u16 {
        self.seq = self.seq.wrapping_add(1).max(1);
        self.seq
    }

    fn intern(&mut self, name: String) -> &'static str {
        if let Some(s) = self.interned.get(&name) {
            return s;
        }
        let s: &'static str = Box::leak(name.clone().into_boxed_str());
        self.interned.insert(name, s);
        s
    }

    /// Read frames until the answer to `seq` arrives or the timeout passes.
    /// Events met on the way are queued.
    fn wait(&mut self, seq: u16) -> io::Result<Option<Incoming>> {
        let deadline = Instant::now() + self.timeout;
        let mut buf = [0u8; 256];
        while Instant::now() < deadline {
            let n = match self.port.read(&mut buf) {
                Ok(n) => n,
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock
                    ) =>
                {
                    0
                }
                Err(e) => return Err(e),
            };
            for msg in self.feed(&buf[..n]) {
                match msg {
                    Incoming::Event { name, json } => {
                        let name = self.intern(name);
                        self.events.push_back((name, json));
                    }
                    Incoming::Reply { seq: s, .. }
                    | Incoming::Error { seq: s, .. }
                    | Incoming::Discover { seq: s, .. }
                        if s == seq =>
                    {
                        return Ok(Some(msg));
                    }
                    _ => {} // a late answer to an earlier, timed-out request
                }
            }
            if n == 0 {
                std::thread::sleep(Duration::from_millis(2));
            }
        }
        Ok(None)
    }

    fn feed(&mut self, bytes: &[u8]) -> Vec<Incoming> {
        let mut out = vec![];
        for &b in bytes {
            if let Some(Ok(f)) = self.rx.push(b) {
                if let Ok(m) = host::decode(f) {
                    out.push(m);
                }
            }
        }
        out
    }

    fn rebuild_error(
        tool: &Tool,
        code: &str,
        param: Option<&str>,
        retry_ms: Option<u32>,
    ) -> CallError {
        let p: &'static str = param
            .and_then(|p| tool.param(p).map(|(_, d)| d.name))
            .unwrap_or("?");
        match code {
            "unknown_tool" => CallError::UnknownTool,
            "unknown_param" => CallError::Invalid(Reject::UnknownParam),
            "duplicate" => CallError::Invalid(Reject::Duplicate(p)),
            "missing" => CallError::Invalid(Reject::Missing(p)),
            "type" => CallError::Invalid(Reject::Type(p)),
            "not_finite" => CallError::Invalid(Reject::NotFinite(p)),
            "not_integral" => CallError::Invalid(Reject::NotIntegral(p)),
            "range" => CallError::Invalid(Reject::Range(p)),
            "unknown_variant" => CallError::Invalid(Reject::UnknownVariant(p)),
            "conflict" => CallError::Invalid(Reject::Conflict(p)),
            "deferred" => CallError::Policy(Decision::Deferred {
                retry_after_ms: retry_ms.unwrap_or(0),
            }),
            "needs_confirmation" => CallError::Policy(Decision::NeedsConfirmation),
            "lease_too_long" => CallError::Policy(Decision::LeaseTooLong {
                max_ms: tool.lease.map_or(0, |l| l.max_ms),
            }),
            "lease_required" => CallError::Policy(Decision::LeaseRequired),
            "lease_not_supported" => CallError::Policy(Decision::LeaseNotSupported),
            "idempotency_key_reused" => CallError::Policy(Decision::KeyReused),
            "policy_capacity" => CallError::Policy(Decision::Capacity),
            "dry_run_unsupported" => CallError::DryRunUnsupported,
            _ => CallError::Transmit,
        }
    }
}

fn outcome(s: &str) -> Outcome {
    match s {
        "verified" => Outcome::Verified,
        "applied" => Outcome::Applied,
        "mismatch" => Outcome::Mismatch,
        "failed" => Outcome::Failed,
        _ => Outcome::Unknown,
    }
}

impl<P: Read + Write> Device for SerialDevice<P> {
    fn tools(&self) -> &'static [Tool] {
        self.tools
    }

    fn info(&self) -> (&'static str, &'static str) {
        (self.name, self.version)
    }

    fn call<'a>(
        &mut self,
        tool: &str,
        args: &mut dyn Iterator<Item = (&'a str, ArgValue<'a>)>,
        meta: CallMeta,
        out: &mut dyn fmt::Write,
    ) -> Result<Outcome, CallError> {
        let t = *self
            .tools
            .iter()
            .find(|t| t.name == tool)
            .ok_or(CallError::UnknownTool)?;
        let seq = self.next_seq();
        let wire = host::call(seq, &t, args, &meta).map_err(|e| match e {
            host::CodecError::ReservedArgument => CallError::Invalid(Reject::UnknownParam),
            _ => CallError::Transmit,
        })?;
        let reply = match self.port.write_all(&wire).and_then(|()| self.port.flush()) {
            Ok(()) => self
                .wait(seq)
                .map_err(|_| "read_failed")
                .and_then(|reply| reply.ok_or("timeout")),
            Err(_) => Err("send_failed"),
        };
        let reason = match reply {
            Ok(Incoming::Reply {
                outcome: o, json, ..
            }) => {
                let _ = out.write_str(&json);
                return Ok(outcome(&o));
            }
            Ok(Incoming::Error {
                code,
                param,
                retry_ms,
                ..
            }) => {
                return Err(Self::rebuild_error(&t, &code, param.as_deref(), retry_ms));
            }
            Ok(_) => "unexpected_reply",
            Err(reason) => reason,
        };
        if t.safety.read_only() || meta.dry_run {
            return Err(CallError::Transmit);
        }

        // Even a write or flush error can arrive after the device saw the call.
        let _ = write!(
            out,
            "{{\"timeout\":{},\"reason\":\"{reason}\",\"note\":\"No conclusive reply from the device. \
             The command may or may not have been applied. Read the state before trying again, \
             and reuse the same idempotency key if you retry.\"}}",
            reason == "timeout",
        );
        Ok(Outcome::Unknown)
    }

    fn poll(&mut self, _now_ms: u64, out: &mut dyn fmt::Write) -> Option<&'static str> {
        if self.events.is_empty() {
            let mut buf = [0u8; 256];
            if let Ok(n) = self.port.read(&mut buf) {
                for msg in self.feed(&buf[..n]) {
                    if let Incoming::Event { name, json } = msg {
                        let name = self.intern(name);
                        self.events.push_back((name, json));
                    }
                }
            }
        }
        let (name, json) = self.events.pop_front()?;
        let _ = out.write_str(&json);
        Some(name)
    }
}
