//! A pH meter with simulated circuits, from the first start to a worn probe.

#[path = "../../mcp_rs/tests/common/json_host.rs"]
mod json_host;

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use atlas_ezo::sim::{Fault, SimBus, World, bus};
use embedded_hal::i2c::I2c;
use json_host::JsonHost;
use mcp_device::device::{CallError, CallMeta, Device};
use mcp_device::guard::Decision;
use mcp_device::outcome::Outcome;
use mcp_device::validate::{ArgValue, Reject};
use mcp_rs::host::Host;
use ph_meter::{Config, Memory, PhMeter, RECORD};
use serde_json::{Value, json};

const DAY: u64 = 86_400;
/// 2026-12-22.
const TODAY: u64 = 1_797_897_600;

thread_local! {
    static UNIX: Cell<Option<u64>> = const { Cell::new(Some(TODAY)) };
}

/// Keeps its content when the meter restarts.
#[derive(Clone)]
struct Flash(Rc<RefCell<[u8; RECORD]>>, Rc<Cell<bool>>);

impl Memory for Flash {
    fn load(&mut self) -> [u8; RECORD] {
        *self.0.borrow()
    }

    fn forget(&mut self) -> bool {
        if self.1.get() {
            *self.0.borrow_mut() = [0xff; RECORD];
        }
        self.1.get()
    }

    fn save(&mut self, record: &[u8; RECORD]) {
        if self.1.get() {
            *self.0.borrow_mut() = *record;
        }
    }
}

struct Setup {
    world: Rc<RefCell<World>>,
    bus: SimBus,
    flash: Flash,
    meter: PhMeter<SimBus, Flash>,
    now: u64,
}

const CONFIG: Config = Config {
    unix_time: || UNIX.get(),
    calibrate_every_days: Some(30),
};

fn setup() -> Setup {
    let (world, bus) = bus(Fault::None);
    let flash = Flash(
        Rc::new(RefCell::new([0xff; RECORD])),
        Rc::new(Cell::new(true)),
    );
    let meter = PhMeter::new(bus.clone(), flash.clone(), CONFIG);
    Setup {
        world,
        bus,
        flash,
        meter,
        now: 0,
    }
}

impl Setup {
    fn restart(&mut self) {
        self.meter = PhMeter::new(self.bus.clone(), self.flash.clone(), CONFIG);
        self.wait(5);
    }

    fn wait(&mut self, seconds: u64) {
        self.wait_ms(seconds * 1000);
    }

    fn wait_ms(&mut self, ms: u64) {
        for _ in 0..ms / 10 {
            self.now += 10;
            self.world.borrow_mut().now_ms = self.now;
            self.meter.poll(self.now, &mut String::new());
        }
    }

