//! Setting up simulated Atlas circuits, as a client would.

#[path = "../../mcp_rs/tests/common/json_host.rs"]
mod json_host;

use std::cell::RefCell;
use std::rc::Rc;

use atlas_ezo::sim::{Fault, SimBus, World, bus};
use i2c_bench::Bench;
use json_host::JsonHost;
use mcp_device::device::{CallError, CallMeta, Device};
use mcp_device::guard::Decision;
use mcp_device::outcome::Outcome;
use mcp_device::validate::{ArgValue, Reject};
use mcp_rs::host::Host;
use serde_json::{Value, json};

struct Setup {
    world: Rc<RefCell<World>>,
    bench: Bench<SimBus>,
    now: u64,
}

fn setup(fault: Fault) -> Setup {
    let (world, i2c) = bus(fault);
    Setup {
        world,
        bench: Bench::new(i2c),
        now: 0,
    }
}

impl Setup {
    fn call_as(
        &mut self,
        confirmed: bool,
        tool: &str,
        args: &Value,
    ) -> Result<(Outcome, Value), CallError> {
        let mut args = args.as_object().unwrap().iter().map(|(name, value)| {
            let value = match value {
                Value::String(s) => ArgValue::Str(s),
                Value::Number(n) => match n.as_i64() {
                    Some(i) => ArgValue::Int(i),
                    None => ArgValue::Number(n.as_f64().unwrap()),
                },
                _ => ArgValue::Null,
            };
            (name.as_str(), value)
        });
        let meta = CallMeta {
            now_ms: self.now,
            confirmed,
            ..CallMeta::default()
        };
        let mut out = String::new();
        let outcome = self.bench.call(tool, &mut args, meta, &mut out)?;
        Ok((outcome, serde_json::from_str(&out).expect(&out)))
    }

    fn call(&mut self, tool: &str, args: Value) -> Value {
        self.call_as(true, tool, &args).unwrap().1
    }

    fn state(&mut self) -> Value {
        self.call("read_state", json!({}))
    }

    fn wait(&mut self, ms: u64) {
        for _ in 0..ms / 10 {
            self.now += 10;
            self.world.borrow_mut().now_ms = self.now;
            self.bench.poll(self.now, &mut String::new());
        }
    }

    /// Ask, wait as long as it says, and return the result.
    fn finish(&mut self, tool: &str, args: Value) -> Value {
        let started = self.call(tool, args);
        assert_eq!(started["status"], "running", "{started}");
        self.wait(started["ready_in_ms"].as_u64().unwrap() + 20);
        self.state()
    }

    fn put(&mut self, chip: &str, truth: f64) {
        self.world.borrow_mut().put(chip, truth);
    }
}

fn number(value: &Value, name: &str) -> f64 {
    value[name].as_f64().unwrap()
}

#[test]
fn a_scan_finds_the_circuits_and_disturbs_nothing() {
    let mut s = setup(Fault::None);
    let found = s.call("i2c_scan", json!({}));
    assert_eq!(found["count"], 4);
    assert_eq!(found["found"][1], "99 (0x63) maybe Atlas EZO pH");
    assert!(found.get("hint").is_none());
    assert!(s.world.borrow().log.is_empty());
}

#[test]
fn a_scan_explains_what_may_be_wrong() {
    let nothing = setup(Fault::UartMode).call("i2c_scan", json!({}));
    assert_eq!(nothing["count"], 0);
    assert!(nothing["hint"].as_str().unwrap().contains("UART mode"));
    let stuck = setup(Fault::BusStuck).call("i2c_scan", json!({}));
    assert!(stuck["hint"].as_str().unwrap().contains("shorted"));
}

#[test]
fn an_answer_is_fetched_when_it_is_due() {
    let mut s = setup(Fault::None);
    assert_eq!(s.state()["status"], "idle");
    let started = s.call("ezo_ask", json!({"chip": "ph", "question": "reading"}));
    assert_eq!(started["ready_in_ms"], 900);
    assert!(started.get("answer").is_none());
    s.wait(880);
    assert_eq!(s.state()["status"], "running");
    s.wait(1000);
    let done = s.state();
    assert_eq!(
        (&done["status"], &done["answer"]),
        (&json!("done"), &json!("7.460"))
    );
    assert_eq!(done["answer_age_ms"], 980);

    let info = s.finish("ezo_ask", json!({"chip": "do", "question": "info"}));
    assert_eq!(info["answer"], "?i,DO,2.16");
}

#[test]
fn a_question_must_suit_the_circuit() {
    let mut s = setup(Fault::None);
    let slope = json!({"chip": "ec", "question": "slope"});
    let refused = s.call_as(true, "ezo_ask", &slope);
    assert_eq!(
        refused.unwrap_err(),
        CallError::Invalid(Reject::Conflict("question"))
    );
    // The simulated circuit doesn't know this one.
    let outputs = s.finish("ezo_ask", json!({"chip": "ec", "question": "outputs"}));
    assert_eq!(outputs["status"], "refused");
}

