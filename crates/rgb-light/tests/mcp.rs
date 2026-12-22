//! MCP protocol behaviour of `mcp_rs`, driven with the simulated light.

#[path = "../../mcp_rs/tests/common/json_host.rs"]
mod json_host;

use json_host::JsonHost;
use mcp_device::EXTENSION_ID;
use mcp_rs::host::Host;
use rgb_light::RgbLight;
use rgb_light::sim::{Room, SimLed, SimSensor, room};
use serde_json::{Value, json};

type H = Host<RgbLight<SimLed, SimSensor>>;

fn host() -> (Room, H) {
    let (world, led, sensor) = room();
    let mut light = RgbLight::new(led, sensor);
    light.calibrate(&mut || {}).unwrap();
    (world, Host::new(light))
}

fn modern_meta(elicitation: bool) -> Value {
    let caps = if elicitation {
        json!({"elicitation": {"form": {}}})
    } else {
        json!({})
    };
    json!({
        "io.modelcontextprotocol/protocolVersion": "2026-07-28",
        "io.modelcontextprotocol/clientInfo": {"name": "test", "version": "0"},
        "io.modelcontextprotocol/clientCapabilities": caps,
    })
}

fn req(id: u64, method: &str, params: Value) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params})
}

fn call_params(name: &str, args: Value, meta: Value) -> Value {
    json!({"name": name, "arguments": args, "_meta": meta})
}