    fn call(
        &mut self,
        confirmed: bool,
        tool: &str,
        args: &[(&str, ArgValue<'_>)],
    ) -> Result<(Outcome, Value), CallError> {
        let meta = CallMeta {
            now_ms: self.now,
            confirmed,
            ..CallMeta::default()
        };
        let mut out = String::new();
        let outcome = self
            .meter
            .call(tool, &mut args.iter().copied(), meta, &mut out)?;
        Ok((outcome, serde_json::from_str(&out).expect(&out)))
    }

    fn state(&mut self) -> Value {
        self.call(false, "read_state", &[]).unwrap().1
    }

    fn calibrate(&mut self, point: &str, ph: f64) -> Result<Value, CallError> {
        let args = [
            ("point", ArgValue::Str(point)),
            ("ph", ArgValue::Number(ph)),
        ];
        let (outcome, state) = self.call(true, "calibrate", &args)?;
        assert_eq!(outcome, Outcome::Applied);
        assert_eq!(state["last_calibration"]["result"], "running");
        Ok(state)
    }

    fn put(&mut self, ph: f64) {
        self.world.borrow_mut().put("ph", ph);
        self.wait(120);
    }

    fn calibrate_fully(&mut self) {
        for (point, ph) in [("mid", 7.0), ("low", 4.0), ("high", 10.0)] {
            self.put(ph);
            self.calibrate(point, ph).unwrap();
            self.wait(5);
            assert_eq!(self.state()["last_calibration"]["result"], "done");
        }
    }

    fn sent(&self, prefix: &str) -> usize {
        let world = self.world.borrow();
        world.log.iter().filter(|c| c.starts_with(prefix)).count()
    }
}

#[test]
fn a_new_probe_is_uncalibrated() {
    let mut s = setup();
    assert_eq!(
        s.call(false, "read_state", &[]).unwrap_err(),
        CallError::Transmit
    );
    s.wait(10);
    let state = s.state();
    assert_eq!(state["ph"], 7.46);
    assert_eq!(
        (&state["temperature"], &state["temperature_compensated"]),
        (&json!(21.5), &json!(true))
    );
    assert_eq!(
        state["calibration"],
        json!({"ph": {"status": "uncalibrated"}})
    );
    assert_eq!(state["steady"], false);
    s.wait(30);
    assert_eq!(s.state()["steady"], true);
    assert!(s.sent("RT,21.50") > 5);
}

#[test]
fn a_calibration_is_remembered() {
    let mut s = setup();
    s.calibrate_fully();
    let expected = json!({
        "status": "calibrated", "at": "2026-12-22", "due": "2027-01-21",
        "points": [4, 7, 10], "slope_percent": [99.8, 97.5], "offset_mv": -28.56,
    });
    let state = s.state();
    assert_eq!(state["calibration"]["ph"].to_string(), expected.to_string());
    assert_eq!(state["ph"], 10.0);
    s.restart();
    let state = s.state();
    assert_eq!(state["calibration"]["ph"].to_string(), expected.to_string());
    assert!(state.get("last_calibration").is_none());
}

#[test]
fn an_old_calibration_is_overdue() {
    let mut s = setup();
    s.calibrate_fully();
    UNIX.set(Some(TODAY + 30 * DAY));
    assert_eq!(s.state()["calibration"]["ph"]["status"], "calibrated");
    UNIX.set(Some(TODAY + 31 * DAY));
    assert_eq!(s.state()["calibration"]["ph"]["status"], "overdue");
    // Without the time, it can't tell.
    UNIX.set(None);
    assert_eq!(s.state()["calibration"]["ph"]["status"], "calibrated");
}

#[test]
fn the_oldest_point_counts() {
    let mut s = setup();
    s.calibrate_fully();
    UNIX.set(Some(TODAY + 5 * DAY));
    s.wait(30);
    s.calibrate("high", 10.0).unwrap();
    s.wait(5);
    assert_eq!(s.state()["calibration"]["ph"]["at"], "2026-12-22");
    // The middle one starts over.
    s.put(7.0);
    s.calibrate("mid", 7.0).unwrap();
    s.wait(5);
    let ph = &s.state()["calibration"]["ph"];
    assert_eq!(
        (&ph["at"], &ph["points"]),
        (&json!("2026-12-27"), &json!([7]))
    );
}

#[test]
fn a_date_is_never_made_up() {
    let mut s = setup();
    UNIX.set(None);
    s.calibrate_fully();
    let ph = &s.state()["calibration"]["ph"];
    assert_eq!(
        (&ph["status"], &ph["points"]),
        (&json!("calibrated"), &json!([4, 7, 10]))
    );
    assert!(ph.get("at").is_none() && ph.get("due").is_none());
}

#[test]
fn a_calibration_by_someone_else_is_noticed() {
    let mut s = setup();
    s.calibrate_fully();
    // The same number of points, but not the same calibration.
    for command in ["Cal,mid,7.00", "Cal,low,4.00", "Cal,high,10.00"] {
        s.bus.write(0x63, command.as_bytes()).unwrap();
    }
    s.restart();
    let ph = s.state()["calibration"]["ph"].take();
    assert_eq!(ph["status"], "calibrated");
    assert!(ph.get("at").is_none() && ph.get("points").is_none());

    // A point that the circuit refuses must not make the old date count again.
    s.wait(30);
    s.world.borrow_mut().fault = Fault::Refuses;
    s.calibrate("high", 10.0).unwrap();
    s.wait(5);
    s.world.borrow_mut().fault = Fault::None;
    s.wait(5);
    let state = s.state();
    assert_eq!(state["last_calibration"]["result"], "refused");
    assert!(state["calibration"]["ph"].get("at").is_none(), "{state}");
}

#[test]
fn a_refused_point_keeps_the_calibration() {
    let mut s = setup();
    s.calibrate_fully();
    s.wait(30);
    s.world.borrow_mut().fault = Fault::Refuses;
    s.calibrate("high", 10.0).unwrap();
    s.wait(5);
    s.world.borrow_mut().fault = Fault::None;
    s.restart();
    assert_eq!(s.state()["calibration"]["ph"]["at"], "2026-12-22");
}

#[test]
fn a_bad_calibration_is_refused_before_anyone_is_asked() {
    let mut s = setup();
    let ask = |s: &mut Setup, point, ph| {
        let args = [
            ("point", ArgValue::Str(point)),
            ("ph", ArgValue::Number(ph)),
        ];
        s.call(false, "calibrate", &args).unwrap_err()
    };
    let invalid = CallError::Invalid;
    s.wait(10);
    let CallError::Policy(Decision::Deferred { retry_after_ms }) = ask(&mut s, "mid", 7.0) else {
        panic!("not steady yet");
    };
    s.wait(u64::from(retry_after_ms) / 1000 + 4);
    assert_eq!(ask(&mut s, "low", 4.0), invalid(Reject::Conflict("point")));
    assert_eq!(ask(&mut s, "mid", 4.0), invalid(Reject::Range("ph")));
    assert_eq!(ask(&mut s, "mid", 6.865), invalid(Reject::Range("ph")));
    assert_eq!(
        ask(&mut s, "mid", 7.0),
        CallError::Policy(Decision::NeedsConfirmation)
    );
    // Still in the first solution.
    s.calibrate("mid", 7.0).unwrap();
    s.wait(40);
    assert_eq!(ask(&mut s, "low", 4.0), invalid(Reject::Conflict("ph")));
    // On its way to the next one.
    s.world.borrow_mut().put("ph", 4.0);
    s.wait(10);
    assert!(matches!(
        ask(&mut s, "low", 4.0),
        CallError::Policy(Decision::Deferred { .. })
    ));
    assert_eq!(s.sent("Cal,mid"), 1);
    assert_eq!(s.sent("Cal,low"), 0);
}

#[test]
fn a_power_cut_during_a_calibration_loses_the_date() {
    let mut s = setup();
    s.calibrate_fully();
    s.wait(30);
    s.calibrate("high", 10.0).unwrap();
    s.restart();
    let ph = s.state()["calibration"]["ph"].take();
    assert_eq!(ph["status"], "calibrated");
    assert!(ph.get("at").is_none());
}

#[test]
fn a_date_that_was_not_saved_is_lost_but_never_wrong() {
    let mut s = setup();
    s.calibrate_fully();
    s.wait(30);
    UNIX.set(Some(TODAY + 5 * DAY));
    s.calibrate("high", 10.0).unwrap();
    s.flash.1.set(false);
    s.wait(5);
    assert_eq!(s.state()["calibration"]["ph"]["at"], "2026-12-22");
    s.restart();
    assert!(s.state()["calibration"]["ph"].get("at").is_none());
}

#[test]
fn frost_is_not_used_to_correct_the_ph() {
    let mut s = setup();
    s.world.borrow_mut().put("rtd", -5.0);
    s.wait(60);
    let state = s.state();
    assert_eq!(state["temperature_compensated"], false, "{state}");
    assert_eq!(s.sent("RT,0.00"), 0);
}

#[test]
fn it_calibrates_only_if_it_can_remember() {
    let mut s = setup();
    s.wait(40);
    s.flash.1.set(false);
    assert_eq!(s.calibrate("mid", 7.0).unwrap_err(), CallError::Transmit);
    s.wait(5);
    assert_eq!(s.sent("Cal,mid"), 0);
}

#[test]
fn an_old_value_is_never_reported() {
    let mut s = setup();
    s.wait(10);
    s.world.borrow_mut().fault = Fault::UartMode;
    s.wait(5);
    assert_eq!(s.state()["problem"], "no_answer");
    s.wait(10);
    assert_eq!(
        s.call(false, "read_state", &[]).unwrap_err(),
        CallError::Transmit
    );
    s.world.borrow_mut().fault = Fault::None;
    s.wait(10);
    let state = s.state();
    assert!(state.get("problem").is_none());
    assert_eq!(state["calibration"]["ph"]["status"], "uncalibrated");
}

#[test]
fn it_works_without_a_temperature_circuit() {
    let mut s = setup();
    s.world.borrow_mut().unplug("rtd");
    s.wait(10);
    let state = s.state();
    assert_eq!(state["ph"], 7.46);
    assert!(state.get("temperature").is_none());
    assert_eq!(
        state["calibration"],
        json!({"ph": {"status": "uncalibrated"}})
    );
    s.wait(60);
    assert_eq!(s.state()["steady"], true);
}

#[test]
fn it_works_over_mcp() {
    let mut s = setup();
    s.wait(40);
    let mut host = Host::new(PhMeter::new(s.bus.clone(), s.flash.clone(), CONFIG));
    for now in (s.now..s.now + 40_000).step_by(10) {
        s.world.borrow_mut().now_ms = now;
        host.poll(now);
    }
    let now = s.now + 40_000;
    let mut ask = |method: &str, mut params: Value| {
        params["_meta"] = json!({
            "io.modelcontextprotocol/protocolVersion": "2026-07-28",
            "io.modelcontextprotocol/clientInfo": {"name": "test", "version": "0"},
            "io.modelcontextprotocol/clientCapabilities": {"elicitation": {"form": {}}},
        });
        let request = json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params});
        host.handle(&request, now).unwrap()["result"].take()
    };
    let state = ask("resources/read", json!({"uri": "device://local/state"}));
    let text = state["contents"][0]["text"].as_str().unwrap();
    assert_eq!(serde_json::from_str::<Value>(text).unwrap()["ph"], 7.46);
    let calibrate = json!({"name": "calibrate", "arguments": {"point": "mid", "ph": 7}});
    assert_eq!(ask("tools/call", calibrate)["resultType"], "input_required");
}

