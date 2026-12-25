//! Full chain in one process: MCP JSON → mcp_rs → gateway → binary frames →
//! device link → simulated light. The fake serial port runs the device side.

#[path = "../../mcp_rs/tests/common/json_host.rs"]
mod json_host;

use std::cell::Cell;
use std::collections::VecDeque;
use std::io::{self, Read, Write};
use std::rc::Rc;
use std::time::Duration;

use base64::prelude::*;
use json_host::JsonHost;
use mcp_device::device::{CallError, CallMeta, Device};
use mcp_device::guard::Decision;
use mcp_device::validate::ArgValue::Int;
use mcp_device::{ArgValue, EXTENSION_ID, Event, Outcome, Tool};
use mcp_gateway::{GatewayError, Kind, SerialDevice};
use mcp_rs::host::Host;
use mcp_serial::DeviceLink;
use rgb_light::sim::{Fault, Room, SimLed, SimSensor, room};
use rgb_light::{RgbLight, TOOLS};
use serde_json::{Value, json};

const N: usize = 1024;
/// The tools of another device.
static ONLY_SET: [mcp_device::Tool; 1] = [rgb_light::SET_LIGHT];

type Light = RgbLight<SimLed, SimSensor>;

struct FakePort<D = Light> {
    device: D,
    link: DeviceLink<N>,
    out: VecDeque<u8>,
    clock: Rc<Cell<u64>>,
    mute: Rc<Cell<bool>>,
    drop_calls: Rc<Cell<bool>>,
    /// How many answers arrive before one is lost.
    lose_after: Rc<Cell<Option<u32>>>,
    fail_flush: Rc<Cell<bool>>,
}

impl<D: Device> Write for FakePort<D> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if self.drop_calls.get() {
            return Ok(buf.len());
        }
        let mut out = vec![0u8; DeviceLink::<N>::OUT_LEN];
        for &b in buf {
            if let Some(n) = self
                .link
                .push(&mut self.device, b, self.clock.get(), &mut out)
            {
                let left = self.lose_after.get();
                self.lose_after.set(left.and_then(|n| n.checked_sub(1)));
                if !self.mute.get() && left != Some(0) {
                    self.out.extend(&out[..n]);
                }
            }
        }
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        if self.fail_flush.replace(false) {
            return Err(io::ErrorKind::BrokenPipe.into());
        }
        Ok(())
    }
}

impl<D: Device> Read for FakePort<D> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        // Every read lets 10 ms of device time pass.
        self.clock.set(self.clock.get() + 10);
        let mut ev = vec![0u8; DeviceLink::<N>::OUT_LEN];
        if let Some(n) = self.link.poll(&mut self.device, self.clock.get(), &mut ev) {
            self.out.extend(&ev[..n]);
        }
        if self.out.is_empty() {
            return Err(io::ErrorKind::TimedOut.into());
        }
        let n = buf.len().min(self.out.len());
        for (i, b) in self.out.drain(..n).enumerate() {
            buf[i] = b;
        }
        Ok(n)
    }
}

struct Rig<W = Room> {
    world: W,
    clock: Rc<Cell<u64>>,
    mute: Rc<Cell<bool>>,
    drop_calls: Rc<Cell<bool>>,
    lose_after: Rc<Cell<Option<u32>>>,
    fail_flush: Rc<Cell<bool>>,
}

fn port() -> (Rig, FakePort) {
    let (world, led, sensor) = room();
    let mut light = RgbLight::new(led, sensor);
    light.calibrate(&mut || {}).unwrap();
    port_of(light, world)
}

fn port_of<D, W>(device: D, world: W) -> (Rig<W>, FakePort<D>) {
    let clock = Rc::new(Cell::new(0));
    let mute = Rc::new(Cell::new(false));
    let drop_calls = Rc::new(Cell::new(false));
    let lose_after = Rc::new(Cell::new(None));
    let fail_flush = Rc::new(Cell::new(false));
    let rig = Rig {
        world,
        clock: clock.clone(),
        mute: mute.clone(),
        drop_calls: drop_calls.clone(),
        lose_after: lose_after.clone(),
        fail_flush: fail_flush.clone(),
    };
    (
        rig,
        FakePort {
            device,
            link: DeviceLink::new(),
            out: VecDeque::new(),
            clock,
            mute,
            drop_calls,
            lose_after,
            fail_flush,
        },
    )
}