#[test]
fn legacy_session() {
    let (_, mut h) = host();
    let r = h.handle(&req(1, "initialize", json!({"protocolVersion": "2025-11-25", "capabilities": {}, "clientInfo": {"name": "old", "version": "1"}})), 0).unwrap();
    assert_eq!(r["result"]["protocolVersion"], "2025-11-25");
    assert!(
        h.handle(
            &json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
            0
        )
        .is_none()
    );

    let list = h.handle(&req(2, "tools/list", json!({})), 0).unwrap();
    let tools = list["result"]["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 5);
    assert!(
        list["result"].get("resultType").is_none(),
        "legacy results don't carry resultType"
    );

    let r = h
        .handle(
            &req(
                3,
                "tools/call",
                json!({"name": "set_light", "arguments": {"brightness": 50, "kelvin": 3000}}),
            ),
            0,
        )
        .unwrap();
    assert_eq!(r["result"]["isError"], false);
    assert_eq!(r["result"]["structuredContent"]["on"], true);
    assert_eq!(r["result"]["_meta"][EXTENSION_ID]["outcome"], "applied");

    // Legacy clients can't be asked for confirmation.
    let r = h
        .handle(
            &req(
                4,
                "tools/call",
                json!({"name": "strobe", "arguments": {"rate_hz": 5, "count": 2}}),
            ),
            0,
        )
        .unwrap();
    assert_eq!(r["result"]["isError"], true);
    assert_eq!(
        r["result"]["_meta"][EXTENSION_ID]["reason"],
        "needs_confirmation"
    );
}

#[test]
fn modern_discover_and_versions() {
    let (_, mut h) = host();
    let r = h
        .handle(
            &req(1, "server/discover", json!({"_meta": modern_meta(false)})),
            0,
        )
        .unwrap();
    assert_eq!(r["result"]["resultType"], "complete");
    assert_eq!(r["result"]["supportedVersions"][0], "2026-07-28");
    assert!(
        r["result"]["capabilities"]["extensions"]
            .get(EXTENSION_ID)
            .is_some()
    );
    assert_eq!(
        r["result"]["_meta"]["io.modelcontextprotocol/serverInfo"]["name"],
        "rgb-light"
    );

    let mut meta = modern_meta(false);
    meta["io.modelcontextprotocol/protocolVersion"] = "1900-01-01".into();
    let r = h
        .handle(&req(2, "tools/list", json!({"_meta": meta})), 0)
        .unwrap();
    assert_eq!(r["error"]["code"], -32022);
    assert_eq!(r["error"]["data"]["requested"], "1900-01-01");

    let r = h
        .handle(
            &req(3, "tools/list", json!({"_meta": modern_meta(false)})),
            0,
        )
        .unwrap();
    assert_eq!(r["result"]["resultType"], "complete");
    assert_eq!(r["result"]["ttlMs"], 3_600_000);

    let r = h.handle(&req(4, "nope", json!({})), 0).unwrap();
    assert_eq!(r["error"]["code"], -32601);
}

#[test]
fn tool_errors_and_rejections() {
    let (_, mut h) = host();
    let m = modern_meta(false);
    let r = h
        .handle(
            &req(
                1,
                "tools/call",
                call_params("teleport", json!({}), m.clone()),
            ),
            0,
        )
        .unwrap();
    assert_eq!(r["error"]["code"], -32602);

    let r = h
        .handle(
            &req(
                2,
                "tools/call",
                call_params("set_light", json!({"brightness": "nan"}), m.clone()),
            ),
            0,
        )
        .unwrap();
    assert_eq!(r["result"]["isError"], true);
    assert_eq!(
        r["result"]["content"][0]["text"],
        "rejected: type (brightness)"
    );
    assert_eq!(r["result"]["_meta"][EXTENSION_ID]["outcome"], "rejected");

    let r = h
        .handle(
            &req(
                3,
                "tools/call",
                call_params("set_light", json!({"brightness": [1, 2]}), m.clone()),
            ),
            0,
        )
        .unwrap();
    assert_eq!(r["result"]["isError"], true);

    h.handle(
        &req(
            4,
            "tools/call",
            call_params("set_light", json!({"brightness": 10}), m.clone()),
        ),
        1_000,
    )
    .unwrap();
    let r = h
        .handle(
            &req(
                5,
                "tools/call",
                call_params("set_light", json!({"brightness": 20}), m),
            ),
            1_040,
        )
        .unwrap();
    assert_eq!(r["result"]["_meta"][EXTENSION_ID]["outcome"], "deferred");
    assert_eq!(r["result"]["_meta"][EXTENSION_ID]["retryAfterMs"], 60);
}

fn strobe(id: u64, rate: f64, extra: Value) -> Value {
    let mut p = call_params(
        "strobe",
        json!({"rate_hz": rate, "count": 3}),
        modern_meta(true),
    );
    for (k, v) in extra.as_object().unwrap() {
        p[k] = v.clone();
    }
    req(id, "tools/call", p)
}

#[test]
fn hazardous_tool_confirmation_round_trip() {
    let (world, mut h) = host();
    let first = h.handle(&strobe(1, 6.0, json!({})), 0).unwrap();
    let res = &first["result"];
    assert_eq!(res["resultType"], "input_required");
    assert_eq!(
        res["inputRequests"]["confirm"]["method"],
        "elicitation/create"
    );
    assert_eq!(res["inputRequests"]["confirm"]["params"]["mode"], "form");
    let state = res["requestState"].as_str().unwrap().to_string();
    let writes = world.borrow().writes;

    let accept = json!({"confirm": {"action": "accept", "content": {"approve": true}}});
    let decline = json!({"confirm": {"action": "decline"}});

    // Declining ends this challenge. A new request gets a fresh one.
    let r = h
        .handle(
            &strobe(
                2,
                6.0,
                json!({"inputResponses": decline, "requestState": state}),
            ),
            1_000,
        )
        .unwrap();
    assert_eq!(
        r["result"]["_meta"][EXTENSION_ID]["reason"],
        "confirmation_declined"
    );
    let new = h.handle(&strobe(2, 6.0, json!({})), 1_000).unwrap();
    let state = new["result"]["requestState"].as_str().unwrap();

    // Accepted, but for different arguments than were approved: asked again.
    let r = h
        .handle(
            &strobe(
                3,
                10.0,
                json!({"inputResponses": accept, "requestState": state}),
            ),
            1_000,
        )
        .unwrap();
    assert_eq!(r["result"]["resultType"], "input_required");

    // Tampered state: asked again.
    let forged = format!(
        "{}{}",
        &state[..state.len() - 1],
        if state.ends_with('0') { 1 } else { 0 }
    );
    let r = h
        .handle(
            &strobe(
                4,
                6.0,
                json!({"inputResponses": accept, "requestState": forged}),
            ),
            1_000,
        )
        .unwrap();
    assert_eq!(r["result"]["resultType"], "input_required");

    // Expired (5 minute TTL): asked again.
    let r = h
        .handle(
            &strobe(
                5,
                6.0,
                json!({"inputResponses": accept, "requestState": state}),
            ),
            6 * 60_000,
        )
        .unwrap();
    assert_eq!(r["result"]["resultType"], "input_required");
    assert_eq!(world.borrow().writes, writes, "no flashing so far");

    // Accepted, same arguments, in time: runs.
    let r = h
        .handle(
            &strobe(
                6,
                6.0,
                json!({"inputResponses": accept, "requestState": state}),
            ),
            2_000,
        )
        .unwrap();
    assert_eq!(r["result"]["resultType"], "complete");
    assert_eq!(r["result"]["structuredContent"]["effect"], "strobe");

    // Without elicitation support the modern client gets a tool error instead.
    let mut p = call_params(
        "strobe",
        json!({"rate_hz": 6, "count": 3}),
        modern_meta(false),
    );
    p["requestState"] = state.into();
    let r = h.handle(&req(7, "tools/call", p), 60_000).unwrap();
    assert_eq!(r["result"]["isError"], true);
}

#[test]
fn idempotency_key_and_dry_run_via_meta() {
    let (world, mut h) = host();
    let mut meta = modern_meta(false);
    meta[EXTENSION_ID] = json!({"idempotencyKey": "turn-7"});
    let call = |id| {
        req(
            id,
            "tools/call",
            call_params(
                "set_light",
                json!({"brightness": 70, "hue": 30}),
                meta.clone(),
            ),
        )
    };
    h.handle(&call(1), 0).unwrap();
    let writes = world.borrow().writes;
    let r = h.handle(&call(2), 20).unwrap();
    assert_eq!(r["result"]["isError"], false, "replayed, not rate-limited");
    assert_eq!(world.borrow().writes, writes, "not driven twice");

    let mut dry = modern_meta(false);
    dry[EXTENSION_ID] = json!({"dryRun": true});
    let r = h
        .handle(
            &req(
                3,
                "tools/call",
                call_params("set_light", json!({"brightness": 5}), dry),
            ),
            5_000,
        )
        .unwrap();
    let preview = &r["result"]["structuredContent"];
    assert_eq!(preview["preview"]["admitted"], true);
    let list = h.handle(&req(4, "tools/list", json!({})), 5_000).unwrap();
    let tool = list["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["name"] == "set_light")
        .unwrap();
    for field in tool["outputSchema"]["required"].as_array().unwrap() {
        assert!(
            preview.get(field.as_str().unwrap()).is_some(),
            "missing {field}"
        );
    }
    assert_eq!(preview["brightness"], 70);
    assert_eq!(preview["preview"]["would_set"]["brightness"], 5);
    assert_eq!(r["result"]["_meta"][EXTENSION_ID]["dryRun"], true);
    assert_eq!(world.borrow().writes, writes);
}

#[test]
fn poll_surfaces_device_events() {
    let (world, mut h) = host();
    world.borrow_mut().fault = rgb_light::sim::Fault::Unplugged;
    h.handle(
        &req(
            1,
            "tools/call",
            call_params("set_light", json!({"brightness": 100}), modern_meta(false)),
        ),
        0,
    )
    .unwrap();
    let mut events = vec![];
    for t in (0..1_000).step_by(10) {
        if let Some((name, payload)) = h.event(t) {
            events.push((name, payload));
        }
    }
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].0, "mismatch");
    assert_eq!(events[0].1["state"]["verification"], "mismatch");
}

