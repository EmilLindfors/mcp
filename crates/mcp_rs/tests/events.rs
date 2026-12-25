//! Clients that wait for events, with `events/poll`.

use core::fmt::Write;
use std::cell::Cell;
use std::rc::Rc;

use mcp_device::device::{CallError, CallMeta, Device};
use mcp_device::{ArgValue, Event, Field, Outcome, ParamKind, Tool};
use mcp_rs::Server;
use mcp_rs::http::{Config, Progress, Receiver, answer};
use serde_json::{Value, json};

static EVENTS: [Event; 2] = [
    Event {
        name: "rang",
        title: "The bell rang",
        description: "Someone is at the door.",
        data: &[Field {
            name: "times",
            description: "How often",
            kind: ParamKind::Integer {
                min: 1,
                max: 9,
                unit: None,
            },
        }],
    },
    Event {
        name: "opened",
        title: "The door opened",
        description: "It is open.",
        data: &[],
    },
];

static TOOLS: [Tool; 1] = [Tool::observe("read_state", "State", "Read.")];

/// What it reports next.
type Next = Rc<Cell<Option<(&'static str, &'static str)>>>;

struct Bell {
    next: Next,
    works: Rc<Cell<bool>>,
}

impl Device for Bell {
    fn tools(&self) -> &'static [Tool] {
        &TOOLS
    }

    fn events(&self) -> &'static [Event] {
        &EVENTS
    }

    fn info(&self) -> (&'static str, &'static str) {
        ("bell", "1")
    }

    fn call<'a>(
        &mut self,
        _: &str,
        _: &mut dyn Iterator<Item = (&'a str, ArgValue<'a>)>,
        _: CallMeta,
        out: &mut dyn Write,
    ) -> Result<Outcome, CallError> {
        if !self.works.get() {
            return Err(CallError::Transmit);
        }
        let _ = out.write_str("{}");
        Ok(Outcome::Applied)
    }

    fn poll(&mut self, _: u64, out: &mut dyn Write) -> Option<&'static str> {
        let (name, data) = self.next.take()?;
        let _ = out.write_str(data);
        Some(name)
    }
}

const NOON: u64 = 1_798_200_000;

struct Setup {
    server: Server<Bell>,
    next: Next,
    works: Rc<Cell<bool>>,
    now: u64,
    room: usize,
}

fn random(bytes: &mut [u8]) {
    getrandom::fill(bytes).unwrap();
}

fn setup() -> Setup {
    let (next, works) = (Next::default(), Rc::new(Cell::new(true)));
    let bell = Bell {
        next: next.clone(),
        works: works.clone(),
    };
    Setup {
        server: Server::new(bell, random).with_clock(|| Some(NOON)),
        next,
        works,
        now: 60_000,
        room: 2048,
    }
}

impl Setup {
    fn report(&mut self, name: &'static str, data: &'static str) {
        self.next.set(Some((name, data)));
        let mut out = String::new();
        assert_eq!(self.server.poll(self.now, &mut out), Some(name));
        assert_eq!(out, data, "for the log");
    }

    fn send(&mut self, method: &str, mut params: Value) -> Value {
        params["_meta"] = json!({
            "io.modelcontextprotocol/protocolVersion": "2026-07-28",
            "io.modelcontextprotocol/clientCapabilities": {},
        });
        self.send_raw(
            &json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params}).to_string(),
        )
    }

    fn send_raw(&mut self, message: &str) -> Value {
        let mut state = vec![0; self.room];
        let reply = self
            .server
            .handle(message.as_bytes(), None, self.now, &mut state);
        serde_json::from_str(&reply.unwrap().to_string()).unwrap()
    }

    fn poll(&mut self, cursor: &Value) -> Value {
        self.poll_with(json!({"name": "rang", "cursor": cursor}))
    }

    fn poll_with(&mut self, params: Value) -> Value {
        let mut reply = self.send("events/poll", params);
        assert!(reply["error"].is_null(), "{reply}");
        reply["result"].take()
    }
}

fn times(page: &Value) -> Vec<i64> {
    let events = page["events"].as_array().unwrap();
    let times = |event: &Value| event["data"]["times"].as_i64().unwrap();
    events.iter().map(times).collect()
}

