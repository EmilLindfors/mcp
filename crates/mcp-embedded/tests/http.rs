//! Requests as they arrive on a socket, for a simulated light.

use mcp_device::device::Device;
use mcp_embedded::http::{Config, Progress, Receiver, answer, refuse};
use mcp_embedded::{Server, fill, length};
use rgb_light::RgbLight;
use rgb_light::sim::{Room, SimLed, SimSensor, room};
use serde_json::{Value, json};

const TOKEN: &str = "correct horse battery staple";
const CONFIG: Config = Config {
    path: "/mcp",
    token: TOKEN,
};

type Light = Server<RgbLight<SimLed, SimSensor>>;

fn light() -> (Room, Light) {
    let (world, led, sensor) = room();
    let mut light = RgbLight::new(led, sensor);
    light.calibrate(&mut || {}).unwrap();
    (world, Server::new(light, |bytes| bytes.fill(7)))
}

/// Send in pieces of `step` bytes. Returns the status and the body.
fn send(server: &mut Light, request: &str, step: usize) -> (u16, Value) {
    let mut receiver = Receiver::<2048>::new();
    let mut rest = request.as_bytes();
    let response = loop {
        assert!(
            !rest.is_empty(),
            "wants more than the whole request:\n{request}"
        );
        let space = receiver.space();
        let n = step.min(rest.len()).min(space.len());
        assert!(n > 0, "no space, but wants more");
        space[..n].copy_from_slice(&rest[..n]);
        rest = &rest[n..];
        match receiver.received(n, &CONFIG) {
            Progress::More => {}
            Progress::Ready => break answer(server, &receiver, 0, &mut [0; 1024]).to_string(),
            Progress::Refused(status) => break refuse(status).to_string(),
        }
    };
    parse(&response)
}

fn parse(response: &str) -> (u16, Value) {
    let (head, body) = response.split_once("\r\n\r\n").unwrap();
    let status = head.split(' ').nth(1).unwrap().parse().unwrap();
    let length = head
        .lines()
        .find_map(|l| l.strip_prefix("Content-Length: "))
        .unwrap();
    assert_eq!(length.parse(), Ok(body.len()), "{response}");
    assert!(head.contains("\r\nConnection: close"));
    let body = match body {
        "" => Value::Null,
        body => serde_json::from_str(body).unwrap(),
    };
    (status, body)
}

const META: &str = r#""_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28","io.modelcontextprotocol/clientCapabilities":{}}"#;

fn on() -> String {
    format!(
        r#"{{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{{"name":"set_light","arguments":{{"brightness":50}},{META}}}}}"#
    )
}

/// A correct request to turn on the light, with `replace` made in its head.
fn post(replace: &[(&str, &str)]) -> String {
    with_body(&on(), replace)
}

fn with_body(body: &str, replace: &[(&str, &str)]) -> String {
    let mut head = format!(
        "POST /mcp HTTP/1.1\r\nHost: light.local\r\nAuthorization: Bearer {TOKEN}\r\n\
         Content-Type: application/json\r\nAccept: application/json, text/event-stream\r\n\
         MCP-Protocol-Version: 2026-07-28\r\nMcp-Method: tools/call\r\nMcp-Name: set_light\r\n\
         Content-Length: {}\r\n",
        body.len()
    );
    for (from, to) in replace {
        assert!(head.contains(from), "{from}");
        head = head.replace(from, to);
    }
    format!("{head}\r\n{body}")
}

#[test]
fn a_request_can_arrive_in_any_pieces() {
    for step in [1, 2, 3, 5, 64, 4096] {
        let (world, mut server) = light();
        let writes = world.borrow().writes;
        let (status, body) = send(&mut server, &post(&[]), step);
        assert_eq!(status, 200);
        assert_eq!(body["result"]["structuredContent"]["brightness"], 50);
        assert_eq!(world.borrow().writes, writes + 1);
    }
}