#[test]
fn failures_are_told_apart() {
    let ask = json!({"chip": "ph", "question": "reading"});
    let missing = setup(Fault::UartMode).call("ezo_ask", ask.clone());
    assert_eq!(missing["status"], "no_answer");
    let stuck = setup(Fault::BusStuck).call("ezo_ask", ask.clone());
    assert_eq!(stuck["status"], "bus_error");

    let mut s = setup(Fault::None);
    s.call("ezo_ask", ask);
    s.world.borrow_mut().fault = Fault::UartMode;
    s.wait(1000);
    assert_eq!(s.state()["status"], "running");
    s.wait(3000);
    let gone = s.state();
    assert_eq!(
        (&gone["status"], &gone["sent"]),
        (&json!("no_answer"), &json!(true))
    );
}

#[test]
fn nothing_else_uses_the_bus_while_an_answer_is_awaited() {
    let mut s = setup(Fault::None);
    s.call("ezo_ask", json!({"chip": "ph", "question": "reading"}));
    for (tool, args) in [
        ("i2c_scan", json!({})),
        ("i2c_read", json!({"address": 99, "count": 1})),
        ("ezo_ask", json!({"chip": "ec", "question": "info"})),
    ] {
        let error = s.call_as(true, tool, &args).unwrap_err();
        let wait = Decision::Deferred {
            retry_after_ms: 900,
        };
        assert_eq!(error, CallError::Policy(wait));
    }
    s.wait(1000);
    assert_eq!(s.state()["answer"], "7.460");
}

#[test]
fn a_watch_shows_whether_readings_are_steady() {
    let mut s = setup(Fault::None);
    s.put("ph", 4.0);
    let moving = s.finish("ezo_watch", json!({"chip": "ph", "samples": 5}));
    assert_eq!(
        (&moving["status"], &moving["samples"]),
        (&json!("done"), &json!(5))
    );
    assert!(number(&moving, "trend_per_min") < -5.0, "{moving}");
    s.wait(120_000);
    let steady = s.finish("ezo_watch", json!({"chip": "ph", "samples": 20}));
    assert!(number(&steady, "trend_per_min").abs() < 0.01, "{steady}");
    assert_eq!(steady["min"], steady["max"]);
    assert_eq!(steady["mean"], steady["last"]);
}

#[test]
fn a_ph_probe_is_calibrated_in_three_solutions() {
    let mut s = setup(Fault::None);
    for (point, value) in [("mid", 7.0), ("low", 4.0), ("high", 10.0)] {
        s.put("ph", value);
        s.wait(120_000);
        let args = json!({"chip": "ph", "point": point, "ph": value});
        assert_eq!(s.finish("ezo_calibrate", args)["status"], "done");
        let reading = s.finish("ezo_watch", json!({"chip": "ph", "samples": 2}));
        assert!((number(&reading, "mean") - value).abs() < 0.01, "{reading}");
    }
    let log = s.world.borrow().log.clone();
    for command in ["Cal,mid,7.00", "Cal,low,4.00", "Cal,high,10.00"] {
        assert!(log.iter().any(|sent| sent == command), "{log:?}");
    }
    let slope = s.finish("ezo_ask", json!({"chip": "ph", "question": "slope"}));
    assert_eq!(slope["answer"], "?Slope,99.8,97.5,-28.56");
}

#[test]
fn writing_needs_a_person() {
    let mut s = setup(Fault::None);
    for (tool, args) in [
        ("ezo_calibrate", json!({"chip": "ph", "point": "clear"})),
        ("i2c_write", json!({"address": 99, "register": 82})),
        (
            "i2c_read_register",
            json!({"address": 99, "register": 82, "count": 1}),
        ),
    ] {
        let error = s.call_as(false, tool, &args).unwrap_err();
        assert_eq!(error, CallError::Policy(Decision::NeedsConfirmation));
    }
    assert!(s.world.borrow().log.is_empty());
}

#[test]
fn a_calibration_that_may_have_happened_says_so() {
    let clear = json!({"chip": "ph", "point": "clear"});
    // Nothing was sent.
    let mut s = setup(Fault::UartMode);
    let (outcome, state) = s.call_as(true, "ezo_calibrate", &clear).unwrap();
    assert_eq!((outcome, &state["sent"]), (Outcome::Failed, &json!(false)));
    assert!(state.get("hint").is_none());
    // The answer never came.
    let mut s = setup(Fault::None);
    let (outcome, _) = s.call_as(true, "ezo_calibrate", &clear).unwrap();
    assert_eq!(outcome, Outcome::Unknown);
    s.world.borrow_mut().fault = Fault::UartMode;
    s.wait(4000);
    let state = s.state();
    assert_eq!(
        (&state["status"], &state["sent"]),
        (&json!("no_answer"), &json!(true))
    );
    assert!(state["hint"].as_str().unwrap().contains("may have changed"));
    // It was cut off halfway.
    let mut s = setup(Fault::LooseWire);
    s.call("i2c_read", json!({"address": 99, "count": 1}));
    let (outcome, state) = s.call_as(true, "ezo_calibrate", &clear).unwrap();
    assert_eq!(
        (outcome, &state["status"]),
        (Outcome::Unknown, &json!("cut_off"))
    );
    assert!(state["hint"].is_string());
}