#[test]
fn events_are_offered() {
    let mut s = setup();
    let reply = s.send("server/discover", json!({}));
    let extensions = &reply["result"]["capabilities"]["extensions"];
    assert_eq!(extensions["io.modelcontextprotocol/events"], json!({}));
    assert!(extensions["no.lindfors/device"].is_object());

    let reply = s.send("events/list", json!({}));
    assert_eq!(reply["result"]["resultType"], "complete");
    let events = reply["result"]["events"].as_array().unwrap();
    assert_eq!(events.len(), 2);
    assert_eq!(
        events[0],
        json!({
            "name": "rang",
            "title": "The bell rang",
            "description": "Someone is at the door.",
            "delivery": ["poll"],
            "inputSchema": {
                "type": "object", "properties": {}, "required": [], "additionalProperties": false,
            },
            "payloadSchema": {
                "type": "object",
                "properties": {
                    "times": {"type": "integer", "minimum": 1, "maximum": 9, "description": "How often"},
                },
                "required": ["times"],
            },
        })
    );
}

/// Older clients don't know events, and without a clock there is no date for them.
#[test]
fn events_are_only_offered_if_they_can_work() {
    let mut s = setup();
    let old = json!({"jsonrpc": "2.0", "id": 1, "method": "events/list"}).to_string();
    assert_eq!(s.send_raw(&old)["error"]["code"], -32601);

    let bell = Bell {
        next: s.next.clone(),
        works: s.works.clone(),
    };
    s.server = Server::new(bell, random);
    let reply = s.send("server/discover", json!({}));
    let extensions = &reply["result"]["capabilities"]["extensions"];
    assert_eq!(extensions["io.modelcontextprotocol/events"], Value::Null);
    for method in ["events/list", "events/poll", "events/stream"] {
        let reply = s.send(method, json!({"name": "rang"}));
        assert_eq!(reply["error"]["code"], -32601, "{method}");
    }
}

