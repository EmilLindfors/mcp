//! `extension/device.schema.json` against its examples and against what the
//! reference devices really send.

#[path = "common/json_host.rs"]
mod json_host;

use std::fs;
use std::path::Path;

use heatpump::{Command, HeatPump, IrError, IrSink};
use json_host::JsonHost;
use mcp_device::EXTENSION_ID;
use mcp_device::device::Device;
use mcp_rs::STATE_URI;
use mcp_rs::host::Host;
use rgb_light::RgbLight;
use rgb_light::sim::{Fault, room};
use serde_json::{Value, json};

fn schema() -> Value {
    serde_json::from_str(include_str!("../../../extension/device.schema.json")).unwrap()
}

fn errors(def: &str, value: &Value) -> Vec<String> {
    let mut schema = schema();
    assert!(schema["$defs"].get(def).is_some(), "no definition {def}");
    schema["$ref"] = format!("#/$defs/{def}").into();
    let validator = jsonschema::draft202012::new(&schema).unwrap();
    validator
        .iter_errors(value)
        .map(|e| e.to_string())
        .collect()
}

#[track_caller]
fn check(def: &str, value: &Value) {
    let e = errors(def, value);
    assert!(e.is_empty(), "{def}: {e:?}\n{value:#}");
    // The schema can't compare these names.
    if let Some(calibration) = value["calibration"].as_object() {
        for field in calibration.keys() {
            assert!(value.get(field).is_some(), "no field {field}: {value:#}");
        }
    }
}

#[test]
fn every_example_is_valid_and_every_place_has_one() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../extension/examples");
    let mut covered = vec![];
    for dir in fs::read_dir(root).unwrap() {
        let dir = dir.unwrap();
        let def = dir.file_name().into_string().unwrap();
        for file in fs::read_dir(dir.path()).unwrap() {
            let text = fs::read_to_string(file.unwrap().path()).unwrap();
            check(&def, &serde_json::from_str(&text).unwrap());
        }
        covered.push(def);
    }
    for def in schema()["$defs"].as_object().unwrap().keys() {
        // These two are covered as parts of ResultMeta and State.
        if def != "Outcome" && def != "Preview" {
            assert!(covered.contains(def), "no example for {def}");
        }
    }
}

#[test]
fn contradictions_and_misspellings_are_invalid() {
    let state = json!({"source": "commanded", "age_s": 0, "verification": "pending"});
    check("State", &state);
    check(
        "ResultMeta",
        &json!({"outcome": "rejected", "reason": "com.example/too-hot"}),
    );
    let with = |field: &str, value: Value| {
        let mut s = state.clone();
        s[field] = value;
        s
    };
    for (def, bad) in [
        ("RequestMeta", json!({"dry_run": true})),
        ("RequestMeta", json!({"dryRun": "true"})),
        ("RequestMeta", json!({"idempotencyKey": ""})),
        ("ToolMeta", json!({"dryRun": true})),
        ("ToolMeta", json!({"safety": "dangerous"})),
        (
            "ResultMeta",
            json!({"outcome": "deferred", "reason": "deferred"}),
        ),
        (
            "ResultMeta",
            json!({"outcome": "applied", "reason": "delivery_unknown"}),
        ),
        (
            "RequestMeta",
            json!({"dryRun": true, "idempotencyKey": "k"}),
        ),
        ("State", with("verification", json!("verified"))),
        (
            "State",
            with(
                "preview",
                json!({"admitted": true, "reason": "deferred", "retry_after_ms": 1, "would_set": {}}),
            ),
        ),
        (
            "State",
            with(
                "preview",
                json!({"admitted": false, "reason": "deferred", "would_set": {}}),
            ),
        ),
        ("State", with("calibration", json!({"ph": {}}))),
        (
            "State",
            with(
                "calibration",
                json!({"ph": {"status": "calibrated", "due": 20_840}}),
            ),
        ),
        (
            "State",
            with(
                "calibration",
                json!({"ph": {"status": "unknown", "due": "2027-01-21"}}),
            ),
        ),
        (
            "State",
            with(
                "calibration",
                json!({"ph": {"status": "calibrated", "points": ["7"]}}),
            ),
        ),
        (
            "State",
            with("calibration", json!({"ph": {"status": "good"}})),
        ),
        (
            "State",
            with("calibration", json!({"ph": {"status": "overdue"}})),
        ),
        (
            "State",
            with(
                "calibration",
                json!({"ph": {"status": "unknown", "at": "2026-12-22"}}),
            ),
        ),
        (
            "State",
            with(
                "calibration",
                json!({"ph": {"status": "uncalibrated", "points": [7]}}),
            ),
        ),
        (
            "State",
            with(
                "calibration",
                json!({"ph": {"status": "calibrated", "at": "22.12.2026"}}),
            ),
        ),
        (
            "State",
            with(
                "calibration",
                json!({"ph": {"status": "calibrated", "points": []}}),
            ),
        ),
        ("ResultMeta", json!({"dryRun": true, "outcome": "applied"})),
        ("ResultMeta", json!({"dryRun": false})),
        ("ResultMeta", json!({"outcome": "deferred"})),
        ("ResultMeta", json!({"outcome": "success"})),
        ("State", json!({"source": "commanded", "age_s": 0})),
        ("State", with("source", json!("sensor"))),
        ("State", with("preview", json!({"admitted": true}))),
        (
            "State",
            with("preview", json!({"admitted": false, "would_set": {}})),
        ),
    ] {
        assert!(!errors(def, &bad).is_empty(), "{def} accepts {bad}");
    }
}