#[test]
fn a_refused_request_does_nothing() {
    let auth = &*format!("Authorization: Bearer {TOKEN}\r\n");
    let secret = |s: &str| format!("Authorization: Bearer {s}\r\n");
    let cases: &[(&str, &str, u16)] = &[
        (auth, "", 401),
        (auth, &secret(""), 401),
        (auth, &secret("correct horse battery stapl"), 401),
        (auth, &secret("correct horse battery staplf"), 401),
        (auth, &secret("correct horse battery staple1"), 401),
        (auth, &secret(TOKEN).replace("Bearer", "Basic"), 401),
        (auth, &format!("{auth}{auth}"), 400),
        ("Host:", "Origin: https://evil.example\r\nHost:", 403),
        ("Host:", "Origin: null\r\nHost:", 403),
        (
            "Host:",
            "origin: https://a.example\r\nOrigin: https://b.example\r\nHost:",
            400,
        ),
        ("POST", "GET", 405),
        ("POST", "DELETE", 405),
        ("/mcp", "/", 404),
        ("/mcp", "/mcp/", 404),
        ("HTTP/1.1", "HTTP/2", 400),
        ("POST ", "POST  ", 400),
        ("application/json\r\nAcc", "text/plain\r\nAcc", 415),
        ("Content-Length: ", "Content-Length: +", 400),
        ("Content-Length: ", "Content-Length: 99999", 413),
        (
            "Content-Length: ",
            "Content-Length: 99999999999999999999999",
            413,
        ),
        (
            "Content-Length: ",
            "Content-Length: 5\r\nContent-Length: ",
            400,
        ),
        ("Content-Length: ", "X: ", 411),
        ("Host:", "Transfer-Encoding: chunked\r\nHost:", 411),
        ("Host:", "Host :", 400),
        ("Host:", " folded\r\nHost:", 400),
        ("Host:", "X: a\nY: b\r\nHost:", 400),
        ("Host:", "no colon\r\nHost:", 400),
        ("MCP-Protocol-Version: 2026-07-28\r\n", "", 400),
        ("Version: 2026-07-28", "Version: 2025-11-25", 400),
        ("Version: 2026-07-28", "Version: 1900-01-01", 400),
        ("Mcp-Method: tools/call\r\n", "", 400),
        ("Method: tools/call", "Method: tools/list", 400),
        ("Method: tools/call", "Method: Tools/call", 400),
        ("Mcp-Name: set_light\r\n", "", 400),
        ("Name: set_light", "Name: read_state", 400),
        ("Mcp-Name:", "mcp-name: set_light\r\nMcp-Name:", 400),
    ];
    for &(from, to, expected) in cases {
        let (world, mut server) = light();
        let writes = world.borrow().writes;
        let (status, _) = send(&mut server, &post(&[(from, to)]), 4096);
        assert_eq!(status, expected, "{from:?} -> {to:?}");
        assert_eq!(world.borrow().writes, writes, "{to:?} acted");
    }
}

#[test]
fn header_names_are_case_insensitive() {
    let (_, mut server) = light();
    let request = post(&[
        ("MCP-Protocol-Version:", "mcp-protocol-version:"),
        ("Mcp-Name: ", "MCP-NAME:\t "),
        ("Authorization: Bearer", "AUTHORIZATION: bearer"),
        (
            "application/json\r\nAcc",
            "Application/JSON; charset=utf-8\r\nAcc",
        ),
    ]);
    assert_eq!(send(&mut server, &request, 4096).0, 200);
}

#[test]
fn a_name_can_be_encoded() {
    for (header, expected) in [
        ("=?base64?c2V0X2xpZ2h0?=", 200),
        ("=?base64?cmVhZF9zdGF0ZQ==?=", 400),
        ("=?base64?c2V0X2xpZ2h?=", 400),
        ("=?base64?c2V0X2xpZ2h0====?=", 400),
        ("=?base64?c2V0X2xp*2h0?=", 400),
        ("=?BASE64?c2V0X2xpZ2h0?=", 400),
        ("=?base64??=", 400),
        // One character too many.
        ("=?base64?c2V0X2xpZ2h0cw==?=", 400),
    ] {
        let (_, mut server) = light();
        let request = post(&[("set_light", header)]);
        assert_eq!(send(&mut server, &request, 4096).0, expected, "{header}");
    }
    // Padded names, with characters that need encoding. Both are unknown tools.
    for (name, header) in [
        ("é1", "=?base64?w6kx?="),
        ("世界!", "=?base64?5LiW55WMIQ==?="),
    ] {
        let (_, mut server) = light();
        let body = on().replace("set_light", name);
        let request = with_body(&body, &[("set_light", header)]);
        let (status, body) = send(&mut server, &request, 4096);
        assert_eq!(
            (status, &body["error"]["code"]),
            (200, &json!(-32602)),
            "{name}"
        );
    }
}

