//! # mcp-gateway
//!
//! Presents a device on a serial link as an [`mcp_device::device::Device`], so
//! [`mcp_rs::host`] can serve it to MCP clients. The device speaks the
//! [`mcp_serial`] binary binding; the gateway:
//!
//! - finds the device's tools and events by their digest among those it was built
//!   with, and refuses to start if there is none (firmware drift);
//! - forwards calls, including idempotency keys, dry-run and a person's
//!   confirmation (which [`mcp_rs::host`] obtained through `input_required`);
//! - reports an actuating call without a conclusive reply as outcome `unknown`
//!   (the device may have acted), never as success or a plain failure;
//! - fetches the picture that goes with a result, in pieces;
//! - waits when a read is deferred, for example while a camera takes a picture;
//! - queues device events for the host's poll loop.

use std::collections::{HashMap, VecDeque};
use std::fmt;
use std::io::{self, Read, Write};
use std::time::{Duration, Instant};

use dcp_wire::cobs::Deframer;
use mcp_device::Outcome;
use mcp_device::desc::{Event, Tool, digest};
use mcp_device::device::{CallError, CallMeta, Device};
use mcp_device::guard::Decision;
use mcp_device::validate::{ArgValue, Reject};
use mcp_serial::host::{self, Incoming};

/// The largest picture that is fetched.
const MAX_PICTURE: usize = 4_000_000;
/// How often a lost piece of a picture is asked for.
const TRIES: u32 = 3;
/// How long to wait for a read that the device defers.
const READ_WITHIN: Duration = Duration::from_secs(10);

/// Why the gateway couldn't attach to the device.
#[derive(Debug)]
pub enum GatewayError {
    /// I/O error on the port.
    Io(io::Error),
    /// No answer to `server/discover`.
    NoAnswer,
    /// The device runs firmware with tools or events that this gateway wasn't built with.
    Drift {
        /// What the device calls itself.
        name: String,
        /// Digest the device reported.
        digest: u64,
    },
}

impl fmt::Display for GatewayError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            GatewayError::Io(e) => write!(f, "serial I/O: {e}"),
            GatewayError::NoAnswer => f.write_str("the device did not answer server/discover"),
            GatewayError::Drift { name, digest } => write!(
                f,
                "this gateway doesn't know the tools and events of {name} ({digest:016x}); build it and the firmware from the same version"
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

/// The tools and events of one kind of device.
pub type Kind = (&'static [Tool], &'static [Event]);

/// A device reached over a byte stream with a read timeout.
pub struct SerialDevice<P> {
    port: P,
    kind: Kind,
    name: &'static str,
    version: &'static str,
    rx: Deframer<4096>,
    seq: u16,
    timeout: Duration,
    events: VecDeque<(&'static str, String)>,
    interned: HashMap<String, &'static str>,
    /// Of the latest call.
    picture: Option<Vec<u8>>,
}

impl<P: Read + Write> SerialDevice<P> {
    /// Attach: send `server/discover` and find the device's digest among those of
    /// `known`.
    pub fn connect(port: P, known: &[Kind], timeout: Duration) -> Result<Self, GatewayError> {
        let mut d = SerialDevice {
            port,
            kind: (&[], &[]),
            name: "device",
            version: "?",
            rx: Deframer::new(),
            seq: 0,
            timeout,
            events: VecDeque::new(),
            interned: HashMap::new(),
            picture: None,
        };
        let seq = d.next_seq();
        d.port.write_all(&host::discover(seq))?;
        d.port.flush()?;
        match d.wait(seq, timeout)? {
            Some(Incoming::Discover {
                name,
                version,
                digest: reported,
                ..
            }) => {
                let known = known
                    .iter()
                    .find(|(tools, events)| digest(tools, events) == reported);
                let Some(kind) = known else {
                    return Err(GatewayError::Drift {
                        name,
                        digest: reported,
                    });
                };
                d.kind = *kind;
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
    fn wait(&mut self, seq: u16, timeout: Duration) -> io::Result<Option<Incoming>> {
        let deadline = Instant::now() + timeout;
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
                    | Incoming::Piece { seq: s, .. }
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

    /// Fetch the picture of the last result. It may take a while, but the device
    /// has it already.
    fn fetch(&mut self, size: usize) -> Option<Vec<u8>> {
        if size > MAX_PICTURE {
            return None;
        }
        let mut picture = Vec::with_capacity(size);
        let mut tries = 0;
        while picture.len() < size {
            let seq = self.next_seq();
            let wire = host::piece(seq, picture.len());
            let _ = self.port.write_all(&wire).and_then(|()| self.port.flush());
            match self.wait(seq, self.timeout) {
                Ok(Some(Incoming::Piece { data, .. })) => {
                    picture.extend(data);
                    tries = 0;
                }
                Ok(None) if tries + 1 < TRIES => tries += 1,
                _ => return None,
            }
        }
        (picture.len() == size).then_some(picture)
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
            "delivery_unknown" => CallError::UnknownDelivery,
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
        self.kind.0
    }

    fn events(&self) -> &'static [Event] {
        self.kind.1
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
            .kind
            .0
            .iter()
            .find(|t| t.name == tool)
            .ok_or(CallError::UnknownTool)?;
        self.picture = None;
        let args: Vec<_> = args.collect();
        let deadline = Instant::now() + READ_WITHIN;
        let answer = loop {
            let seq = self.next_seq();
            let args = args.iter().copied();
            let wire = host::call(seq, &t, args, &meta).map_err(|e| match e {
                host::CodecError::ReservedArgument => CallError::Invalid(Reject::UnknownParam),
                _ => CallError::Transmit,
            })?;
            // A write or flush error can arrive after the device saw the call.
            // Look for its reply within the same deadline used on a healthy port.
            let _ = self.port.write_all(&wire).and_then(|()| self.port.flush());
            let answer = self.wait(seq, self.timeout);
            match &answer {
                Ok(Some(Incoming::Error {
                    code,
                    retry_ms: Some(ms),
                    ..
                })) if code == "deferred" && t.safety.read_only() => {
                    let pause = Duration::from_millis(u64::from(*ms));
                    // No answer has this number, but there may be events.
                    if Instant::now() + pause > deadline || self.wait(0, pause).is_err() {
                        break answer;
                    }
                }
                _ => break answer,
            }
        };
        match answer {
            Ok(Some(Incoming::Reply {
                outcome: o,
                json,
                picture,
                ..
            })) => {
                if let Some(size) = picture {
                    self.picture = Some(self.fetch(size).ok_or(CallError::Transmit)?);
                }
                let _ = out.write_str(&json);
                Ok(outcome(&o))
            }
            Ok(Some(Incoming::Error {
                code,
                param,
                retry_ms,
                ..
            })) => Err(Self::rebuild_error(&t, &code, param.as_deref(), retry_ms)),
            _ if t.safety.read_only() || meta.dry_run => Err(CallError::Transmit),
            _ => Err(CallError::UnknownDelivery),
        }
    }

    fn jpeg(&self) -> Option<&[u8]> {
        self.picture.as_deref()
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
