//! Talks to the SDK server in raw JSON-RPC, so that nothing on the client side
//! can hide a mistake.

#[path = "../../../crates/mcp_rs/tests/common/json_host.rs"]
mod json_host;

use std::io::{BufRead, Write};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use device_rmcp_server::STATE_URI;
use heatpump::{HeatPump, IrError, IrSink};
use json_host::JsonHost;
use mcp_device::device::{CallError, CallMeta, Device};
use mcp_device::validate::ArgValue;
use mcp_device::{Outcome, Tool};
use mcp_rs::host::Host;
use rgb_light::RgbLight;
use rgb_light::sim::{SimLed, SimSensor, room};
use serde_json::{Value, json};
use tokio::io::{
    AsyncBufReadExt, AsyncWriteExt, BufReader, DuplexStream, Lines, ReadHalf, WriteHalf, split,
};
use tokio::task::JoinHandle;
use tokio::time::{sleep, timeout};

const EXT: &str = "no.lindfors/device";

type Ended = Result<(), Box<dyn std::error::Error + Send + Sync>>;

struct Client {
    input: WriteHalf<DuplexStream>,
    output: Lines<BufReader<ReadHalf<DuplexStream>>>,
    server: JoinHandle<Ended>,
}

impl Client {
    fn connect<D: Device + 'static>(build: impl FnOnce() -> D + Send + 'static) -> Self {
        let (ours, theirs) = tokio::io::duplex(1 << 16);
        let server = tokio::spawn(device_rmcp_server::serve(build, split(theirs)));
        let (output, input) = split(ours);
        Self {
            input,
            output: BufReader::new(output).lines(),
            server,
        }
    }

    /// Close the connection and wait for the server.
    async fn ended(mut self) -> Ended {
        let _ = self.input.shutdown().await;
        let limit = Duration::from_secs(10);
        timeout(limit, self.server).await.expect("an end").unwrap()
    }

    async fn send(&mut self, message: &Value) {
        let line = format!("{message}\n");
        self.input.write_all(line.as_bytes()).await.unwrap();
    }

    async fn reply(&mut self) -> Value {
        let line = timeout(Duration::from_secs(5), self.output.next_line()).await;
        serde_json::from_str(&line.expect("a reply in time").unwrap().unwrap()).unwrap()
    }

    async fn request(&mut self, message: &Value) -> Value {
        self.send(message).await;
        self.reply().await
    }
}

fn meta(elicitation: Value) -> Value {
    json!({
        "io.modelcontextprotocol/protocolVersion": "2026-07-28",
        "io.modelcontextprotocol/clientInfo": {"name": "test", "version": "1"},
        "io.modelcontextprotocol/clientCapabilities": elicitation,
    })
}

fn can_ask() -> Value {
    meta(json!({"elicitation": {}}))
}

fn request(method: &str, meta: &Value, params: Value) -> Value {
    let mut params = params;
    if !meta.is_null() {
        params["_meta"] = meta.clone();
    }
    json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params})
}

fn call(tool: &str, arguments: Value, meta: &Value, controls: Value) -> Value {
    let mut request = request(
        "tools/call",
        meta,
        json!({"name": tool, "arguments": arguments}),
    );
    if !controls.is_null() {
        request["params"]["_meta"][EXT] = controls;
    }
    request
}

fn light() -> RgbLight<SimLed, SimSensor> {
    let (_, led, sensor) = room();
    let mut light = RgbLight::new(led, sensor);
    light.calibrate(&mut || {}).expect("calibration");
    light
}

struct Ir;

impl IrSink for Ir {
    fn send(&mut self, _: &heatpump::Command) -> Result<(), IrError> {
        Ok(())
    }
}

/// The same device behind this server and behind the hand-written host.
struct Both<D> {
    sdk: Client,
    host: Host<D>,
    start: Instant,
}

impl<D: Device> Both<D> {
    fn new(build: fn() -> D) -> Self
    where
        D: 'static,
    {
        Self {
            sdk: Client::connect(build),
            host: Host::new(build()),
            start: Instant::now(),
        }
    }

    fn now(&self) -> u64 {
        self.start.elapsed().as_millis() as u64
    }