#[test]
fn a_client_gets_each_event_once() {
    let mut s = setup();
    s.report("rang", r#"{"times":1}"#);
    let page = s.poll(&Value::Null);
    assert_eq!(times(&page), [0; 0], "it starts from now");
    assert_eq!(page["nextPollMs"], 1000);
    assert_eq!(page["resultType"], "complete");
    let start = page["cursor"].clone();
    assert_eq!(s.poll(&start)["cursor"], start);

    s.report("rang", r#"{"times":2}"#);
    s.report("opened", "{}");
    s.report("rang", r#"{"times":3}"#);
    s.now += 3000;
    let page = s.poll(&start);
    assert_eq!(times(&page), [2, 3]);
    assert_eq!(
        (&page["truncated"], &page["hasMore"]),
        (&json!(false), &json!(false))
    );
    let event = &page["events"][0];
    assert_eq!(event["name"], "rang");
    assert_eq!(event["timestamp"], "2026-12-25T11:59:57Z", "3 s ago");
    assert_ne!(event["eventId"], page["events"][1]["eventId"]);
    assert_eq!(times(&s.poll(&page["cursor"])), [0; 0]);
    // The reply may have been lost.
    assert_eq!(s.poll(&start), page);

    let opened = s.poll_with(json!({"name": "opened", "cursor": start}));
    assert_eq!(opened["events"].as_array().unwrap().len(), 1);
}

#[test]
fn a_client_learns_that_it_missed_some() {
    let mut s = setup();
    let start = s.poll(&Value::Null)["cursor"].clone();
    for data in [1, 2, 3, 4, 5].map(|n| &*format!("{{\"times\":{n}}}").leak()) {
        s.report("rang", data);
    }
    let page = s.poll(&start);
    assert_eq!(
        (times(&page), &page["truncated"]),
        (vec![2, 3, 4, 5], &json!(true))
    );
    let page = s.poll(&page["cursor"]);
    assert_eq!(page["truncated"], false, "it only says so once");

    // Too long to keep, or not JSON.
    for data in [
        &*format!("{{\"times\":{}1}}", " ".repeat(300)).leak(),
        "{\"times\":",
        "7",
    ] {
        let start = s.poll(&Value::Null)["cursor"].clone();
        s.report("rang", data);
        let page = s.poll(&start);
        assert_eq!(
            (times(&page), &page["truncated"]),
            (vec![], &json!(true)),
            "{data}"
        );
    }

    // After a restart, or a cursor that was never one.
    for cursor in [start, json!("0-0"), json!(""), json!("x-y"), json!("é")] {
        let mut s = setup();
        s.report("rang", r#"{"times":8}"#);
        let page = s.poll(&cursor);
        assert_eq!(
            (times(&page), &page["truncated"]),
            (vec![8], &json!(true)),
            "{cursor}"
        );
    }
}

#[test]
fn a_client_can_limit_what_it_gets() {
    let mut s = setup();
    let start = s.poll(&Value::Null)["cursor"].clone();
    for data in [r#"{"times":1}"#, r#"{"times":2}"#, r#"{"times":3}"#] {
        s.report("rang", data);
        s.now += 1000;
    }
    let page = s.poll_with(json!({"name": "rang", "cursor": start, "maxEvents": 2}));
    assert_eq!((times(&page), &page["hasMore"]), (vec![1, 2], &json!(true)));
    let cursor = &page["cursor"];
    let page = s.poll_with(json!({"name": "rang", "cursor": cursor, "maxEvents": 2}));
    assert_eq!((times(&page), &page["hasMore"]), (vec![3], &json!(false)));

    let page = s.poll_with(json!({"name": "rang", "cursor": start, "maxAgeMs": 2000}));
    assert_eq!(
        (times(&page), &page["truncated"]),
        (vec![2, 3], &json!(true))
    );

    // Room for one at a time.
    s.room = 200;
    let (mut cursor, mut all) = (start, vec![]);
    loop {
        let page = s.poll(&cursor);
        all.extend(times(&page));
        cursor = page["cursor"].clone();
        if page["hasMore"] == false {
            break;
        }
        assert_eq!(times(&page).len(), 1);
    }
    assert_eq!(all, [1, 2, 3]);
}

#[test]
fn wrong_requests_are_explained() {
    let mut s = setup();
    for (method, params, code) in [
        ("events/poll", json!({}), -32602),
        ("events/poll", json!({"name": "sang"}), -32023),
        ("events/poll", json!({"name": "rang", "cursor": 3}), -32602),
        (
            "events/poll",
            json!({"name": "rang", "maxEvents": 0}),
            -32602,
        ),
        (
            "events/poll",
            json!({"name": "rang", "maxAgeMs": -1}),
            -32602,
        ),
        (
            "events/poll",
            json!({"name": "rang", "arguments": {"loud": true}}),
            -32602,
        ),
        (
            "events/poll",
            json!({"name": "rang", "arguments": 1}),
            -32602,
        ),
        ("events/stream", json!({"name": "rang"}), -32026),
        ("events/subscribe", json!({"name": "rang"}), -32026),
        ("events/nonsense", json!({}), -32601),
    ] {
        let reply = s.send(method, params.clone());
        assert_eq!(reply["error"]["code"], code, "{method} {params}: {reply}");
    }
    let reply = s.send("events/poll", json!({"name": "sang"}));
    assert_eq!(reply["error"]["data"], json!({"kind": "event"}));
    let reply = s.send("events/stream", json!({"name": "rang"}));
    let data = json!({"feature": "deliveryMode", "value": "push"});
    assert_eq!(reply["error"]["data"], data);
    s.poll_with(json!({"name": "rang", "arguments": {}, "maxEvents": null}));
}

/// Otherwise an agent would wait forever for a device that is broken.
#[test]
fn silence_from_a_broken_device_is_an_error() {
    let mut s = setup();
    let start = s.poll(&Value::Null)["cursor"].clone();
    s.works.set(false);
    let reply = s.send("events/poll", json!({"name": "rang", "cursor": start}));
    assert_eq!(reply["error"]["code"], -32603);
    s.works.set(true);
    s.report("rang", r#"{"times":1}"#);
    assert_eq!(times(&s.poll(&start)), [1]);
}

#[test]
fn an_unknown_date_is_an_error() {
    let mut s = setup();
    s.server = s.server.with_clock(|| None);
    let reply = s.send("events/poll", json!({"name": "rang"}));
    assert_eq!(reply["error"]["code"], -32603);
}

#[test]
fn over_http_clients_wait_longer() {
    let mut s = setup();
    let config = Config {
        path: "/mcp",
        token: "secret",
    };
    let body = json!({"jsonrpc": "2.0", "id": 1, "method": "events/poll", "params": {
        "name": "rang", "_meta": {
            "io.modelcontextprotocol/protocolVersion": "2026-07-28",
            "io.modelcontextprotocol/clientCapabilities": {},
        },
    }})
    .to_string();
    let mut send = |name: &str| {
        let request = format!(
            "POST /mcp HTTP/1.1\r\nAuthorization: Bearer secret\r\nContent-Type: application/json\r\n\
             MCP-Protocol-Version: 2026-07-28\r\nMcp-Method: events/poll\r\nMcp-Name: {name}\r\n\
             Content-Length: {}\r\n\r\n{body}",
            body.len()
        );
        let mut receiver = Receiver::<2048>::new();
        receiver.space()[..request.len()].copy_from_slice(request.as_bytes());
        assert_eq!(receiver.received(request.len(), &config), Progress::Ready);
        let mut state = [0; 512];
        let reply = answer(&mut s.server, &receiver, s.now, &mut state).to_string();
        let (_, body) = reply.split_once("\r\n\r\n").unwrap();
        serde_json::from_str::<Value>(body).unwrap()
    };
    assert_eq!(send("rang")["result"]["nextPollMs"], 5000);
    assert_eq!(send("opened")["error"]["code"], -32020);
}