fn connect() -> (Rig, SerialDevice<FakePort>) {
    let (rig, p) = port();
    (
        rig,
        SerialDevice::connect(
            p,
            &[(&ONLY_SET, &[]), (TOOLS, &[])],
            Duration::from_millis(200),
        )
        .expect("connects"),
    )
}

#[test]
fn connect_checks_the_tool_digest() {
    let (_, p) = port();
    match SerialDevice::connect(p, &[(&ONLY_SET, &[])], Duration::from_millis(200)) {
        Err(GatewayError::Drift { .. }) => {}
        other => panic!("expected drift, got {:?}", other.err()),
    }
    let (_, d) = connect();
    assert_eq!(d.info().0, "rgb-light");
}

#[test]
fn calls_are_forwarded_with_outcome_and_state() {
    let (rig, mut d) = connect();
    let mut out = String::new();
    let o = d
        .call(
            "set_light",
            &mut [("brightness", Int(40)), ("kelvin", Int(2700))].into_iter(),
            CallMeta::default(),
            &mut out,
        )
        .unwrap();
    assert_eq!(o, Outcome::Applied);
    let s: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(s["verification"], "pending");
    assert!(rig.world.borrow().led.r > 0);

    let mut out = String::new();
    let e = d
        .call(
            "set_light",
            &mut [("brightness", Int(400))].into_iter(),
            CallMeta::default(),
            &mut out,
        )
        .unwrap_err();
    assert_eq!(
        e,
        CallError::Invalid(mcp_device::Reject::Range("brightness"))
    );
}

#[test]
fn a_silent_device_means_outcome_unknown_for_actions() {
    let (rig, mut d) = connect();
    rig.mute.set(true);
    let mut out = String::new();
    let e = d
        .call(
            "set_light",
            &mut [("brightness", Int(70))].into_iter(),
            CallMeta::default(),
            &mut out,
        )
        .unwrap_err();
    assert_eq!(e, CallError::UnknownDelivery);
    assert_eq!(e.outcome(), Outcome::Unknown);
    assert!(out.is_empty());
    assert!(
        rig.world.borrow().led.r > 0,
        "it did act; the gateway just didn't hear back"
    );

    let mut out = String::new();
    let e = d
        .call(
            "read_state",
            &mut std::iter::empty(),
            CallMeta::default(),
            &mut out,
        )
        .unwrap_err();
    assert_eq!(e, CallError::Transmit, "a lost read is just a failure");
}

fn meta(elicitation: bool) -> Value {
    json!({
        "io.modelcontextprotocol/protocolVersion": "2026-07-28",
        "io.modelcontextprotocol/clientInfo": {"name": "gateway-test", "version": "1"},
        "io.modelcontextprotocol/clientCapabilities": if elicitation { json!({"elicitation": {}}) } else { json!({}) },
    })
}

fn tools_call(id: u64, name: &str, args: Value, extra: Value) -> Value {
    let mut params = json!({"name": name, "arguments": args, "_meta": meta(true)});
    for (k, v) in extra.as_object().unwrap() {
        params[k] = v.clone();
    }
    json!({"jsonrpc": "2.0", "id": id, "method": "tools/call", "params": params})
}

#[test]
fn mcp_end_to_end_with_confirmation_and_events() {
    let (rig, d) = connect();
    let mut h = Host::new(d);

    let r = h
        .handle(
            &tools_call(
                1,
                "set_light",
                json!({"brightness": 100, "hue": 120}),
                json!({}),
            ),
            0,
        )
        .unwrap();
    assert_eq!(r["result"]["_meta"][EXTENSION_ID]["outcome"], "applied");

    // Confirmation is obtained at the MCP edge and forwarded to the device.
    let first = h
        .handle(
            &tools_call(2, "strobe", json!({"rate_hz": 5, "count": 2}), json!({})),
            0,
        )
        .unwrap();
    assert_eq!(first["result"]["resultType"], "input_required");
    let state = first["result"]["requestState"].clone();
    let accept = json!({"confirm": {"action": "accept", "content": {"approve": true}}});
    let r = h
        .handle(
            &tools_call(
                3,
                "strobe",
                json!({"rate_hz": 5, "count": 2}),
                json!({"inputResponses": accept, "requestState": state}),
            ),
            100,
        )
        .unwrap();
    assert_eq!(r["result"]["structuredContent"]["effect"], "strobe");

    // Unplug the strip; the device's verification event surfaces through the gateway.
    rig.world.borrow_mut().fault = Fault::Unplugged;
    rig.clock.set(rig.clock.get() + 5_000); // let the strobe finish and the rate limit pass
    let r = h
        .handle(
            &tools_call(
                4,
                "set_light",
                json!({"brightness": 80, "kelvin": 4000}),
                json!({}),
            ),
            0,
        )
        .unwrap();
    assert_eq!(r["result"]["isError"], false, "{r}");
    let mut events = vec![];
    for t in 0..200 {
        if let Some((name, payload)) = h.event(t * 10) {
            events.push((name, payload));
        }
    }
    assert!(
        events
            .iter()
            .any(|(n, p)| *n == "mismatch" && p["state"]["verification"] == "mismatch"),
        "{events:?}"
    );
}