#[test]
fn legacy_state_resource_and_unknown_uris() {
    let (world, mut h) = host();
    let writes = world.borrow().writes;
    let init = h
        .handle(
            &req(1, "initialize", json!({"protocolVersion":"2025-11-25"})),
            0,
        )
        .unwrap();
    assert!(init["result"]["capabilities"]["resources"].is_object());
    let list = h.handle(&req(2, "resources/list", json!({})), 0).unwrap();
    let uri = &list["result"]["resources"][0]["uri"];
    assert_eq!(uri, "device://local/state");
    let r = h
        .handle(&req(3, "resources/read", json!({"uri":uri})), 0)
        .unwrap();
    assert!(r["result"]["contents"][0]["text"].is_string());
    assert!(r["result"].get("resultType").is_none());
    assert!(r["result"].get("ttlMs").is_none());
    let missing = h
        .handle(
            &req(4, "resources/read", json!({"uri":"device://local/strobe"})),
            0,
        )
        .unwrap();
    assert_eq!(missing["error"]["code"], -32002);
    assert_eq!(world.borrow().writes, writes);
}

#[test]
fn confirmation_is_single_use_and_bound_to_call_controls() {
    let (world, mut h) = host();
    let first = h.handle(&strobe(1, 6.0, json!({})), 0).unwrap();
    let retry = strobe(
        2,
        6.0,
        json!({
            "requestState":first["result"]["requestState"],
            "inputResponses":{"confirm":{"action":"accept","content":{"approve":true}}}
        }),
    );
    let mut changed = retry.clone();
    changed["params"]["_meta"][EXTENSION_ID] = json!({"idempotencyKey":"second"});
    let r = h.handle(&changed, 10).unwrap();
    assert_eq!(r["result"]["resultType"], "input_required");
    let r = h.handle(&retry, 20).unwrap();
    assert_eq!(r["result"]["structuredContent"]["effect"], "strobe");
    let writes = world.borrow().writes;
    let r = h.handle(&retry, 20_000).unwrap();
    assert_eq!(r["result"]["resultType"], "input_required");
    assert_eq!(world.borrow().writes, writes);
}