#[test]
fn a_loose_wire_does_not_end_a_watch() {
    let mut s = setup(Fault::LooseWire);
    s.call("ezo_watch", json!({"chip": "ph", "samples": 5}));
    s.wait(20_000);
    let state = s.state();
    assert_eq!(
        (&state["status"], &state["samples"]),
        (&json!("done"), &json!(5)),
        "{state}"
    );
}

#[test]
fn a_watch_gives_up_in_time() {
    let mut s = setup(Fault::Forgetful);
    s.call("ezo_watch", json!({"chip": "ph", "samples": 2}));
    s.wait(4000);
    let state = s.state();
    assert_eq!(
        (&state["status"], &state["sent"]),
        (&json!("no_data"), &json!(true))
    );
    assert!(s.world.borrow().log.len() <= 4);
}

#[test]
fn a_register_read_without_an_answer_is_not_applied() {
    let mut s = setup(Fault::None);
    let nobody = json!({"address": 80, "register": 0, "count": 1});
    let (outcome, state) = s.call_as(true, "i2c_read_register", &nobody).unwrap();
    assert_eq!(
        (outcome, &state["answered"]),
        (Outcome::Unknown, &json!(false))
    );
}

#[test]
fn a_watch_tells_how_long_the_bus_is_busy() {
    let mut s = setup(Fault::None);
    let started = s.call("ezo_watch", json!({"chip": "ph", "samples": 10}));
    assert_eq!(started["ready_in_ms"], 9000);
    let error = s.call_as(true, "i2c_scan", &json!({})).unwrap_err();
    let wait = Decision::Deferred {
        retry_after_ms: 9000,
    };
    assert_eq!(error, CallError::Policy(wait));
}

#[test]
fn a_calibration_must_make_sense() {
    let mut s = setup(Fault::None);
    for (args, reject) in [
        (json!({"chip": "ph", "point": "mid"}), Reject::Missing("ph")),
        (
            json!({"chip": "ph", "point": "mid", "ph": 4}),
            Reject::Range("ph"),
        ),
        (
            json!({"chip": "ph", "point": "mid", "us_per_cm": 7}),
            Reject::Conflict("us_per_cm"),
        ),
        (
            json!({"chip": "ph", "point": "air"}),
            Reject::Conflict("point"),
        ),
        (
            json!({"chip": "do", "point": "air", "ph": 7}),
            Reject::Conflict("ph"),
        ),
        // Never rounded, and 1.413 is the usual 1413 µS/cm in mS/cm.
        (
            json!({"chip": "ph", "point": "mid", "ph": 6.865}),
            Reject::Range("ph"),
        ),
        (
            json!({"chip": "ec", "point": "single", "us_per_cm": 1.413}),
            Reject::Range("us_per_cm"),
        ),
        (
            json!({"chip": "ec", "point": "single", "us_per_cm": 10.5}),
            Reject::Range("us_per_cm"),
        ),
    ] {
        let error = s.call_as(false, "ezo_calibrate", &args).unwrap_err();
        assert_eq!(error, CallError::Invalid(reject), "{args}");
    }
    assert!(s.world.borrow().log.is_empty());
}

#[test]
fn any_chip_can_be_read_and_written() {
    let mut s = setup(Fault::None);
    // "R" by hand, and the answer 0.9 seconds later: status 1, then "7.460".
    assert_eq!(
        s.call("i2c_write", json!({"address": 99, "register": 82}))["answered"],
        true
    );
    s.wait(1000);
    let read = s.call("i2c_read", json!({"address": 99, "count": 7}));
    assert_eq!(read["hex"], "01 37 2e 34 36 30 00");
    let (outcome, nobody) = s
        .call_as(
            true,
            "i2c_write",
            &json!({"address": 80, "register": 0, "value": 1}),
        )
        .unwrap();
    assert_eq!(
        (outcome, &nobody["error"]),
        (Outcome::Failed, &json!("no_answer"))
    );
}

#[test]
fn it_works_over_mcp() {
    let (_, i2c) = bus(Fault::None);
    let mut host = Host::new(Bench::new(i2c));
    let request = |method: &str, mut params: Value| {
        params["_meta"] = json!({
            "io.modelcontextprotocol/protocolVersion": "2026-07-28",
            "io.modelcontextprotocol/clientInfo": {"name": "test", "version": "0"},
            "io.modelcontextprotocol/clientCapabilities": {"elicitation": {"form": {}}},
        });
        json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params})
    };
    let mut ask =
        |method, params| host.handle(&request(method, params), 0).unwrap()["result"].take();
    assert_eq!(
        ask("tools/list", json!({}))["tools"]
            .as_array()
            .unwrap()
            .len(),
        8
    );
    let scan = ask("tools/call", json!({"name": "i2c_scan", "arguments": {}}));
    assert_eq!(scan["structuredContent"]["count"], 4);
    let clear = json!({"name": "ezo_calibrate", "arguments": {"chip": "ph", "point": "clear"}});
    assert_eq!(ask("tools/call", clear)["resultType"], "input_required");
}
