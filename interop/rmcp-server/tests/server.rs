//! Talks to the SDK server in raw JSON-RPC, so that nothing on the client side
//! can hide a mistake.

use std::sync::mpsc;
use std::time::{Duration, Instant};

use device_rmcp_server::{DeviceServer, STATE_URI};
use heatpump::{Command, HeatPump, IrError, IrSink};
use mcp_device::device::{CallError, CallMeta, Device};
use mcp_device::validate::ArgValue;
use mcp_device::{Outcome, Tool};
use mcp_host::Host;
use rgb_light::RgbLight;
use rgb_light::sim::{SimLed, SimSensor, room};
use serde_json::{Value, json};
use tokio::io::{
    AsyncBufReadExt, AsyncWriteExt, BufReader, DuplexStream, Lines, ReadHalf, WriteHalf, split,
};
use tokio::time::{sleep, timeout};

const EXT: &str = "no.lindfors/device";

struct Client {
    input: WriteHalf<DuplexStream>,
    output: Lines<BufReader<ReadHalf<DuplexStream>>>,
}

impl Client {
    fn connect(server: DeviceServer) -> Self {
        let (ours, theirs) = tokio::io::duplex(1 << 16);
        tokio::spawn(async move {
            let running = rmcp::serve_server(server, split(theirs)).await;
            let _ = running.expect("the session starts").waiting().await;
        });
        let (output, input) = split(ours);
        Self {
            input,
            output: BufReader::new(output).lines(),
        }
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
    fn send(&mut self, _: &Command) -> Result<(), IrError> {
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
            sdk: Client::connect(DeviceServer::start(build)),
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
    if let Some(code) = reply["error"].get("code").cloned() {
        reply["error"] = code;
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
    let mut client = Client::connect(DeviceServer::start(light));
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

/// Fails in the middle of an action, as a crashed driver would, and tells when
/// it's gone.
struct Fragile(HeatPump<Ir>, mpsc::Sender<()>);

impl Fragile {
    fn server() -> (DeviceServer, mpsc::Receiver<()>) {
        let (stopped, wait) = mpsc::channel();
        let server = DeviceServer::start(move || Fragile(HeatPump::new(Ir), stopped));
        (server, wait)
    }
}

impl Drop for Fragile {
    fn drop(&mut self) {
        let _ = self.1.send(());
    }
}

impl Device for Fragile {
    fn tools(&self) -> &'static [Tool] {
        Device::tools(&self.0)
    }
    fn info(&self) -> (&'static str, &'static str) {
        Device::info(&self.0)
    }
    fn call<'a>(
        &mut self,
        tool: &str,
        args: &mut dyn Iterator<Item = (&'a str, ArgValue<'a>)>,
        meta: CallMeta,
        out: &mut dyn std::fmt::Write,
    ) -> Result<Outcome, CallError> {
        assert_eq!(tool, "read_state", "crashed on purpose");
        Device::call(&mut self.0, tool, args, meta, out)
    }
    fn poll(&mut self, now_ms: u64, out: &mut dyn std::fmt::Write) -> Option<&'static str> {
        Device::poll(&mut self.0, now_ms, out)
    }
}

#[tokio::test]
async fn a_device_that_is_gone_is_never_a_success() {
    let (server, gone) = Fragile::server();
    let mut client = Client::connect(server);
    let read = request("resources/read", &can_ask(), json!({"uri": STATE_URI}));
    assert!(client.request(&read).await["result"].is_object());

    let heat = call(
        "set_climate",
        json!({"mode": "heat"}),
        &can_ask(),
        Value::Null,
    );
    let lost = client.request(&heat).await["result"].clone();
    let effect = json!({"outcome": "unknown", "reason": "delivery_unknown"});
    assert_eq!(lost["_meta"][EXT], effect);
    assert_eq!(lost["isError"], true);
    assert!(lost.get("structuredContent").is_none());

    // Now it certainly does nothing.
    gone.recv_timeout(Duration::from_secs(2)).expect("gone");
    let after = client.request(&heat).await["result"].clone();
    let effect = json!({"outcome": "failed", "reason": "transmit_failed"});
    assert_eq!(after["_meta"][EXT], effect);
    assert_eq!(client.request(&read).await["error"]["code"], -32603);
}

#[tokio::test]
async fn calls_reach_the_device_in_order() {
    let mut client = Client::connect(DeviceServer::start(light));
    // Sent together, without waiting for the replies.
    for i in 1..=20 {
        let mut message = call(
            "set_light",
            json!({"brightness": 40 + i}),
            &can_ask(),
            Value::Null,
        );
        message["id"] = i.into();
        client.send(&message).await;
    }
    let mut last = 0;
    for _ in 1..=20 {
        let reply = client.reply().await;
        let result = &reply["result"];
        if result["_meta"][EXT]["outcome"] == "applied" {
            let id = reply["id"].as_i64().unwrap();
            assert_eq!(result["structuredContent"]["brightness"], 40 + id);
            assert!(id > last, "{id} after {last}");
            last = id;
        }
    }
    assert!(last > 0);
}

#[test]
fn the_device_stops_with_the_server() {
    let (server, stopped) = Fragile::server();
    assert!(stopped.recv_timeout(Duration::from_millis(50)).is_err());
    drop(server);
    stopped
        .recv_timeout(Duration::from_secs(2))
        .expect("stopped");
}
