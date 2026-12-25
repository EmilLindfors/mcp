//! What the server adds to a device. The rules for tools, confirmations and
//! controls are tested with the real devices in `rgb-light` and `heatpump`.

use core::fmt::Write;

use base64::prelude::*;
use mcp_device::device::{CallError, CallMeta, Device};
use mcp_device::guard::Decision;
use mcp_device::{ArgValue, Outcome, SafetyClass, Tool};
use mcp_rs::Server;
use serde_json::{Value, json};

static TOOLS: [Tool; 3] = [
    Tool::observe("read_state", "State", "Read."),
    Tool {
        safety: SafetyClass::Adjust,
        ..Tool::observe("act", "Act", "Act.")
    },
    Tool {
        safety: SafetyClass::Hazardous,
        ..Tool::observe("danger", "Danger", "Act dangerously.")
    },
];

/// Writes whatever it's told to, and may have a picture.
struct Fake(&'static str, Option<&'static [u8]>, Option<&'static [u8]>);

impl Device for Fake {
    fn tools(&self) -> &'static [Tool] {
        &TOOLS
    }

    fn info(&self) -> (&'static str, &'static str) {
        ("a \"fake\"", "1")
    }

    fn call<'a>(
        &mut self,
        tool: &str,
        _: &mut dyn Iterator<Item = (&'a str, ArgValue<'a>)>,
        meta: CallMeta,
        out: &mut dyn Write,
    ) -> Result<Outcome, CallError> {
        if tool == "danger" && !meta.confirmed {
            return Err(CallError::Policy(Decision::NeedsConfirmation));
        }
        let _ = out.write_str(self.0);
        Ok(Outcome::Applied)
    }

    fn jpeg(&self) -> Option<&[u8]> {
        self.1
    }

    fn previous_jpeg(&self) -> Option<&[u8]> {
        self.2
    }

    fn poll(&mut self, _: u64, _: &mut dyn Write) -> Option<&'static str> {
        None
    }
}

fn server(state: &'static str) -> Server<Fake> {
    // Not random, but different each time.
    fn count(bytes: &mut [u8]) {
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        bytes[..8].copy_from_slice(&n.to_le_bytes());
    }
    Server::new(Fake(state, None, None), count)
}

fn send(server: &mut Server<Fake>, method: &str, mut params: Value, room: usize) -> Value {
    params["_meta"] = json!({
        "io.modelcontextprotocol/protocolVersion": "2026-07-28",
        "io.modelcontextprotocol/clientCapabilities": {"elicitation": {}},
    });
    let message = json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params});
    let mut state = vec![0; room];
    let message = message.to_string();
    let reply = server.handle(message.as_bytes(), None, 0, &mut state);
    serde_json::from_str(&reply.expect("a reply").to_string()).expect("JSON")
}