#[test]
fn arguments_cannot_supply_serial_control_fields() {
    for key in ["_confirmed", "_idem", "_other"] {
        let (rig, d) = connect();
        let mut h = Host::new(d);
        let writes = rig.world.borrow().writes;
        let r = h
            .handle(
                &tools_call(
                    1,
                    "strobe",
                    json!({"rate_hz":5, "count":2, (key):true}),
                    json!({}),
                ),
                0,
            )
            .unwrap();
        assert_eq!(
            r["result"]["_meta"][EXTENSION_ID]["reason"], "unknown_param",
            "{r}"
        );
        assert_eq!(rig.world.borrow().writes, writes);
    }
}

#[test]
fn malformed_call_controls_never_become_live_commands() {
    let (rig, d) = connect();
    let mut h = Host::new(d);
    let writes = rig.world.borrow().writes;
    for extra in [
        json!({"arguments":null}),
        json!({"arguments":[]}),
        json!({"_meta":false}),
        json!({"_meta":{EXTENSION_ID:null}}),
        json!({"_meta":{EXTENSION_ID:{"dryRun":"true"}}}),
        json!({"_meta":{EXTENSION_ID:{"dry_run":true}}}),
        json!({"_meta":{EXTENSION_ID:{"confirmed":true}}}),
        json!({"_meta":{EXTENSION_ID:{"idempotencyKey":42}}}),
        json!({"_meta":{EXTENSION_ID:{"idempotencyKey":""}}}),
    ] {
        let r = h
            .handle(
                &tools_call(1, "set_light", json!({"brightness":50}), extra),
                0,
            )
            .unwrap();
        assert_eq!(r["error"]["code"], -32602, "{r}");
        assert_eq!(rig.world.borrow().writes, writes);
    }
}

#[test]
fn state_resource_reads_live_verification_without_actuating() {
    let (rig, d) = connect();
    let mut h = Host::new(d);
    let request =
        |method, params: Value| json!({"jsonrpc":"2.0", "id":1, "method":method, "params":params});
    let modern = meta(false);
    let discover = h
        .handle(&request("server/discover", json!({"_meta":modern})), 0)
        .unwrap();
    let caps = &discover["result"]["capabilities"];
    assert_eq!(caps["resources"], json!({}));
    let uri = &caps["extensions"][EXTENSION_ID]["stateResource"];
    assert_eq!(uri, "device://local/state");
    let list = h
        .handle(&request("resources/list", json!({"_meta":modern})), 0)
        .unwrap();
    assert_eq!(list["result"]["resources"][0]["uri"], *uri);
    assert_eq!(
        list["result"]["resources"][0]["mimeType"],
        "application/json"
    );
    let read = request("resources/read", json!({"uri":uri,"_meta":modern}));
    rig.world.borrow_mut().fault = Fault::Unplugged;
    h.handle(
        &tools_call(1, "set_light", json!({"brightness":100}), json!({})),
        0,
    )
    .unwrap();
    for (time, verification) in [(0, "pending"), (1_000, "mismatch")] {
        while rig.clock.get() < time {
            h.poll(rig.clock.get()); // moves the clock
        }
        let writes = rig.world.borrow().writes;
        let r = h.handle(&read, time).unwrap();
        assert_eq!(r["result"]["resultType"], "complete");
        assert_eq!(r["result"]["ttlMs"], 0);
        let contents = &r["result"]["contents"][0];
        assert_eq!(contents["uri"], *uri);
        let state: Value = serde_json::from_str(contents["text"].as_str().unwrap()).unwrap();
        assert_eq!(state["verification"], verification);
        assert_eq!(rig.world.borrow().writes, writes);
    }
    rig.mute.set(true);
    let r = h.handle(&read, 600).unwrap();
    assert_eq!(r["error"]["code"], -32603, "never return a cached value");
}