#[test]
fn modern_requests_validate_context_before_calling_hardware() {
    let (world, mut h) = host();
    let writes = world.borrow().writes;
    let version = "io.modelcontextprotocol/protocolVersion";
    let info = "io.modelcontextprotocol/clientInfo";
    let caps = "io.modelcontextprotocol/clientCapabilities";
    for (field, invalid) in [
        (version, json!(42)),
        (info, json!({"name":"test"})),
        (caps, json!(null)),
    ] {
        let mut metadata = modern_meta(false);
        metadata[field] = invalid;
        let params = call_params("set_light", json!({"brightness":100}), metadata);
        let r = h.handle(&req(1, "tools/call", params), 0).unwrap();
        assert_eq!(r["error"]["code"], -32602, "{r}");
    }
    let r = h.handle(&req(2, "server/discover", json!({})), 0).unwrap();
    assert_eq!(r["error"]["code"], -32602, "{r}");
    let mut metadata = modern_meta(false);
    metadata.as_object_mut().unwrap().remove(info);
    let r = h
        .handle(&req(3, "tools/list", json!({"_meta":metadata})), 0)
        .unwrap();
    assert!(r.get("result").is_some(), "clientInfo is optional: {r}");
    let mut metadata = modern_meta(false);
    metadata[version] = json!("1900-01-01");
    let r = h
        .handle(&req(3, "ping", json!({"_meta":metadata})), 0)
        .unwrap();
    assert_eq!(r["error"]["code"], -32022, "{r}");
    assert_eq!(world.borrow().writes, writes);
}

#[test]
fn url_only_elicitation_cannot_approve_a_form() {
    let (world, mut h) = host();
    let writes = world.borrow().writes;
    let first = h.handle(&strobe(1, 6.0, json!({})), 0).unwrap();
    let mut retry = strobe(
        2,
        6.0,
        json!({
            "requestState":first["result"]["requestState"],
            "inputResponses":{"confirm":{"action":"accept","content":{"approve":true}}}
        }),
    );
    retry["params"]["_meta"]["io.modelcontextprotocol/clientCapabilities"] =
        json!({"elicitation":{"url":{}}});
    let r = h.handle(&retry, 10).unwrap();
    assert_eq!(
        r["result"]["_meta"][EXTENSION_ID]["reason"], "needs_confirmation",
        "{r}"
    );
    assert_eq!(world.borrow().writes, writes);
}

#[test]
fn a_retry_without_an_answer_is_asked_again() {
    let (world, mut h) = host();
    let writes = world.borrow().writes;
    let first = h.handle(&strobe(1, 6.0, json!({})), 0).unwrap();
    let state = &first["result"]["requestState"];
    let again = h
        .handle(&strobe(2, 6.0, json!({"requestState": state})), 10)
        .unwrap();
    assert_eq!(again["result"]["resultType"], "input_required", "{again}");
    let cancel = json!({
        "requestState": again["result"]["requestState"],
        "inputResponses": {"confirm": {"action": "cancel"}},
    });
    let r = h.handle(&strobe(3, 6.0, cancel), 20).unwrap();
    assert_eq!(
        r["result"]["_meta"][EXTENSION_ID]["reason"],
        "confirmation_declined"
    );
    assert_eq!(world.borrow().writes, writes);
}

#[test]
fn invalid_requests_are_protocol_errors() {
    let (_, mut h) = host();
    let mut meta = modern_meta(false);
    let unknown = call_params("no_such_tool", json!({"x": []}), meta.clone());
    meta[EXTENSION_ID] = json!({"dryRun": true, "idempotencyKey": "k"});
    let both = call_params("set_light", json!({"brightness": 5}), meta);
    for params in [unknown, both] {
        let r = h.handle(&req(1, "tools/call", params), 0).unwrap();
        assert_eq!(r["error"]["code"], -32602, "{r}");
    }
}

#[test]
fn a_late_no_is_still_a_no() {
    let (_, mut h) = host();
    let first = h.handle(&strobe(1, 6.0, json!({})), 0).unwrap();
    let answer = |action: &str| {
        json!({
            "requestState": first["result"]["requestState"],
            "inputResponses": {"confirm": {"action": action, "content": {"approve": true}}},
        })
    };
    let late = 3_600_000;
    let r = h.handle(&strobe(2, 6.0, answer("decline")), late).unwrap();
    assert_eq!(
        r["result"]["_meta"][EXTENSION_ID]["reason"],
        "confirmation_declined"
    );
    let r = h.handle(&strobe(3, 6.0, answer("accept")), late).unwrap();
    assert_eq!(
        r["result"]["resultType"], "input_required",
        "a late yes isn't"
    );
}