#[test]
#[should_panic(expected = "no field ph")]
fn a_calibration_of_nothing_is_noticed() {
    let state = json!({
        "source": "measured", "age_s": 0, "verification": "unverified",
        "calibration": {"ph": {"status": "calibrated"}},
    });
    check("State", &state);
}

struct Session<D> {
    host: Host<D>,
    now: u64,
}

impl<D: Device> Session<D> {
    fn send(&mut self, method: &str, mut params: Value, controls: Option<Value>) -> Value {
        params["_meta"] = json!({
            "io.modelcontextprotocol/protocolVersion": "2026-07-28",
            "io.modelcontextprotocol/clientCapabilities": {
                "elicitation": {}, "extensions": {EXTENSION_ID: {}},
            },
        });
        if let Some(c) = controls {
            check("RequestMeta", &c);
            params["_meta"][EXTENSION_ID] = c;
        }
        let msg = json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params});
        let mut r = self.host.handle(&msg, self.now).unwrap();
        assert!(r.get("error").is_none(), "{r}");
        r["result"].take()
    }

    /// Call a tool and check the metadata, and the state if there is any.
    fn call(&mut self, name: &str, args: Value, controls: Value) -> Value {
        let params = json!({"name": name, "arguments": args});
        let r = self.send("tools/call", params, Some(controls));
        if r["resultType"] == "complete" {
            check("ResultMeta", &r["_meta"][EXTENSION_ID]);
        }
        if let Some(state) = r.get("structuredContent") {
            check("State", state);
        }
        r
    }

    fn ext(&mut self, name: &str, args: Value, controls: Value) -> Value {
        self.call(name, args, controls)["_meta"][EXTENSION_ID].take()
    }

    fn state(&mut self) -> Value {
        let r = self.send("resources/read", json!({"uri": STATE_URI}), None);
        let s = serde_json::from_str(r["contents"][0]["text"].as_str().unwrap()).unwrap();
        check("State", &s);
        s
    }

    fn definitions(&mut self) {
        let d = self.send("server/discover", json!({}), None);
        let settings = &d["capabilities"]["extensions"][EXTENSION_ID];
        check("ServerSettings", settings);
        assert_eq!(settings["stateResource"], STATE_URI);
        let list = self.send("tools/list", json!({}), None);
        for tool in list["tools"].as_array().unwrap() {
            let meta = &tool["_meta"][EXTENSION_ID];
            check("ToolMeta", meta);
            let preview = &tool["outputSchema"]["properties"]["preview"];
            assert_eq!(meta["dryRun"], preview.is_object(), "{tool:#}");
        }
        self.state();
    }

    /// Refusals, previews, retries and reads of a tool with a rate limit.
    fn exercise(&mut self, tool: &str, good: Value, bad: Value) {
        let dry = json!({"dryRun": true});
        let e = self.ext(tool, bad.clone(), json!({}));
        assert_eq!(e["outcome"], "rejected");
        assert!(e["reason"].is_string());
        let e = self.ext(tool, bad, dry.clone());
        assert_eq!(e["dryRun"], true);
        assert!(e["reason"].is_string() && e.get("outcome").is_none());

        self.now += 600_000;
        let key = json!({"idempotencyKey": "k"});
        let first = self.ext(tool, good.clone(), key.clone());
        let retry = self.ext(tool, good.clone(), key.clone());
        assert_eq!(first["outcome"], retry["outcome"]);
        let mut changed = good.clone();
        changed["for_min"] = 7.into();
        let e = self.ext(tool, changed, key);
        assert_eq!(e["reason"], "idempotency_key_reused");
        assert_eq!(e["outcome"], "rejected");

        let e = self.ext(tool, good.clone(), json!({}));
        assert_eq!(e["outcome"], "deferred", "too soon after the last call");
        let p = self.call(tool, good, dry.clone());
        assert_eq!(p["_meta"][EXTENSION_ID], dry);
        let preview = &p["structuredContent"]["preview"];
        assert_eq!(preview["admitted"], false);
        assert_eq!(preview["reason"], "deferred");
        assert!(preview["retry_after_ms"].as_u64().unwrap() > 0);
        assert_eq!(self.ext("read_state", json!({}), json!({})), json!({}));
    }
}