#[test]
fn the_status_fits_the_error() {
    let list = [("tools/call", "tools/list")];
    let request = |method: &str, meta: &str| {
        format!(r#"{{"jsonrpc":"2.0","id":"x","method":"{method}","params":{{{meta}}}}}"#)
    };
    for (body, replace, status, code) in [
        (request("tools/list", META), &list[..], 200, None),
        (request("tools/list", ""), &list, 400, Some(-32602)),
        (
            request("tools/nope", META),
            &[("tools/call", "tools/nope")],
            404,
            Some(-32601),
        ),
        (
            request("ping", META),
            &[("tools/call", "ping")],
            404,
            Some(-32601),
        ),
        (request("tools/list", META) + "x", &list, 400, Some(-32700)),
        ("[]".into(), &[], 400, Some(-32600)),
        (
            request("tools/list", &META.replace("2026-07-28", "1900-01-01")),
            &[("2026-07-28", "1900-01-01")],
            400,
            Some(-32022),
        ),
        (request("tools/list", META), &[], 400, Some(-32020)),
    ] {
        let (_, mut server) = light();
        let (actual, reply) = send(&mut server, &with_body(&body, replace), 4096);
        assert_eq!(actual, status, "{body} {reply}");
        assert_eq!(reply["error"]["code"].as_i64(), code, "{body} {reply}");
    }
}

/// Clients that are older than 2026-07-28 need no session.
#[test]
fn older_clients_are_served() {
    let (_, mut server) = light();
    let without = |version: &'static str| {
        [
            ("MCP-Protocol-Version: 2026-07-28\r\n", version),
            ("Mcp-Method: tools/call\r\n", ""),
            ("Mcp-Name: set_light\r\n", ""),
        ]
    };
    let body = r#"{"jsonrpc":"2.0","id":0,"method":"initialize","params":{"protocolVersion":"2025-11-25"}}"#;
    let (status, reply) = send(&mut server, &with_body(body, &without("")), 4096);
    assert_eq!(status, 200);
    assert_eq!(reply["result"]["protocolVersion"], "2025-11-25");

    let version = "MCP-Protocol-Version: 2025-11-25\r\n";
    let body = r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#;
    let reply = send(&mut server, &with_body(body, &without(version)), 4096);
    assert_eq!(reply, (202, Value::Null));

    let body = r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"set_light","arguments":{"brightness":5}}}"#;
    let (status, reply) = send(&mut server, &with_body(body, &without(version)), 4096);
    assert_eq!(status, 200);
    assert_eq!(reply["result"]["structuredContent"]["brightness"], 5);
}

#[test]
fn headers_that_never_end_are_refused() {
    let (_, mut server) = light();
    let request = format!("GET / HTTP/1.1\r\nX: {}", "x".repeat(5000));
    for step in [100, 4096] {
        assert_eq!(send(&mut server, &request, step).0, 431);
    }
}

#[test]
fn a_reply_can_be_sent_in_small_pieces() {
    let (_, mut server) = light();
    let mut receiver = Receiver::<2048>::new();
    let body = on().replace("tools/call", "tools/list");
    let request = with_body(&body, &[("tools/call", "tools/list")]);
    receiver.space()[..request.len()].copy_from_slice(request.as_bytes());
    assert_eq!(receiver.received(request.len(), &CONFIG), Progress::Ready);
    let mut state = [0; 1024];
    let response = answer(&mut server, &receiver, 0, &mut state);
    // The device goes on while the reply is sent.
    server.device_mut().poll(1, &mut String::new());
    let whole = response.to_string();
    assert_eq!(length(&response), whole.len());
    for size in [1, 7, 512, 1460, 100_000] {
        let (mut sent, mut buf) = (Vec::new(), vec![0; size]);
        loop {
            let n = fill(&response, sent.len(), &mut buf);
            sent.extend_from_slice(&buf[..n]);
            if n < size {
                break;
            }
        }
        assert_eq!(sent, whole.as_bytes(), "{size}");
    }
}

/// An empty reply would make a client think that the server is older.
#[test]
fn a_malformed_mcp_header_is_explained() {
    for (from, to) in [
        ("Mcp-Name:", "mcp-name: set_light\r\nMcp-Name:"),
        ("Mcp-Method:", "Mcp-Method: tools/call\r\nMcp-Method:"),
        (
            "MCP-Protocol-Version:",
            "Mcp-Protocol-Version: 2026-07-28\r\nMCP-Protocol-Version:",
        ),
        ("Name: set_light", "Name: set_l\u{ef}ght"),
    ] {
        let (_, mut server) = light();
        let (status, body) = send(&mut server, &post(&[(from, to)]), 4096);
        assert_eq!(
            (status, &body["error"]["code"]),
            (400, &json!(-32020)),
            "{to}"
        );
    }
    // Also if the message has the same characters.
    let (_, mut server) = light();
    let request = with_body(&on().replace("set_light", "é"), &[("set_light", "é")]);
    assert_eq!(send(&mut server, &request, 4096).1["error"]["code"], -32020);
}