/// Someone else calibrates the circuit, or connects another one.
fn calibrate_elsewhere(s: &mut Setup) {
    for command in ["Cal,mid,6.86", "Cal,low,4.01", "Cal,high,9.18"] {
        s.bus.write(0x63, command.as_bytes()).unwrap();
    }
}

fn result(state: &Value) -> &str {
    state["last_calibration"]["result"].as_str().unwrap()
}

#[test]
fn a_date_never_moves_to_another_circuit() {
    // Cut the cable at any time during a calibration.
    let mut results = std::collections::BTreeSet::new();
    for tenths in 0..60 {
        let mut s = setup();
        s.calibrate_fully();
        s.wait(30);
        s.wait_ms(tenths * 50);
        s.calibrate("high", 10.0).unwrap();
        s.wait_ms(tenths * 70);
        s.world.borrow_mut().fault = Fault::UartMode;
        s.wait(15);
        s.world.borrow_mut().fault = Fault::None;
        calibrate_elsewhere(&mut s);
        s.wait(10);
        for _ in 0..2 {
            let state = s.state();
            let ph = &state["calibration"]["ph"];
            assert_eq!(ph["status"], "calibrated");
            assert!(
                ph.get("at").is_none() && ph.get("points").is_none(),
                "{tenths}: {state}"
            );
            if state.get("last_calibration").is_some() {
                results.insert(result(&state).to_string());
            }
            s.restart();
            s.wait(5);
        }
    }
    assert!(
        results.contains("failed") && results.contains("done"),
        "{results:?}"
    );
}

