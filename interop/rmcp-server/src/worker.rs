//! The thread that owns the device. Hardware can block, and leases have to
//! end also when no request arrives.

use std::io::Write;
use std::sync::mpsc::{self, RecvTimeoutError};
use std::thread;
use std::time::{Duration, Instant};

use mcp_device::device::{CallError, CallMeta, Device};
use mcp_device::validate::ArgValue;
use mcp_device::{Outcome, Tool};
use rmcp::model::JsonObject;
use serde_json::Value;
use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;

const POLL: Duration = Duration::from_millis(10);
const LOG_LINES: usize = 64;

/// The outcome with the state the device described.
pub type Reply = Result<(Outcome, JsonObject), CallError>;

struct Call {
    tool: &'static str,
    arguments: JsonObject,
    meta: CallMeta,
    cancelled: CancellationToken,
    reply: oneshot::Sender<Reply>,
}

pub struct Worker {
    calls: mpsc::Sender<Call>,
    pub tools: &'static [Tool],
    pub info: (&'static str, &'static str),
}

/// Resolves when the device's thread has ended, also after a panic.
pub struct Ended(oneshot::Receiver<()>);

impl Ended {
    pub async fn wait(&mut self) {
        // Nothing is ever sent. The thread drops its end.
        let _ = (&mut self.0).await;
    }
}

impl Worker {
    pub fn start<D: Device>(build: impl FnOnce() -> D + Send + 'static) -> (Self, Ended) {
        let (calls, inbox) = mpsc::channel();
        let (ready, started) = mpsc::channel();
        let (running, ended) = oneshot::channel::<()>();
        thread::spawn(move || {
            let _running = running;
            let device = build();
            // If nobody is waiting, the inbox is closed as well.
            let _ = ready.send((device.tools(), device.info()));
            run(device, &inbox);
        });
        let (tools, info) = started.recv().expect("the device starts");
        (Self { calls, tools, info }, Ended(ended))
    }

    /// Run a tool. The device's thread sets the time in `meta`. A call that is
    /// cancelled before the device starts on it does nothing. After that it
    /// runs to its end, also if this future is dropped.
    pub async fn call(
        &self,
        tool: &'static str,
        arguments: JsonObject,
        meta: CallMeta,
        cancelled: CancellationToken,
    ) -> Reply {
        let (reply, answer) = oneshot::channel();
        let call = Call {
            tool,
            arguments,
            meta,
            cancelled,
            reply,
        };
        // The device is gone, so it certainly didn't act.
        self.calls.send(call).map_err(|_| CallError::Transmit)?;
        // It died with the call in its hands and may have acted.
        answer.await.unwrap_or(Err(CallError::UnknownDelivery))
    }
}

fn run<D: Device>(mut device: D, inbox: &mpsc::Receiver<Call>) {
    let start = Instant::now();
    let now_ms = || start.elapsed().as_millis() as u64;
    let log = logger();
    loop {
        let mut event = String::new();
        while let Some(name) = device.poll(now_ms(), &mut event) {
            let _ = log.try_send(format!("[event] {name} {event}"));
            event.clear();
        }
        let call = match inbox.recv_timeout(POLL) {
            Ok(call) => call,
            Err(RecvTimeoutError::Timeout) => continue,
            Err(RecvTimeoutError::Disconnected) => return,
        };
        if call.cancelled.is_cancelled() {
            let _ = call.reply.send(Err(CallError::Transmit));
            continue;
        }
        let mut arguments = call.arguments.iter().map(|(k, v)| (k.as_str(), arg(v)));
        let meta = CallMeta {
            now_ms: now_ms(),
            ..call.meta
        };
        let mut text = String::new();
        let result = device
            .call(call.tool, &mut arguments, meta, &mut text)
            .and_then(|outcome| match serde_json::from_str(&text) {
                Ok(state) => Ok((outcome, state)),
                // It has acted, but there is no state to vouch for.
                Err(_) => Err(CallError::UnknownDelivery),
            });
        // The client may have gone away. The device has still acted.
        let _ = call.reply.send(result);
    }
}

/// Writes to stderr from a thread of its own. The client owns the other end,
/// and can stop reading or close it. That must not hold up the device, so
/// lines that don't fit are lost.
fn logger() -> mpsc::SyncSender<String> {
    let (log, lines) = mpsc::sync_channel::<String>(LOG_LINES);
    thread::spawn(move || {
        for line in lines {
            let _ = writeln!(std::io::stderr(), "{line}");
        }
    });
    log
}

fn arg(value: &Value) -> ArgValue<'_> {
    match value {
        Value::Bool(b) => ArgValue::Bool(*b),
        Value::Number(n) => match n.as_i64() {
            Some(i) => ArgValue::Int(i),
            None => ArgValue::Number(n.as_f64().unwrap_or(f64::NAN)),
        },
        Value::String(s) => ArgValue::Str(s),
        // The device refuses null for every parameter, as it must these.
        Value::Null | Value::Array(_) | Value::Object(_) => ArgValue::Null,
    }
}