    async fn wait(&mut self, time: Duration) {
        let end = Instant::now() + time;
        while Instant::now() < end {
            while self.host.poll(self.now()).is_some() {}
            sleep(Duration::from_millis(5)).await;
        }
    }

    /// Send the same to both and return the replies, which must mean the same.
    async fn send(&mut self, message: &Value) -> [Value; 2] {
        let now = self.now();
        while self.host.poll(now).is_some() {}
        let host = self.host.handle(message, now).expect("a reply");
        let sdk = self.sdk.request(message).await;
        assert_eq!(comparable(&sdk), comparable(&host), "{message}");
        [sdk, host]
    }

    async fn call(&mut self, tool: &str, arguments: Value, meta: &Value, controls: Value) -> Value {
        let [sdk, _] = self.send(&call(tool, arguments, meta, controls)).await;
        sdk
    }

    /// Ask for the action, then retry with `answer` and each server's own state.
    async fn answer(&mut self, message: &Value, answer: Value) -> [Value; 2] {
        let asked = self.send(message).await;
        let now = self.now();
        let [sdk, host] = asked.map(|reply| {
            let mut retry = message.clone();
            retry["params"]["requestState"] = reply["result"]["requestState"].clone();
            retry["params"]["inputResponses"] = json!({"confirm": answer});
            retry
        });
        let replies = [
            self.sdk.request(&sdk).await,
            self.host.handle(&host, now).expect("a reply"),
        ];
        assert_eq!(
            comparable(&replies[0]),
            comparable(&replies[1]),
            "{message}"
        );
        [sdk, host]
    }
}

/// Without the wording of errors, the secret in `requestState`, and fields
/// that depend on the exact millisecond.
fn comparable(reply: &Value) -> Value {
    fn strip(value: &mut Value) {
        match value {
            Value::Object(fields) => {
                for (name, value) in fields.iter_mut() {
                    match name.as_str() {
                        "requestState" | "measured_age_s" | "retryAfterMs" | "retry_after_ms" => {
                            *value = "present".into();
                        }
                        "lease_s" if *value != 0 => *value = "running".into(),
                        // The state again, or the text of an error.
                        "text" => match value.as_str().map(serde_json::from_str::<Value>) {
                            Some(Ok(mut state)) => {
                                strip(&mut state);
                                *value = state;
                            }
                            _ => *value = "words".into(),
                        },
                        _ => strip(value),
                    }
                }
            }
            Value::Array(items) => items.iter_mut().for_each(strip),
            _ => {}
        }
    }
    let mut reply = reply.clone();
    if let Some(message) = reply.pointer_mut("/error/message") {
        *message = "words".into();
    }
    strip(&mut reply);
    reply
}

fn initialize() -> Value {
    json!({"jsonrpc": "2.0", "id": 0, "method": "initialize", "params": {
        "protocolVersion": "2025-11-25",
        "capabilities": {"elicitation": {}},
        "clientInfo": {"name": "test", "version": "1"},
    }})
}

/// What both devices answer without anybody being asked.
async fn common<D: Device>(both: &mut Both<D>, meta: &Value, tool: &str, good: Value) {
    for method in ["tools/list", "resources/list"] {
        both.send(&request(method, meta, json!({}))).await;
    }
    for uri in [STATE_URI, "device://local/missing"] {
        both.send(&request("resources/read", meta, json!({"uri": uri})))
            .await;
    }
    both.call("nope", json!({}), meta, Value::Null).await;
    // Nothing below may act, except the last one.
    for controls in [
        json!({"dryrun": true}),
        json!({"dryRun": "true"}),
        json!({"dryRun": null}),
        json!({"idempotencyKey": ""}),
        json!({"idempotencyKey": null}),
        json!({"idempotencyKey": 7}),
        json!({"dryRun": true, "idempotencyKey": "a"}),
        json!([true]),
        json!("dryRun"),
    ] {
        let reply = both.call(tool, good.clone(), meta, controls).await;
        assert_eq!(reply["error"]["code"], -32602, "{reply}");
    }
    let nested = |value: Value| {
        let mut bad = good.clone();
        *bad.as_object_mut().unwrap().values_mut().next().unwrap() = value;
        bad
    };
    for bad in [
        json!({"nope": 1}),
        nested(json!([1])),
        nested(json!({})),
        nested(Value::Null),
    ] {
        let reply = both.call(tool, bad, meta, Value::Null).await;
        assert_eq!(reply["result"]["isError"], true, "{reply}");
    }
    let preview = both
        .call(tool, good.clone(), meta, json!({"dryRun": true}))
        .await;
    assert_eq!(preview["result"]["_meta"][EXT], json!({"dryRun": true}));
    both.call(
        "read_state",
        json!({}),
        meta,
        json!({"idempotencyKey": "r"}),
    )
    .await;

    let key = json!({"idempotencyKey": "k"});
    both.call(tool, good.clone(), meta, key.clone()).await;
    both.call(tool, good, meta, key).await;
}