#[test]
fn a_failed_calibration_keeps_the_date() {
    let mut failed = 0;
    for tenths in 0..40 {
        let mut s = setup();
        s.calibrate_fully();
        s.wait(30);
        s.wait_ms(tenths * 50);
        // Fails before the circuit has the command.
        s.world.borrow_mut().fault = Fault::UartMode;
        s.calibrate("high", 10.0).unwrap();
        s.wait(15);
        s.world.borrow_mut().fault = Fault::None;
        s.wait(10);
        assert_eq!(s.sent("Cal,high"), 1);
        failed += u32::from(result(&s.state()) == "failed");
        for _ in 0..2 {
            assert_eq!(
                s.state()["calibration"]["ph"]["at"],
                "2026-12-22",
                "{tenths}"
            );
            s.restart();
        }
    }
    assert_eq!(failed, 40);
}

#[test]
fn an_unclear_calibration_is_not_repeated_and_loses_the_date() {
    let mut s = setup();
    s.calibrate_fully();
    s.wait(30);
    s.calibrate("high", 10.0).unwrap();
    while s.sent("Cal,high") == 1 {
        s.wait_ms(10);
    }
    s.world.borrow_mut().fault = Fault::Forgetful;
    s.wait(5);
    s.world.borrow_mut().fault = Fault::None;
    s.wait(10);
    let state = s.state();
    assert_eq!(result(&state), "unclear");
    assert_eq!(s.sent("Cal,high"), 2);
    let ph = &state["calibration"]["ph"];
    assert_eq!(ph["status"], "calibrated");
    assert!(ph.get("at").is_none() && ph.get("points").is_none());
}