#[test]
fn the_light_conforms() {
    let (world, led, sensor) = room();
    let mut light = RgbLight::new(led, sensor);
    light.calibrate(&mut || {}).unwrap();
    let mut s = Session {
        host: Host::new(light),
        now: 0,
    };
    s.definitions();
    s.exercise(
        "set_light",
        json!({"brightness": 50}),
        json!({"brightness": 101}),
    );
    let r = s.call("strobe", json!({"rate_hz": 5, "count": 1}), json!({}));
    assert_eq!(r["resultType"], "input_required");
    world.borrow_mut().fault = Fault::DriverError;
    assert_eq!(
        s.ext("off", json!({}), json!({})),
        json!({"outcome": "failed", "reason": "transmit_failed"})
    );
}

#[test]
fn the_heat_pump_conforms() {
    struct Ir;
    impl IrSink for Ir {
        fn send(&mut self, _: &Command) -> Result<(), IrError> {
            Ok(())
        }
    }
    let mut s = Session {
        host: Host::new(HeatPump::new(Ir)),
        now: 0,
    };
    s.definitions();
    s.exercise(
        "set_climate",
        json!({"mode": "heat", "target": 21}),
        json!({"mode": "heat", "target": 21.5}),
    );
    assert_eq!(s.state()["verification"], "unverified");
    let e = s.ext("power_off", json!({}), json!({"dryRun": true}));
    assert_eq!(e["reason"], "dry_run_unsupported");
}

#[test]
fn the_ph_meter_conforms() {
    use atlas_ezo::sim::{Fault, bus};
    use mcp_device::device::CallMeta;
    use mcp_device::validate::ArgValue;
    use ph_meter::{Config, Memory, PhMeter, RECORD};
    use std::cell::Cell;

    thread_local! {
        static DAY: Cell<u64> = const { Cell::new(20_809) };
    }
    struct Forgetful;
    impl Memory for Forgetful {
        fn load(&mut self) -> [u8; RECORD] {
            [0; RECORD]
        }
        fn forget(&mut self) -> bool {
            true
        }
        fn save(&mut self, _: &[u8; RECORD]) {}
    }

    let (world, i2c) = bus(Fault::None);
    let config = Config {
        unix_time: || Some(DAY.get() * 86_400),
        calibrate_every_days: Some(30),
    };
    let mut s = Session {
        host: Host::new(PhMeter::new(i2c, Forgetful, config)),
        now: 0,
    };
    let wait = |s: &mut Session<_>, seconds: u64| {
        for _ in 0..seconds * 100 {
            s.now += 10;
            world.borrow_mut().now_ms = s.now;
            s.host.poll(s.now);
        }
    };
    wait(&mut s, 40);
    s.definitions();
    assert_eq!(s.state()["calibration"]["ph"]["status"], "uncalibrated");

    let point = json!({"point": "mid", "ph": 7});
    let r = s.call("calibrate", point, json!({}));
    assert_eq!(r["resultType"], "input_required");
    // As if a person had approved.
    let args = [
        ("point", ArgValue::Str("mid")),
        ("ph", ArgValue::Number(7.0)),
    ];
    let meta = CallMeta {
        now_ms: s.now,
        confirmed: true,
        ..CallMeta::default()
    };
    let mut started = String::new();
    s.host
        .device_mut()
        .call("calibrate", &mut args.into_iter(), meta, &mut started)
        .unwrap();
    let started = serde_json::from_str(&started).unwrap();
    check("State", &started);
    assert_eq!(started["calibration"]["ph"], json!({"status": "unknown"}));
    wait(&mut s, 5);
    let ph = s.state()["calibration"]["ph"].take();
    assert_eq!(
        ph,
        json!({"status": "calibrated", "at": "2026-12-22", "due": "2027-01-21", "points": [7]})
    );
    // Still good on the last day.
    DAY.set(20_809 + 30);
    assert_eq!(s.state()["calibration"]["ph"]["status"], "calibrated");
    DAY.set(20_809 + 31);
    assert_eq!(s.state()["calibration"]["ph"]["status"], "overdue");
}