#[tokio::test]
async fn both_servers_say_the_same_about_the_light() {
    let args = json!({"brightness": 60});
    for modern in [true, false] {
        let mut both = Both::new(light);
        let meta = if modern { can_ask() } else { Value::Null };
        if !modern {
            // The SDK also names the extension here, which older versions ignore.
            both.host.handle(&initialize(), 0);
            both.sdk.request(&initialize()).await;
            let ready = json!({"jsonrpc": "2.0", "method": "notifications/initialized"});
            both.sdk.send(&ready).await;
        }
        common(&mut both, &meta, "set_light", args.clone()).await;
        let reused = both
            .call(
                "set_light",
                json!({"brightness": 61}),
                &meta,
                json!({"idempotencyKey": "k"}),
            )
            .await;
        assert_eq!(
            reused["result"]["_meta"][EXT]["reason"],
            "idempotency_key_reused"
        );
        both.wait(Duration::from_millis(900)).await;
        let state = both.call("read_state", json!({}), &meta, Value::Null).await;
        assert_eq!(
            state["result"]["structuredContent"]["verification"],
            "verified"
        );

        // Refused if the device's clock stood still between calls.
        let dim = json!({"brightness": 30});
        let reply = both.call("set_light", dim, &meta, Value::Null).await;
        assert_eq!(reply["result"]["_meta"][EXT]["outcome"], "applied");

        let strobe = json!({"rate_hz": 5, "count": 2});
        let reply = both.call("strobe", strobe, &meta, Value::Null).await;
        if modern {
            assert_eq!(reply["result"]["resultType"], "input_required");
        } else {
            assert_eq!(
                reply["result"]["_meta"][EXT]["reason"],
                "needs_confirmation"
            );
        }
    }
}

#[tokio::test]
async fn both_servers_say_the_same_about_the_heat_pump() {
    let mut both = Both::new(|| HeatPump::new(Ir));
    let args = json!({"mode": "heat", "target": 22, "for_min": 30});
    common(&mut both, &can_ask(), "set_climate", args).await;
    let next = json!({"mode": "heat", "target": 23});
    let reply = both
        .call("set_climate", next, &can_ask(), Value::Null)
        .await;
    let effect = &reply["result"]["_meta"][EXT];
    assert_eq!(effect["outcome"], "deferred");
    assert!(effect["retryAfterMs"].as_u64().is_some_and(|ms| ms > 0));
}

#[tokio::test]
async fn the_extension_is_advertised() {
    let mut client = Client::connect(light);
    let reply = client
        .request(&request("server/discover", &can_ask(), json!({})))
        .await;
    assert_eq!(
        reply["result"]["capabilities"]["extensions"],
        json!({EXT: {"stateResource": STATE_URI}})
    );
}