#[test]
fn the_old_calibration_is_not_reported_during_a_new_one() {
    let mut s = setup();
    s.calibrate_fully();
    s.put(7.0);
    let mut state = s.calibrate("mid", 7.0).unwrap();
    while result(&state) == "running" {
        assert_eq!(state["calibration"], json!({"ph": {"status": "unknown"}}));
        let args = [
            ("point", ArgValue::Str("mid")),
            ("ph", ArgValue::Number(7.0)),
        ];
        let again = s.call(true, "calibrate", &args).unwrap_err();
        assert!(matches!(
            again,
            CallError::Policy(Decision::Deferred { .. })
        ));
        s.wait_ms(10);
        state = s.state();
    }
    // Complete as soon as it's done.
    let ph = &state["calibration"]["ph"];
    assert_eq!(
        (&ph["status"], &ph["points"]),
        (&json!("calibrated"), &json!([7]))
    );
}

#[test]
fn a_repeated_key_calibrates_once() {
    let mut s = setup();
    s.put(7.0);
    let ask = |s: &mut Setup, key, confirmed, ph| {
        let args = [
            ("point", ArgValue::Str("mid")),
            ("ph", ArgValue::Number(ph)),
        ];
        let meta = CallMeta {
            now_ms: s.now,
            confirmed,
            idempotency_key: Some(key),
            ..CallMeta::default()
        };
        s.meter
            .call("calibrate", &mut args.into_iter(), meta, &mut String::new())
    };
    assert_eq!(ask(&mut s, 1, true, 7.0), Ok(Outcome::Applied));
    s.wait(40);
    // Not even a question, and also in another solution.
    assert_eq!(ask(&mut s, 1, false, 7.0), Ok(Outcome::Applied));
    s.put(4.0);
    assert_eq!(ask(&mut s, 1, true, 7.0), Ok(Outcome::Applied));
    let reused = CallError::Policy(Decision::KeyReused);
    assert_eq!(ask(&mut s, 1, true, 6.9), Err(reused));
    s.put(7.0);
    assert_eq!(s.sent("Cal,mid"), 1);
    assert_eq!(ask(&mut s, 2, true, 7.0), Ok(Outcome::Applied));
    s.wait(5);
    assert_eq!(s.sent("Cal,mid"), 2);
}

#[test]
fn an_impossible_clock_is_not_believed() {
    let mut s = setup();
    s.calibrate_fully();
    UNIX.set(Some(TODAY - 400 * DAY));
    // The clock is surely wrong, not the date.
    assert_eq!(s.state()["calibration"]["ph"]["at"], "2026-12-22");
    s.wait(30);
    s.calibrate("high", 10.0).unwrap();
    s.wait(5);
    UNIX.set(Some(TODAY));
    assert!(s.state()["calibration"]["ph"].get("at").is_none());

    UNIX.set(Some(TODAY + 50 * DAY));
    s.calibrate_fully();
    UNIX.set(Some(TODAY + 20 * DAY));
    let ph = &s.state()["calibration"]["ph"];
    assert!(ph.get("at").is_none() && ph.get("due").is_none());
    assert_eq!(ph["points"], json!([4, 7, 10]));
}

#[test]
fn a_lost_temperature_is_not_used_any_more() {
    let mut s = setup();
    s.wait(10);
    s.world.borrow_mut().unplug("rtd");
    s.wait(30);
    assert!(s.state().get("temperature").is_none());
    let last = s
        .world
        .borrow()
        .log
        .iter()
        .rev()
        .find(|c| c.starts_with("RT,"))
        .cloned();
    assert_eq!(last.as_deref(), Some("RT,25.00"));
}

#[test]
fn an_approval_does_not_go_to_the_next_circuit() {
    let mut s = setup();
    s.calibrate_fully();
    s.wait(30);
    // Approved while a reading is under way, which then fails.
    let readings = s.sent("RT,");
    while s.sent("RT,") == readings {
        s.wait_ms(10);
    }
    s.calibrate("high", 10.0).unwrap();
    s.world.borrow_mut().fault = Fault::UartMode;
    while s.state().get("problem").is_none() {
        s.wait_ms(10);
    }
    s.world.borrow_mut().fault = Fault::None;
    s.wait(10);
    assert_eq!(s.sent("Cal,high"), 1);
    assert_eq!(result(&s.state()), "failed");
}