#[test]
fn failed_flush_leaves_effect_unknown_and_read_back_available() {
    let (rig, d) = connect();
    let mut h = Host::new(d);
    rig.fail_flush.set(true);
    rig.mute.set(true);
    let r = h
        .handle(
            &tools_call(1, "set_light", json!({"brightness":70}), json!({})),
            0,
        )
        .unwrap();
    assert!(
        rig.world.borrow().led.r > 0,
        "write reached the device before flush failed"
    );
    assert_eq!(
        r["result"]["_meta"][EXTENSION_ID]["outcome"], "unknown",
        "{r}"
    );
    assert_eq!(r["result"]["isError"], true, "{r}");
    assert!(r["result"].get("structuredContent").is_none(), "{r}");
    rig.mute.set(false);

    let r = h
        .handle(
            &json!({
                "jsonrpc":"2.0", "id":2, "method":"resources/read",
                "params":{"uri":"device://local/state", "_meta":meta(false)}
            }),
            10,
        )
        .unwrap();
    let state: Value =
        serde_json::from_str(r["result"]["contents"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(state["brightness"], 70);
    assert_eq!(state["on"], true);

    rig.fail_flush.set(true);
    rig.mute.set(true);
    let r = h
        .handle(&tools_call(3, "read_state", json!({}), json!({})), 20)
        .unwrap();
    assert_eq!(r["result"]["isError"], true);
    let ext = &r["result"]["_meta"][EXTENSION_ID];
    assert_eq!(ext["reason"], "transmit_failed");
    assert!(
        ext.get("outcome").is_none(),
        "a read has no effect to report"
    );
}

#[test]
fn device_reply_can_resolve_a_failed_flush() {
    let (rig, d) = connect();
    let mut h = Host::new(d);
    rig.fail_flush.set(true);
    let r = h
        .handle(
            &tools_call(1, "set_light", json!({"brightness":70}), json!({})),
            0,
        )
        .unwrap();
    assert_eq!(
        r["result"]["_meta"][EXTENSION_ID]["outcome"], "applied",
        "{r}"
    );
    assert_eq!(r["result"]["structuredContent"]["brightness"], 70);
}

#[test]
fn repeating_a_lost_call_with_its_key_acts_exactly_once() {
    for lost_request in [true, false] {
        let (rig, mut d) = connect();
        let lost = if lost_request {
            &rig.drop_calls
        } else {
            &rig.mute
        };
        let args = &mut [("brightness", Int(70))].into_iter();
        d.call("set_light", args, CallMeta::default(), &mut String::new())
            .unwrap();
        while rig.clock.get() < 1_000 {
            d.poll(0, &mut String::new()); // until the light has checked itself
        }
        let before = rig.world.borrow().writes;
        let mut send = || {
            let meta = CallMeta {
                idempotency_key: Some(7),
                ..CallMeta::default()
            };
            d.call("off", &mut std::iter::empty(), meta, &mut String::new())
        };
        lost.set(true);
        assert_eq!(send(), Err(CallError::UnknownDelivery));
        assert_eq!(rig.world.borrow().writes - before, u32::from(!lost_request));
        lost.set(false);
        assert_eq!(send(), Ok(Outcome::Applied));
        assert_eq!(rig.world.borrow().writes - before, 1);
    }
}

/// The eye, or with older firmware that doesn't report changes yet.
struct Eye {
    eye: spectral_eye::Eye<spectral_eye::sim::SimSensor>,
    room: spectral_eye::sim::Room,
    events: &'static [Event],
}

impl Device for Eye {
    fn tools(&self) -> &'static [Tool] {
        self.eye.tools()
    }

    fn events(&self) -> &'static [Event] {
        self.events
    }

    fn info(&self) -> (&'static str, &'static str) {
        self.eye.info()
    }

    fn call<'a>(
        &mut self,
        tool: &str,
        args: &mut dyn Iterator<Item = (&'a str, ArgValue<'a>)>,
        meta: CallMeta,
        out: &mut dyn std::fmt::Write,
    ) -> Result<Outcome, CallError> {
        self.eye.call(tool, args, meta, out)
    }

    fn poll(&mut self, now_ms: u64, out: &mut dyn std::fmt::Write) -> Option<&'static str> {
        self.room.borrow_mut().now_ms = now_ms;
        self.eye.poll(now_ms, out)
    }
}