#[tokio::test]
async fn an_approval_is_for_one_call() {
    let mut both = Both::new(light);
    let strobe = |rate: f64, controls: Value| {
        call(
            "strobe",
            json!({"rate_hz": rate, "count": 2}),
            &can_ask(),
            controls,
        )
    };
    let yes = json!({"action": "accept", "content": {"approve": true}});
    let plain = strobe(5.0, Value::Null);

    for no in [
        json!({"action": "decline"}),
        json!({"action": "decline", "content": {"approve": true}}),
        json!({"action": "cancel"}),
        json!({"action": "accept", "content": {"approve": false}}),
        json!({"action": "accept", "content": {"approve": "true"}}),
        json!({"action": "accept"}),
        json!("accept"),
    ] {
        let [mut retry, _] = both.answer(&plain, no).await;
        // The question is used up, so a "yes" afterwards is asked again.
        retry["params"]["inputResponses"]["confirm"] = yes.clone();
        let late = both.sdk.request(&retry).await;
        assert_eq!(late["result"]["resultType"], "input_required", "{late}");
    }
    // Without an answer, or for another action, the person is asked again.
    let [unanswered, _] = both.answer(&plain, Value::Null).await;
    assert!(unanswered["params"]["requestState"].is_string());
    for other in [
        strobe(6.0, Value::Null),
        strobe(5.0, json!({"idempotencyKey": "s"})),
    ] {
        let mut moved = other;
        moved["params"]["requestState"] = unanswered["params"]["requestState"].clone();
        moved["params"]["inputResponses"] = json!({"confirm": yes});
        let reply = both.sdk.request(&moved).await;
        assert_eq!(reply["result"]["resultType"], "input_required", "{reply}");
    }

    let [mut approved, _] = both.answer(&plain, yes.clone()).await;
    let state = both
        .call("read_state", json!({}), &can_ask(), Value::Null)
        .await;
    assert_eq!(state["result"]["structuredContent"]["effect"], "strobe");
    // The same approval again, and one that nobody was asked for.
    for forged in [None, Some("0123456789abcdef0123456789abcdef")] {
        if let Some(state) = forged {
            approved["params"]["requestState"] = state.into();
        }
        let reply = both.sdk.request(&approved).await;
        assert_eq!(reply["result"]["resultType"], "input_required", "{reply}");
    }
}

#[tokio::test]
async fn a_preview_does_not_use_an_approval() {
    let mut client = Client::connect(light);
    let strobe = json!({"rate_hz": 5, "count": 2});
    let mut approved = call("strobe", strobe, &can_ask(), Value::Null);
    let asked = client.request(&approved).await;
    approved["params"]["requestState"] = asked["result"]["requestState"].clone();
    approved["params"]["inputResponses"] =
        json!({"confirm": {"action": "accept", "content": {"approve": true}}});
    let mut preview = approved.clone();
    preview["params"]["_meta"][EXT] = json!({"dryRun": true});
    let reply = client.request(&preview).await;
    let effect = json!({"dryRun": true, "reason": "dry_run_unsupported"});
    assert_eq!(reply["result"]["_meta"][EXT], effect, "{reply}");
    let reply = client.request(&approved).await;
    assert_eq!(reply["result"]["structuredContent"]["effect"], "strobe");
}

#[tokio::test]
async fn only_a_client_that_shows_forms_is_asked() {
    let mut both = Both::new(light);
    let strobe = json!({"rate_hz": 5, "count": 2});
    for capabilities in [json!({}), json!({"elicitation": {"url": {}}})] {
        let mut message = call("strobe", strobe.clone(), &meta(capabilities), Value::Null);
        message["params"]["inputResponses"] =
            json!({"confirm": {"action": "accept", "content": {"approve": true}}});
        let [reply, _] = both.send(&message).await;
        let reason = &reply["result"]["_meta"][EXT]["reason"];
        assert_eq!(reason, "needs_confirmation", "{reply}");
    }
}

/// A heat pump whose `set_climate` does what the test says. It tells when it's
/// gone.
struct Fake<F> {
    act: F,
    log_lines: u32,
    _gone: mpsc::Sender<()>,
}

/// `act` gets the target temperature and returns the JSON the device writes.
fn fake<F: FnMut(i64) -> &'static str + Send + 'static>(
    act: F,
) -> (impl FnOnce() -> Fake<F> + Send, mpsc::Receiver<()>) {
    let (_gone, gone) = mpsc::channel();
    (
        move || Fake {
            act,
            log_lines: 0,
            _gone,
        },
        gone,
    )
}