#[test]
fn a_quick_swap_is_noticed() {
    for with_temperature in [true, false] {
        for (seconds, moment) in (1..=9).flat_map(|s| (0..12).map(move |m| (s, m * 170))) {
            let mut s = setup();
            if !with_temperature {
                s.world.borrow_mut().unplug("rtd");
            }
            s.calibrate_fully();
            s.wait(30);
            s.wait_ms(moment);
            s.world.borrow_mut().fault = Fault::UartMode;
            s.wait(seconds);
            s.world.borrow_mut().fault = Fault::None;
            calibrate_elsewhere(&mut s);
            // Try to add a point at once, before the regular check.
            let accepted = moment % 340 == 0 && s.calibrate("high", 10.0).is_ok();
            s.wait(70);
            let state = s.state();
            if accepted {
                assert_eq!(result(&state), "failed");
                assert_eq!(s.sent("Cal,high,10.00"), 1);
            }
            // And after the check.
            s.calibrate("high", 10.0).unwrap();
            s.wait(5);
            for state in [state, s.state()] {
                let ph = &state["calibration"]["ph"];
                assert_eq!(ph["status"], "calibrated");
                assert!(
                    ph.get("at").is_none() && ph.get("points").is_none(),
                    "{state}"
                );
            }
        }
    }
}

#[test]
fn checking_the_circuit_does_not_disturb_anything() {
    let mut s = setup();
    s.calibrate_fully();
    s.wait(30);
    let before = s.sent("Slope,?");
    for _ in 0..3000 {
        s.wait_ms(100);
        let state = s.state();
        assert_eq!(state["calibration"]["ph"]["at"], "2026-12-22");
        assert_eq!(state["steady"], true);
    }
    assert_eq!(s.sent("Slope,?") - before, 5);
}

#[test]
fn a_repeated_key_without_a_reading_is_not_called_a_failure() {
    let mut s = setup();
    s.put(7.0);
    let ask = |s: &mut Setup, key| {
        let args = [
            ("point", ArgValue::Str("mid")),
            ("ph", ArgValue::Number(7.0)),
        ];
        let meta = CallMeta {
            now_ms: s.now,
            confirmed: true,
            idempotency_key: Some(key),
            ..CallMeta::default()
        };
        s.meter
            .call("calibrate", &mut args.into_iter(), meta, &mut String::new())
    };
    ask(&mut s, 1).unwrap();
    s.wait(5);
    s.world.borrow_mut().fault = Fault::UartMode;
    s.wait(15);
    assert_eq!(ask(&mut s, 1), Err(CallError::UnknownDelivery));
    assert_eq!(ask(&mut s, 2), Err(CallError::Transmit));
}

#[test]
fn one_date_in_the_future_hides_all() {
    let mut s = setup();
    s.put(7.0);
    UNIX.set(Some(TODAY + 900 * DAY));
    s.calibrate("mid", 7.0).unwrap();
    s.put(4.0);
    UNIX.set(Some(TODAY));
    s.calibrate("low", 4.0).unwrap();
    s.wait(5);
    let ph = &s.state()["calibration"]["ph"];
    assert_eq!(ph["points"], json!([4, 7]));
    assert!(ph.get("at").is_none());
}

#[test]
fn a_circuit_that_does_not_tell_its_slope_can_be_calibrated() {
    let mut s = setup();
    s.world.borrow_mut().fault = Fault::NoSlope;
    s.put(7.0);
    s.calibrate("mid", 7.0).unwrap();
    s.wait(8);
    let state = s.state();
    assert_eq!(result(&state), "done");
    assert_eq!(
        state["calibration"],
        json!({"ph": {"status": "calibrated"}})
    );
}

#[test]
fn an_older_reading_is_not_called_calibrated() {
    for fault in [Fault::None, Fault::Forgetful] {
        let mut s = setup();
        s.wait(40);
        let mut state = s.calibrate("mid", 7.0).unwrap();
        while s.sent("Cal,mid") == 0 {
            s.wait_ms(10);
        }
        s.world.borrow_mut().fault = fault;
        s.wait_ms(1000);
        s.world.borrow_mut().fault = Fault::None;
        while result(&state) == "running" {
            assert_eq!(state["calibration"]["ph"]["status"], "unknown");
            s.wait_ms(10);
            state = s.state();
        }
        // The circuit was calibrated in both cases, but only once it's known.
        assert_eq!(state["ph"], 7.0, "{state}");
        let done = fault == Fault::None;
        assert_eq!(result(&state), if done { "done" } else { "unclear" });
        assert_eq!(state["calibration"]["ph"].get("at").is_some(), done);
    }
}