const EYE: Kind = (spectral_eye::TOOLS, spectral_eye::EVENTS);

fn eye(
    events: &'static [Event],
) -> (
    Rig<spectral_eye::sim::Room>,
    Result<SerialDevice<FakePort<Eye>>, GatewayError>,
) {
    let (room, sensor) = spectral_eye::sim::room();
    let eye = Eye {
        eye: spectral_eye::Eye::new(sensor),
        room: room.clone(),
        events,
    };
    let (rig, port) = port_of(eye, room);
    (
        rig,
        SerialDevice::connect(port, &[EYE], Duration::from_millis(200)),
    )
}

#[test]
fn an_agent_can_wait_for_the_light_to_change() {
    let (rig, device) = eye(spectral_eye::EVENTS);
    let mut host = Host::new(device.expect("connects"));
    let mut send = |ms: u64, method: &str, params: Value| {
        let end = rig.clock.get() + ms;
        while rig.clock.get() < end {
            host.poll(rig.clock.get());
        }
        let mut params = params;
        params["_meta"] = json!({
            "io.modelcontextprotocol/protocolVersion": "2026-07-28",
            "io.modelcontextprotocol/clientCapabilities": {},
        });
        let message = json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params});
        let reply = host.handle(&message, rig.clock.get()).unwrap();
        assert!(reply["error"].is_null(), "{reply}");
        reply["result"].clone()
    };
    rig.world.borrow_mut().lux = 200.0;
    let types = send(20_000, "events/list", json!({}));
    assert_eq!(types["events"][0]["name"], "light_changed");
    let page = send(0, "events/poll", json!({"name": "light_changed"}));
    assert_eq!(page["events"], json!([]));

    rig.world.borrow_mut().lux = 0.0;
    let params = json!({"name": "light_changed", "cursor": page["cursor"]});
    let page = send(4000, "events/poll", params);
    let event = &page["events"][0];
    assert_eq!(event["data"]["light"], "dark");
    assert_eq!(event["data"]["previous_lux"], 200);
    assert_eq!(page["truncated"], false);
}

/// It would never report anything, and nobody would notice.
#[test]
fn firmware_without_the_events_is_refused() {
    let (_, device) = eye(&[]);
    assert!(matches!(device, Err(GatewayError::Drift { .. })));
}

/// A simulated device that is told the time.
struct Timed<D>(D, Box<dyn FnMut(u64)>);

impl<D: Device> Device for Timed<D> {
    fn tools(&self) -> &'static [Tool] {
        self.0.tools()
    }

    fn events(&self) -> &'static [Event] {
        self.0.events()
    }

    fn info(&self) -> (&'static str, &'static str) {
        self.0.info()
    }

    fn call<'a>(
        &mut self,
        tool: &str,
        args: &mut dyn Iterator<Item = (&'a str, ArgValue<'a>)>,
        meta: CallMeta,
        out: &mut dyn std::fmt::Write,
    ) -> Result<Outcome, CallError> {
        self.1(meta.now_ms);
        self.0.call(tool, args, meta, out)
    }

    fn jpeg(&self) -> Option<&[u8]> {
        self.0.jpeg()
    }

    fn poll(&mut self, now_ms: u64, out: &mut dyn std::fmt::Write) -> Option<&'static str> {
        self.1(now_ms);
        self.0.poll(now_ms, out)
    }
}

/// Its map is the longest reply of all devices.
#[test]
fn the_whiskers_map_fits_the_link() {
    let (room, sensor) = whiskers::sim::room();
    room.borrow_mut().wall_cm = Some(300.0);
    let time = room.clone();
    let device = Timed(
        whiskers::Whiskers::new(sensor),
        Box::new(move |now| {
            time.borrow_mut().now_ms = now;
        }),
    );
    let (rig, port) = port_of(device, room);
    let known = [EYE, (whiskers::TOOLS, whiskers::EVENTS)];
    let mut d = SerialDevice::connect(port, &known, Duration::from_millis(200)).unwrap();
    while rig.clock.get() < 1000 {
        d.poll(0, &mut String::new());
    }
    let mut out = String::new();
    d.call(
        "read_map",
        &mut std::iter::empty(),
        CallMeta::default(),
        &mut out,
    )
    .unwrap();
    let state: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(state["map_cm"].as_array().unwrap().len(), 8, "{state}");
    assert!(state["zones"].as_u64().unwrap() > 50, "{state}");
}