impl<F: FnMut(i64) -> &'static str> Device for Fake<F> {
    fn tools(&self) -> &'static [Tool] {
        Device::tools(&HeatPump::new(Ir))
    }
    fn info(&self) -> (&'static str, &'static str) {
        ("fake", "1")
    }
    fn call<'a>(
        &mut self,
        tool: &str,
        args: &mut dyn Iterator<Item = (&'a str, ArgValue<'a>)>,
        _: CallMeta,
        out: &mut dyn std::fmt::Write,
    ) -> Result<Outcome, CallError> {
        let target = Iterator::find_map(&mut &mut *args, |(_, value)| match value {
            ArgValue::Int(target) => Some(target),
            _ => None,
        });
        let json = match tool {
            "read_state" => "{}",
            _ => (self.act)(target.unwrap()),
        };
        out.write_str(json).unwrap();
        Ok(Outcome::Applied)
    }
    fn poll(&mut self, _: u64, out: &mut dyn std::fmt::Write) -> Option<&'static str> {
        self.log_lines = self.log_lines.checked_sub(1)?;
        out.write_str(&"x".repeat(4096)).unwrap();
        Some("noise")
    }
}

fn heat(id: i64) -> Value {
    let mut message = call(
        "set_climate",
        json!({"target": id}),
        &can_ask(),
        Value::Null,
    );
    message["id"] = id.into();
    message
}

fn is_gone(gone: &mpsc::Receiver<()>) -> bool {
    gone.try_recv() == Err(mpsc::TryRecvError::Disconnected)
}

fn assert_lost(reply: &Value) {
    let effect = json!({"outcome": "unknown", "reason": "delivery_unknown"});
    assert_eq!(reply["result"]["_meta"][EXT], effect, "{reply}");
    assert_eq!(reply["result"]["isError"], true);
    assert!(reply["result"].get("structuredContent").is_none());
}

#[tokio::test]
async fn a_crash_during_an_action_is_unknown_and_ends_the_server() {
    let (device, gone) = fake(|_| panic!("crashed on purpose"));
    let mut client = Client::connect(device);
    let read = request("resources/read", &can_ask(), json!({"uri": STATE_URI}));
    assert!(client.request(&read).await["result"].is_object());
    assert_lost(&client.request(&heat(20)).await);
    assert!(client.ended().await.is_err());
    assert!(is_gone(&gone));
}