/// The action may have happened, so it's neither a success nor a failure.
#[test]
fn an_action_without_a_usable_state_is_unknown() {
    for (state, room) in [
        (r#"{"level":NaN}"#, 100),
        (r#"{"level":1"#, 100),
        (r#"[1]"#, 100),
        ("", 100),
        (r#"{"level":1}"#, 10),
    ] {
        let reply = send(
            &mut server(state),
            "tools/call",
            json!({"name": "act"}),
            room,
        );
        let result = &reply["result"];
        assert_eq!(result["isError"], true, "{state}");
        assert_eq!(
            result["_meta"]["no.lindfors/device"],
            json!({"outcome": "unknown", "reason": "delivery_unknown"}),
            "{state}"
        );
        let uri = json!({"uri": "device://local/state"});
        let reply = send(&mut server(state), "resources/read", uri, room);
        assert_eq!(reply["error"]["code"], -32603, "{state}");
    }
    let reply = send(
        &mut server(r#"{"level":1}"#),
        "tools/call",
        json!({"name": "act"}),
        11,
    );
    assert_eq!(reply["result"]["structuredContent"], json!({"level": 1}));
}

#[test]
fn only_the_newest_questions_stay_open() {
    let mut server = server("{}");
    let mut ask = || {
        let reply = send(&mut server, "tools/call", json!({"name": "danger"}), 100);
        reply["result"]["requestState"].clone()
    };
    let states: Vec<_> = (0..5).map(|_| ask()).collect();
    let mut answer = |state: &Value| {
        let accept = json!({"action": "accept", "content": {"approve": true}});
        let params = json!({
            "name": "danger", "requestState": state, "inputResponses": {"confirm": accept},
        });
        send(&mut server, "tools/call", params, 100)["result"]["resultType"].clone()
    };
    for state in &states[1..] {
        assert_eq!(answer(state), "complete");
    }
    // Asked again.
    assert_eq!(answer(&states[0]), "input_required");
}

#[test]
fn a_device_name_is_escaped() {
    let reply = send(&mut server("{}"), "server/discover", json!({}), 100);
    let result = &reply["result"];
    let info = &result["_meta"]["io.modelcontextprotocol/serverInfo"];
    assert_eq!(info["name"], "a \"fake\"");
    assert!(
        result["instructions"]
            .as_str()
            .unwrap()
            .contains("'a \"fake\"'")
    );
}

#[test]
fn a_control_that_isnt_understood_stops_the_action() {
    let act = |controls: &str| {
        let message = format!(
            r#"{{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{{"name":"act","_meta":{{"io.modelcontextprotocol/protocolVersion":"2026-07-28","io.modelcontextprotocol/clientCapabilities":{{}},"no.lindfors/device":{controls}}}}}}}"#
        );
        let mut state = [0; 100];
        let mut server = server("{}");
        let reply = server.handle(message.as_bytes(), None, 0, &mut state);
        let reply: Value = serde_json::from_str(&reply.unwrap().to_string()).unwrap();
        reply["error"]["code"].as_i64()
    };
    assert_eq!(act("{}"), None);
    assert_eq!(act(r#"{"idempotencyKey":"a"}"#), None);
    for (controls, code) in [
        (r#"{"dry_run":true}"#, -32602),
        (r#"{"dryrun":true}"#, -32602),
        (r#"{"dryRun":"true"}"#, -32602),
        (r#"{"dryRun":null}"#, -32602),
        (r#"{"idempotencyKey":""}"#, -32602),
        (r#"{"idempotencyKey":1}"#, -32602),
        (r#"{"dryRun":true,"idempotencyKey":"a"}"#, -32602),
        ("null", -32602),
        ("[]", -32602),
        (r#"{"dryRun":true,"dryRun":false}"#, -32700),
    ] {
        assert_eq!(act(controls), Some(code), "{controls}");
    }
}

#[test]
fn a_message_of_another_kind_is_refused() {
    for (message, code) in [
        (r#"{"id":1,"method":"ping"}"#, -32600),
        (r#"{"jsonrpc":"1.0","id":1,"method":"ping"}"#, -32600),
        (r#"{"jsonrpc":2.0,"id":1,"method":"ping"}"#, -32600),
        (r#"{"jsonrpc":"2.0","id":null,"method":"ping"}"#, -32600),
        (r#"{"jsonrpc":"2.0","id":1.5,"method":"ping"}"#, -32600),
        (r#"{"jsonrpc":"2.0","id":1}"#, -32600),
    ] {
        let mut server = server("{}");
        let reply = server.handle(message.as_bytes(), None, 0, &mut []);
        let reply: Value = serde_json::from_str(&reply.unwrap().to_string()).unwrap();
        assert_eq!(reply["error"]["code"], code, "{message}");
    }
}

/// With the examples of RFC 4648.
#[test]
fn a_picture_follows_the_state() {
    let pictures = [
        ("", ""),
        ("f", "Zg=="),
        ("fo", "Zm8="),
        ("foo", "Zm9v"),
        ("foob", "Zm9vYg=="),
        ("fooba", "Zm9vYmE="),
        ("foobar", "Zm9vYmFy"),
    ];
    let state = r#"{"width":1}"#;
    for (picture, text) in pictures {
        let mut s = server(state);
        s.device_mut().1 = Some(picture.as_bytes());
        let room = state.len() + picture.len();
        let act = json!({"name": "act"});
        let result = send(&mut s, "tools/call", act.clone(), room)["result"].clone();
        assert_eq!(
            result["content"],
            json!([
                {"type": "text", "text": state},
                {"type": "image", "mimeType": "image/jpeg", "data": text},
            ])
        );
        assert_eq!(result["structuredContent"], json!({"width": 1}));
        // Half a picture would be worse than none.
        let result = send(&mut s, "tools/call", act, room - 1)["result"].clone();
        assert_eq!(result["isError"], true, "{result}");
        assert_eq!(result["content"].as_array().unwrap().len(), 1);
    }

    // With the one before.
    let mut s = server(state);
    s.device_mut().1 = Some(b"foo");
    s.device_mut().2 = Some(b"foobar");
    let act = json!({"name": "act"});
    let result = send(&mut s, "tools/call", act.clone(), state.len() + 9)["result"].clone();
    assert_eq!(
        result["content"],
        json!([
            {"type": "text", "text": state},
            {"type": "image", "mimeType": "image/jpeg", "data": "Zm9v"},
            {"type": "text", "text": "The previous picture:"},
            {"type": "image", "mimeType": "image/jpeg", "data": "Zm9vYmFy"},
        ])
    );
    let result = send(&mut s, "tools/call", act, state.len() + 8)["result"].clone();
    assert_eq!(result["isError"], true);

    let all: Vec<u8> = (0..=255).cycle().take(1000).collect();
    let mut s = server(state);
    s.device_mut().1 = Some(all.clone().leak());
    let result = send(&mut s, "tools/call", json!({"name": "act"}), 2000);
    let data = result["result"]["content"][1]["data"].as_str().unwrap();
    assert_eq!(BASE64_STANDARD.decode(data).unwrap(), all);
}
