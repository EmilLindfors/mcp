//! The heat pump behind `mcp_rs`: an actuator nobody can observe.

#[path = "../../mcp_rs/tests/common/json_host.rs"]
mod json_host;

use std::cell::Cell;
use std::rc::Rc;

use heatpump::{Command, HeatPump, IrError, IrSink};
use json_host::JsonHost;
use mcp_device::EXTENSION_ID;
use mcp_rs::STATE_URI;
use mcp_rs::host::Host;
use serde_json::{Value, json};

#[derive(Clone, Default)]
struct Ir {
    sent: Rc<Cell<u32>>,
    fail: Rc<Cell<bool>>,
}

impl IrSink for Ir {
    fn send(&mut self, _: &Command) -> Result<(), IrError> {
        if self.fail.get() {
            return Err(IrError);
        }
        self.sent.set(self.sent.get() + 1);
        Ok(())
    }
}

fn setup() -> (Ir, Host<HeatPump<Ir>>) {
    let ir = Ir::default();
    let host = Host::new(HeatPump::new(ir.clone()));
    (ir, host)
}

fn request(
    h: &mut Host<HeatPump<Ir>>,
    now: u64,
    method: &str,
    mut params: Value,
    ext: Value,
) -> Value {
    params["_meta"] = json!({
        "io.modelcontextprotocol/protocolVersion": "2026-07-28",
        "io.modelcontextprotocol/clientInfo": {"name": "test", "version": "0"},
        "io.modelcontextprotocol/clientCapabilities": {},
        EXTENSION_ID: ext,
    });
    let msg = json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params});
    let mut r = h.handle(&msg, now).unwrap();
    assert!(r.get("error").is_none(), "{r}");
    r["result"].take()
}

fn read(h: &mut Host<HeatPump<Ir>>, now: u64) -> Value {
    let r = request(
        h,
        now,
        "resources/read",
        json!({"uri": STATE_URI}),
        json!({}),
    );
    serde_json::from_str(r["contents"][0]["text"].as_str().unwrap()).unwrap()
}

fn heat(target: i64) -> Value {
    json!({"name": "set_climate", "arguments": {"mode": "heat", "target": target}})
}

#[test]
fn read_back_never_upgrades_a_command_to_evidence() {
    let (ir, mut h) = setup();
    let caps = request(&mut h, 0, "server/discover", json!({}), json!({}));
    assert_eq!(
        caps["capabilities"]["extensions"][EXTENSION_ID]["stateResource"],
        STATE_URI
    );
    assert_eq!(read(&mut h, 0)["source"], "estimated", "nothing sent yet");

    let r = request(&mut h, 0, "tools/call", heat(22), json!({}));
    assert_eq!(r["isError"], false, "sent, though the effect is unknown");
    assert_eq!(r["_meta"][EXTENSION_ID]["outcome"], "unknown");

    let s = read(&mut h, 3_600_000);
    assert_eq!(s["target"], 22);
    assert_eq!(s["source"], "commanded");
    assert_eq!(s["verification"], "unverified", "even an hour later");
    assert_eq!(s["age_s"], 3600);
    assert_eq!(ir.sent.get(), 1, "reads never transmit");
}

#[test]
fn preview_reports_the_current_state_and_the_prediction() {
    let (ir, mut h) = setup();
    let r = request(&mut h, 0, "tools/call", heat(25), json!({"dryRun": true}));
    let ext = &r["_meta"][EXTENSION_ID];
    assert_eq!(ext["dryRun"], true);
    assert!(ext.get("outcome").is_none());
    let s = &r["structuredContent"];
    assert_eq!(s["power"], false);
    assert_eq!(s["preview"]["admitted"], true);
    assert_eq!(s["preview"]["would_set"]["target"], 25);
    assert_eq!(ir.sent.get(), 0);
}

#[test]
fn failed_restore_is_an_event_and_so_is_the_recovery() {
    let (ir, mut h) = setup();
    let mut boost = heat(30);
    boost["arguments"]["for_min"] = 1.into();
    request(&mut h, 0, "tools/call", boost, json!({}));

    ir.fail.set(true);
    let (name, payload) = h.event(60_000).unwrap();
    assert_eq!(name, "restore_failed");
    assert_eq!(payload["state"]["power"], true);

    ir.fail.set(false);
    assert_eq!(h.poll(60_001), None);
    let (name, payload) = h.event(65_000).unwrap();
    assert_eq!(name, "lease_expired");
    assert_eq!(payload["state"]["power"], false);
}