#[tokio::test]
async fn an_action_without_a_readable_state_is_unknown() {
    let (device, _gone) = fake(|_| r#"{"lux":NaN}"#);
    let mut client = Client::connect(device);
    assert_lost(&client.request(&heat(20)).await);
    // The device is still there.
    let read = request("resources/read", &can_ask(), json!({"uri": STATE_URI}));
    assert!(client.request(&read).await["result"].is_object());
}

#[tokio::test]
async fn calls_reach_the_device_in_order() {
    let (acted, order) = mpsc::channel();
    let (device, _gone) = fake(move |target| {
        acted.send(target).unwrap();
        "{}"
    });
    let mut client = Client::connect(device);
    // Sent together, without waiting for the replies.
    let sent: Vec<i64> = (1..=20).map(|i| i * 7 % 23).collect();
    for &target in &sent {
        client.send(&heat(target)).await;
    }
    for _ in &sent {
        client.reply().await;
    }
    assert_eq!(order.try_iter().collect::<Vec<_>>(), sent);
}

#[tokio::test]
async fn a_cancelled_call_that_is_still_waiting_does_nothing() {
    let (acted, order) = mpsc::channel();
    let (device, _gone) = fake(move |target| {
        acted.send(target).unwrap();
        std::thread::sleep(Duration::from_millis(300));
        "{}"
    });
    let mut client = Client::connect(device);
    for id in [1, 2, 3] {
        client.send(&heat(id)).await;
    }
    let cancel = json!({"jsonrpc": "2.0", "method": "notifications/cancelled",
        "params": {"requestId": 2, "_meta": can_ask()}});
    client.send(&cancel).await;
    for id in [1, 3] {
        assert_eq!(client.reply().await["id"], id);
    }
    assert_eq!(order.try_iter().collect::<Vec<_>>(), [1, 3]);
}

/// The SDK gives running calls five seconds after the connection closes.
#[tokio::test]
async fn an_action_that_has_started_is_finished_after_the_client_leaves() {
    let (acted, order) = mpsc::channel();
    let (device, gone) = fake(move |target| {
        acted.send(target).unwrap();
        std::thread::sleep(Duration::from_secs(6));
        acted.send(-target).unwrap();
        "{}"
    });
    let mut client = Client::connect(device);
    client.send(&heat(1)).await;
    client.send(&heat(2)).await;
    while order.try_recv() != Ok(1) {
        sleep(Duration::from_millis(5)).await;
    }
    client.ended().await.expect("a normal end");
    // The second was still waiting, so it's dropped.
    assert_eq!(order.try_iter().collect::<Vec<_>>(), [-1]);
    assert!(is_gone(&gone));
}

/// A server in a process of its own. Its stdin stays open.
struct Process {
    child: std::process::Child,
    input: std::process::ChildStdin,
    output: mpsc::Receiver<String>,
}

impl Process {
    fn start(command: &mut Command) -> Self {
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let (lines, output) = mpsc::channel();
        let stdout = std::io::BufReader::new(child.stdout.take().unwrap());
        std::thread::spawn(move || {
            stdout
                .lines()
                .try_for_each(|line| lines.send(line.unwrap()))
        });
        Self {
            input: child.stdin.take().unwrap(),
            output,
            child,
        }
    }

    /// This test binary again, running only [`a_server_for_other_tests`].
    fn fake(kind: &str) -> Self {
        let mut command = Command::new(std::env::current_exe().unwrap());
        let only = [
            "--exact",
            "a_server_for_other_tests",
            "--ignored",
            "--nocapture",
        ];
        Self::start(command.args(only).env("FAKE", kind))
    }

    fn request(&mut self, message: &Value) -> Value {
        writeln!(self.input, "{message}").unwrap();
        loop {
            let line = self.output.recv_timeout(Duration::from_secs(5));
            let line = line.expect("a reply in time");
            // The test harness writes to stdout as well.
            if let Some(start) = line.find('{') {
                return serde_json::from_str(&line[start..]).unwrap();
            }
        }
    }

    fn exit(&mut self) -> std::process::ExitStatus {
        let limit = Instant::now() + Duration::from_secs(5);
        while Instant::now() < limit {
            if let Some(status) = self.child.try_wait().unwrap() {
                return status;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("the server is still running");
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[test]
#[ignore = "started by other tests"]
fn a_server_for_other_tests() {
    let crashes = std::env::var("FAKE").as_deref() == Ok("crashes");
    let (device, _gone) = fake(move |_| {
        assert!(!crashes, "crashed on purpose");
        "{}"
    });
    device_rmcp_server::serve_stdio(move || {
        let mut device = device();
        // More than the pipe and the queue hold.
        device.log_lines = if crashes { 0 } else { 500 };
        device
    })
    .unwrap();
}

#[test]
fn the_process_exits_without_a_device() {
    let mut server = Process::fake("crashes");
    assert_lost(&server.request(&heat(20)));
    assert!(!server.exit().success());
}

/// The client owns the other end of stderr.
#[test]
fn the_device_keeps_going_when_nobody_reads_the_log() {
    let mut server = Process::fake("noisy");
    std::thread::sleep(Duration::from_millis(100));
    for id in 1..4 {
        let reply = server.request(&heat(id));
        assert_eq!(reply["result"]["_meta"][EXT]["outcome"], "applied");
    }
}

#[test]
fn the_device_keeps_going_when_the_log_is_closed() {
    let mut command = Command::new(env!("CARGO_BIN_EXE_light"));
    let mut server = Process::start(command.env("RGB_SIM_FAULT", "unplugged"));
    drop(server.child.stderr.take());
    let on = json!({"brightness": 80});
    let reply = server.request(&call("set_light", on, &can_ask(), Value::Null));
    assert_eq!(reply["result"]["_meta"][EXT]["outcome"], "applied");
    // The check that follows logs a mismatch, which fails.
    std::thread::sleep(Duration::from_millis(900));
    let reply = server.request(&call("read_state", json!({}), &can_ask(), Value::Null));
    let state = &reply["result"]["structuredContent"];
    assert_eq!(state["verification"], "mismatch", "{reply}");
}
