//! The thread that owns the device. Hardware can block, and leases have to
//! end on time also when no request arrives.

use std::sync::mpsc::{self, RecvTimeoutError};
use std::thread;
use std::time::{Duration, Instant};

use mcp_device::device::{CallError, CallMeta, Device};
use mcp_device::validate::ArgValue;
use mcp_device::{Outcome, Tool};
use rmcp::model::JsonObject;
use serde_json::Value;
use tokio::sync::oneshot;

const POLL: Duration = Duration::from_millis(10);

/// What the device answered, with the JSON it wrote.
pub type Reply = Result<(Outcome, String), CallError>;

/// The device is gone.
#[derive(Debug)]
pub enum Lost {
    /// The call never reached it.
    BeforeCall,
    /// It may have acted.
    DuringCall,
}

struct Call {
    tool: &'static str,
    arguments: JsonObject,
    meta: CallMeta,
    reply: oneshot::Sender<Reply>,
}

pub struct Worker {
    calls: mpsc::Sender<Call>,
    pub tools: &'static [Tool],
    pub info: (&'static str, &'static str),
}

impl Worker {
    pub fn start<D: Device>(build: impl FnOnce() -> D + Send + 'static) -> Self {
        let (calls, inbox) = mpsc::channel();
        let (ready, started) = mpsc::channel();
        thread::spawn(move || {
            let device = build();
            // If nobody is waiting, the inbox is closed as well.
            let _ = ready.send((device.tools(), device.info()));
            run(device, &inbox);
        });
        let (tools, info) = started.recv().expect("the device starts");
        Self { calls, tools, info }
    }

    /// Run a tool. The device sets the time in `meta`. A call that has been
    /// sent runs to its end, also if this future is dropped.
    pub async fn call(
        &self,
        tool: &'static str,
        arguments: JsonObject,
        meta: CallMeta,
    ) -> Result<Reply, Lost> {
        let (reply, answer) = oneshot::channel();
        self.calls
            .send(Call {
                tool,
                arguments,
                meta,
                reply,
            })
            .map_err(|_| Lost::BeforeCall)?;
        answer.await.map_err(|_| Lost::DuringCall)
    }
}

fn run<D: Device>(mut device: D, inbox: &mpsc::Receiver<Call>) {
    let start = Instant::now();
    let now_ms = || start.elapsed().as_millis() as u64;
    loop {
        let mut event = String::new();
        while let Some(name) = device.poll(now_ms(), &mut event) {
            eprintln!("[event] {name} {event}");
            event.clear();
        }
        let call = match inbox.recv_timeout(POLL) {
            Ok(call) => call,
            Err(RecvTimeoutError::Timeout) => continue,
            Err(RecvTimeoutError::Disconnected) => return,
        };
        let mut arguments = call.arguments.iter().map(|(k, v)| (k.as_str(), arg(v)));
        let meta = CallMeta {
            now_ms: now_ms(),
            ..call.meta
        };
        let mut text = String::new();
        let result = device.call(call.tool, &mut arguments, meta, &mut text);
        // The client may have gone away. The device has still acted.
        let _ = call.reply.send(result.map(|outcome| (outcome, text)));
    }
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