#[test]
fn the_eye_conforms() {
    use spectral_eye::Eye;
    use spectral_eye::sim::{Object, room};

    let (world, sensor) = room();
    let mut s = Session {
        host: Host::new(Eye::new(sensor)),
        now: 0,
    };
    let wait = |s: &mut Session<_>| {
        for _ in 0..500 {
            s.now += 10;
            world.borrow_mut().now_ms = s.now;
            s.host.poll(s.now);
        }
    };
    wait(&mut s);
    s.definitions();
    for (point, object) in [("empty", None), ("white", Some(Object::White))] {
        world.borrow_mut().object = object;
        let params = json!({"name": "calibrate", "arguments": {"point": point}});
        let asked = s.send("tools/call", params.clone(), Some(json!({})));
        assert_eq!(asked["resultType"], "input_required");
        // The person approves.
        let mut params = params;
        let id = asked["inputRequests"]
            .as_object()
            .and_then(|requests| requests.keys().next())
            .unwrap();
        params["inputResponses"] = json!({id: {"action": "accept", "content": {"approve": true}}});
        params["requestState"] = asked["requestState"].clone();
        let started = s.send("tools/call", params, Some(json!({})));
        let meta = &started["_meta"][EXTENSION_ID];
        check("ResultMeta", meta);
        assert_eq!(meta["outcome"], "applied", "{started}");
        let state = &started["structuredContent"];
        check("State", state);
        assert_eq!(state["calibration"]["look"], json!({"status": "unknown"}));
        // The lamp is in use, so nothing can look.
        let e = s.ext("look", json!({}), json!({}));
        assert_eq!(e["reason"], "deferred");
        assert!(e["retryAfterMs"].as_u64().unwrap() > 0 && e.get("outcome").is_none());
        wait(&mut s);
    }
    world.borrow_mut().object = Some(Object::Red);
    // Looking is no action, so it has no outcome.
    assert_eq!(s.ext("look", json!({}), json!({})), json!({}));
    wait(&mut s);
    let state = s.state();
    assert_eq!(state["look"]["seen"], "object");
    assert_eq!(
        state["calibration"]["look"],
        json!({"status": "calibrated", "points": [0, 100]})
    );
}

#[test]
fn the_whiskers_conform() {
    use whiskers::Whiskers;
    use whiskers::sim::{OBJECT, room};

    let (world, sensor) = room();
    let mut s = Session {
        host: Host::new(Whiskers::new(sensor)),
        now: 0,
    };
    let wait = |s: &mut Session<_>| {
        for _ in 0..500 {
            s.now += 10;
            world.borrow_mut().now_ms = s.now;
            s.host.poll(s.now);
        }
    };
    wait(&mut s);
    s.definitions();
    assert_eq!(s.state()["feels"], "something");
    let tools = s.send("tools/list", json!({}), None);
    for tool in tools["tools"].as_array().unwrap() {
        let params = json!({"name": tool["name"], "arguments": {}});
        let result = s.send("tools/call", params, Some(json!({})));
        let state = &result["structuredContent"];
        check("State", state);
        jsonschema::validate(&tool["outputSchema"], state).unwrap();
    }
    let page = s.send("events/poll", json!({"name": "something_moved"}), None);
    world.borrow_mut().object = Some(OBJECT);
    wait(&mut s);
    let params = json!({"name": "something_moved", "cursor": page["cursor"]});
    let page = s.send("events/poll", params, None);
    assert_eq!(page["events"][0]["data"]["change"], "closer", "{page}");
    // Without a sensor, there is no state, and waiting for an event would be in vain.
    world.borrow_mut().fault = whiskers::sim::Fault::NoAnswer;
    wait(&mut s);
    let params = json!({"name": "something_moved", "_meta": {
        "io.modelcontextprotocol/protocolVersion": "2026-07-28",
        "io.modelcontextprotocol/clientCapabilities": {},
    }});
    let poll = json!({"jsonrpc": "2.0", "id": 1, "method": "events/poll", "params": params});
    let reply = s.host.handle(&poll, s.now).unwrap();
    assert_eq!(reply["error"]["code"], -32603, "{reply}");
}

#[test]
fn the_camera_conforms() {
    let (world, camera) = camera::sim::room();
    let mut s = Session {
        host: Host::new(camera::Photographer::new(camera)),
        now: 0,
    };
    s.definitions();
    let tools = s.send("tools/list", json!({}), None);
    for scene in [Some(camera::sim::DESK.to_vec()), None] {
        let works = scene.is_some();
        world.borrow_mut().scene = scene;
        for tool in tools["tools"].as_array().unwrap() {
            let params = json!({"name": tool["name"], "arguments": {}});
            let result = s.send("tools/call", params, Some(json!({})));
            let looks = tool["name"] == "look";
            assert_eq!(result["isError"], looks && !works, "{result}");
            if result["isError"] == false {
                let state = &result["structuredContent"];
                check("State", state);
                jsonschema::validate(&tool["outputSchema"], state).unwrap();
            }
            let pictures = usize::from(looks && works);
            let content = result["content"].as_array().unwrap();
            assert_eq!(content.len(), 1 + pictures);
        }
    }
    assert_eq!(s.state()["status"], "no_answer");
}