type CameraRig = (
    Rig<camera::sim::Room>,
    SerialDevice<FakePort<Timed<camera::Photographer<camera::sim::SimCamera>>>>,
);

fn camera() -> CameraRig {
    let (room, camera) = camera::sim::room();
    let time = room.clone();
    let device = Timed(
        camera::Photographer::new(camera),
        Box::new(move |now| {
            time.borrow_mut().now_ms = now;
        }),
    );
    let (rig, port) = port_of(device, room);
    let known = [EYE, (camera::TOOLS, &[][..])];
    let device = SerialDevice::connect(port, &known, Duration::from_millis(200));
    (rig, device.expect("connects"))
}

fn look(device: &mut impl Device) -> Result<Value, CallError> {
    let mut out = String::new();
    let size = [("size", ArgValue::Str("large"))];
    device.call("look", &mut size.into_iter(), CallMeta::default(), &mut out)?;
    Ok(serde_json::from_str(&out).unwrap())
}

#[test]
fn a_picture_arrives_in_pieces() {
    let (rig, mut d) = camera();
    let state = look(&mut d).unwrap();
    assert_eq!(state["width"], 640, "{state}");
    assert_eq!(d.jpeg(), Some(camera::sim::DESK));
    assert_eq!(rig.world.borrow().taken, [camera::Size::Large]);
    // It isn't there any more after the next call.
    let mut out = String::new();
    d.call(
        "read_state",
        &mut [].into_iter(),
        CallMeta::default(),
        &mut out,
    )
    .unwrap();
    assert_eq!(d.jpeg(), None);

    // And as MCP. The size of the last piece is a different one each time.
    let mut host = Host::new(d);
    for len in 0..3 {
        // With a comment, so that its size is a different one each time.
        let comment = [&[0xFF, 0xFE, 0, 2 + len][..], &vec![b'x'; len.into()]].concat();
        let mut scene = camera::sim::DESK.to_vec();
        scene.splice(2..2, comment);
        rig.world.borrow_mut().scene = Some(scene.clone());
        let reply = host
            .handle(&tools_call(1, "look", json!({}), json!({})), 0)
            .unwrap();
        let content = &reply["result"]["content"];
        assert_eq!(content.as_array().unwrap().len(), 2);
        assert_eq!(content[1]["type"], "image");
        assert_eq!(content[1]["mimeType"], "image/jpeg");
        let data = content[1]["data"].as_str().unwrap();
        assert_eq!(BASE64_STANDARD.decode(data).unwrap(), scene);
        assert_eq!(reply["result"]["structuredContent"]["height"], 480);
        assert_eq!(reply["result"]["isError"], false);
    }
}

#[test]
fn the_gateway_waits_for_a_picture() {
    let (rig, mut d) = camera();
    rig.world.borrow_mut().takes_ms = 500;
    look(&mut d).unwrap();
    assert_eq!(
        rig.world.borrow().taken.len(),
        1,
        "one picture for one call"
    );
    assert_eq!(d.jpeg(), Some(camera::sim::DESK));
}

/// An action isn't repeated behind the agent's back.
#[test]
fn only_reads_are_waited_for() {
    let (_, mut d) = connect();
    let mut set = |brightness| {
        let mut args = [("brightness", Int(brightness))].into_iter();
        d.call(
            "set_light",
            &mut args,
            CallMeta::default(),
            &mut String::new(),
        )
    };
    let result = (0..20).find_map(|i| set(i % 2 * 100).err());
    let deferred = matches!(result, Some(CallError::Policy(Decision::Deferred { .. })));
    assert!(deferred, "{result:?}");
}

#[test]
fn a_lost_piece_is_asked_for_again() {
    let (rig, mut d) = camera();
    for lost in 1..=10 {
        rig.lose_after.set(Some(lost));
        look(&mut d).unwrap();
        assert_eq!(rig.lose_after.get(), None);
        assert_eq!(d.jpeg(), Some(camera::sim::DESK));
    }
}

#[test]
fn a_picture_that_gets_lost_is_an_error() {
    let (rig, mut d) = camera();
    rig.world.borrow_mut().scene = None;
    assert_eq!(look(&mut d), Err(CallError::Transmit));
    rig.world.borrow_mut().scene = Some(camera::sim::DESK.to_vec());
    rig.mute.set(true);
    assert_eq!(look(&mut d), Err(CallError::Transmit));
    assert_eq!(d.jpeg(), None);
    rig.mute.set(false);
    look(&mut d).unwrap();
}
