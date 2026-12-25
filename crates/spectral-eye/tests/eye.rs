//! The eye in a simulated room.

use mcp_device::device::{CallError, CallMeta, Device};
use mcp_device::guard::Decision;
use mcp_device::outcome::Outcome;
use mcp_device::validate::{ArgValue, Reject};
use serde_json::{Value, json};
use spectral_eye::Eye;
use spectral_eye::sim::{Fault, Light, Object, Room, SimSensor, World, room};

struct Setup {
    room: Room,
    eye: Eye<SimSensor>,
    now: u64,
    events: Vec<&'static str>,
}

/// Not calibrated yet.
fn new() -> Setup {
    let (room, sensor) = room();
    let mut s = Setup {
        room,
        eye: Eye::new(sensor),
        now: 0,
        events: vec![],
    };
    s.wait(1000);
    s
}

fn calibrated() -> Setup {
    let mut s = new();
    assert_eq!(s.calibrate("empty")["result"], "done");
    s.set(|w| w.object = Some(Object::White));
    assert_eq!(s.calibrate("white")["result"], "done");
    s.set(|w| w.object = None);
    s
}

impl Setup {
    fn set(&mut self, change: impl FnOnce(&mut World)) {
        change(&mut self.room.borrow_mut());
        self.wait(3000);
    }

    fn wait(&mut self, ms: u64) {
        for _ in 0..ms / 10 {
            self.now += 10;
            self.room.borrow_mut().now_ms = self.now;
            self.events
                .extend(self.eye.poll(self.now, &mut String::new()));
        }
    }

    fn call(
        &mut self,
        tool: &str,
        point: Option<&str>,
        meta: CallMeta,
    ) -> Result<Value, CallError> {
        let mut args = point.map(|p| ("point", ArgValue::Str(p))).into_iter();
        let meta = CallMeta {
            now_ms: self.now,
            ..meta
        };
        let mut out = String::new();
        let outcome = self.eye.call(tool, &mut args, meta, &mut out)?;
        assert_eq!(outcome, Outcome::Applied);
        assert!(out.len() < 1000, "too long for a small buffer: {out}");
        Ok(serde_json::from_str(&out).expect(&out))
    }

    fn try_state(&mut self) -> Result<Value, CallError> {
        self.call("read_state", None, CallMeta::default())
    }

    fn state(&mut self) -> Value {
        self.try_state().unwrap()
    }

    fn start_calibrating(&mut self, point: &str) -> Result<Value, CallError> {
        let confirmed = CallMeta {
            confirmed: true,
            ..CallMeta::default()
        };
        self.call("calibrate", Some(point), confirmed)
    }

    fn calibrate(&mut self, point: &str) -> Value {
        let state = self.start_calibrating(point).unwrap();
        assert_eq!(state["last_calibration"]["result"], "running");
        assert_eq!(state["calibration"]["look"]["status"], "unknown");
        self.wait(5000);
        self.state()["last_calibration"].take()
    }

    fn look(&mut self) -> Value {
        let state = self.call("look", None, CallMeta::default()).unwrap();
        assert_eq!(state["look"]["status"], "looking");
        assert!(state["look"]["ready_in_ms"].as_u64().unwrap() > 0);
        self.wait(5000);
        self.state()["look"].take()
    }
}

fn rgb(look: &Value) -> [i32; 3] {
    let hex = look["color"].as_str().unwrap_or_else(|| panic!("{look}"));
    [1, 3, 5].map(|i| i32::from_str_radix(&hex[i..i + 2], 16).unwrap())
}

const LIGHTS: [Light; 3] = [Light::Daylight, Light::Incandescent, Light::Led];

#[test]
fn colours_are_the_same_in_any_light() {
    let mut s = calibrated();
    for light in LIGHTS {
        for lux in [0.0, 5.0, 100.0] {
            for (object, name, expected) in Object::ALL {
                s.set(|w| (w.light, w.lux, w.object) = (light, lux, Some(object)));
                let look = s.look();
                assert_eq!(look["seen"], "object", "{name} {light:?} {lux}: {look}");
                assert_eq!(look["self_check"], "passed");
                if look.get("color").is_none() {
                    // It sends back 3 % of the lamp's light.
                    assert_eq!((name, lux), ("black", 100.0), "{light:?}: {look}");
                    assert!(look["hint"].as_str().unwrap().contains("colour"));
                    continue;
                }
                // It makes strong colours a bit weaker, most of all the red in
                // green, where people hardly see it.
                for (got, expected) in rgb(&look).into_iter().zip(expected) {
                    let expected = i32::from(expected);
                    let allowed = if expected < 0x20 { 90 } else { 25 };
                    let off = (got - expected).abs();
                    assert!(off <= allowed, "{name} {light:?} {lux}: {look}");
                }
            }
        }
    }
}

#[test]
fn it_never_says_that_nothing_is_there_when_it_cannot_tell() {
    let mut s = calibrated();
    let mut unknown = 0;
    for light in LIGHTS {
        for lux in [300.0, 1000.0, 3000.0, 10_000.0, 100_000.0] {
            for object in [Object::Grey, Object::Red, Object::Blue, Object::Green] {
                s.set(|w| (w.light, w.lux, w.object) = (light, lux, Some(object)));
                let look = s.look();
                assert_ne!(look["seen"], "nothing", "{object:?} {light:?} {lux}");
                if look["seen"] == "unknown" {
                    unknown += 1;
                    let hint = look["hint"].as_str().unwrap();
                    assert!(hint.contains("too bright"), "{look}");
                }
            }
            s.set(|w| w.object = None);
            assert_ne!(s.look()["seen"], "object", "{light:?} {lux}");
        }
    }
    assert!(unknown > 0);
}

#[test]
fn the_room() {
    let mut s = new();
    for (light, name, hz) in [
        (Light::Daylight, "daylight", 0),
        (Light::Incandescent, "incandescent", 100),
        (Light::Led, "led_or_fluorescent", 100),
    ] {
        for lux in [10.0, 300.0, 50_000.0] {
            s.set(|w| (w.light, w.lux) = (light, lux));
            let state = s.state();
            assert_eq!(state["light"], name, "{state}");
            assert_eq!(state["flicker_hz"], hz);
            let off = state["lux"].as_f64().unwrap() / lux;
            assert!((0.9..1.1).contains(&off), "{lux}: {state}");
            assert!(state["age_s"].as_u64().unwrap() <= 1);
        }
    }
    s.set(|w| w.lux = 0.0);
    let state = s.state();
    assert_eq!(state["light"], "dark");
    assert!(state["lux"].as_f64().unwrap() < 0.5);
    assert!(state.get("flicker_hz").is_none());
    assert_eq!(state["look"], json!({"status": "none"}));
}

#[test]
fn a_dark_room_is_not_a_broken_eye() {
    let mut s = calibrated();
    s.set(|w| w.lux = 0.0);
    let dark = s.look();
    assert_eq!(dark["seen"], "nothing");
    assert_eq!(dark["self_check"], "passed");
    assert!(dark.get("hint").is_none() && dark.get("color").is_none());

    // With something right in front, it can't know whether the room is dark.
    s.set(|w| (w.lux, w.covered, w.object) = (200.0, true, Some(Object::Red)));
    assert_eq!(s.state()["light"], "dark");
    let covered = s.look();
    assert_eq!(covered["seen"], "object");
    assert!(covered["hint"].as_str().unwrap().contains("may cover it"));

    s.set(|w| (w.covered, w.object) = (false, None));
    for fault in [Fault::LampDead, Fault::Blind] {
        for lux in [0.0, 200.0] {
            s.set(|w| (w.fault, w.lux) = (fault, lux));
            let broken = s.look();
            assert_eq!(broken["self_check"], "failed", "{fault:?} {lux}");
            assert_eq!(broken["seen"], "unknown");
            assert!(broken["hint"].as_str().unwrap().contains("don't trust it"));
        }
    }
}

#[test]
fn without_a_calibration_it_only_knows_that_it_works() {
    let mut s = new();
    s.set(|w| w.object = Some(Object::Red));
    let look = s.look();
    assert_eq!(look["self_check"], "passed");
    assert_eq!(look["seen"], "unknown");
    assert!(look.get("color").is_none());
    assert!(look["hint"].as_str().unwrap().starts_with("Calibrate"));
    s.set(|w| w.fault = Fault::LampDead);
    let look = s.look();
    assert_eq!(look["self_check"], "inconclusive");
    assert!(look["hint"].as_str().unwrap().contains("something white"));

    // With one of two points, it sees that there is something, but not its colour.
    s.set(|w| (w.fault, w.object) = (Fault::None, None));
    assert_eq!(s.calibrate("empty")["result"], "done");
    assert_eq!(s.state()["calibration"]["look"]["status"], "uncalibrated");
    assert_eq!(s.look()["seen"], "unknown");
    s.set(|w| w.object = Some(Object::Red));
    let look = s.look();
    assert_eq!(look["seen"], "object");
    assert!(look.get("color").is_none());
}

#[test]
fn distance_changes_the_brightness_but_not_the_hue() {
    let mut s = calibrated();
    let hue = |[r, g, b]: [i32; 3]| (r > 2 * g && r > 2 * b, r);
    let mut before = 256;
    for distance in [0.8, 1.0, 1.4, 2.0] {
        s.set(|w| (w.object, w.distance) = (Some(Object::Red), distance));
        let (red, brightness) = hue(rgb(&s.look()));
        assert!(red && brightness < before, "{distance}");
        before = brightness;
    }
    // Far closer than the paper was.
    s.set(|w| w.distance = 0.3);
    let look = s.look();
    assert!(look["reflectance"]["640"].as_u64().unwrap() > 100);
    assert_eq!(rgb(&look)[0], 255);
    assert!(hue(rgb(&look)).0);
    s.set(|w| w.distance = 20.0);
    assert_eq!(s.look()["seen"], "nothing");
}

#[test]
fn a_calibration_that_cannot_be_right_is_refused() {
    let mut s = new();
    // The paper is compared with nothing, so that comes first.
    assert_eq!(
        s.start_calibrating("white"),
        Err(CallError::Invalid(Reject::Conflict("point")))
    );
    assert_eq!(s.calibrate("empty")["result"], "done");
    let failed = |problem: &str, got: Value| {
        assert_eq!(got["result"], "failed");
        assert_eq!(got["problem"], problem);
        assert!(got["hint"].is_string());
    };
    failed("too_weak", s.calibrate("white"));
    s.set(|w| (w.object, w.distance) = (Some(Object::White), 6.0));
    failed("too_weak", s.calibrate("white"));
    assert_eq!(s.state()["calibration"]["look"]["status"], "uncalibrated");

    s.set(|w| w.distance = 1.0);
    assert_eq!(s.calibrate("white")["result"], "done");
    let calibration = json!({"look": {"status": "calibrated", "points": [0, 100]}});
    assert_eq!(s.state()["calibration"], calibration);
    // A failed one changes nothing.
    s.set(|w| w.object = None);
    failed("too_weak", s.calibrate("white"));
    s.set(|w| w.fault = Fault::Stuck);
    s.now += 1;
    failed("no_answer", {
        s.start_calibrating("empty").unwrap();
        s.wait(2000);
        s.state()["last_calibration"].take()
    });
    assert_eq!(s.state()["calibration"], calibration);

    // But a new empty one erases white, and what was seen with the old one.
    s.set(|w| (w.fault, w.object) = (Fault::None, Some(Object::Blue)));
    assert!(s.look().get("color").is_some());
    s.set(|w| w.object = None);
    assert_eq!(s.calibrate("empty")["result"], "done");
    assert_eq!(s.state()["look"], json!({"status": "none"}));
    assert_eq!(s.state()["calibration"]["look"]["status"], "uncalibrated");
}

#[test]
fn a_person_must_approve_a_calibration_and_it_runs_once() {
    let mut s = new();
    let once = |confirmed| CallMeta {
        confirmed,
        idempotency_key: Some(7),
        ..CallMeta::default()
    };
    let needs = Err(CallError::Policy(Decision::NeedsConfirmation));
    assert_eq!(s.call("calibrate", Some("empty"), once(false)), needs);
    assert!(s.room.borrow().flashes_ms.is_empty());
    s.call("calibrate", Some("empty"), once(true)).unwrap();
    // Nothing else can use the lamp meanwhile.
    for result in [
        s.start_calibrating("empty"),
        s.call("look", None, CallMeta::default()),
    ] {
        let deferred = matches!(
            result,
            Err(CallError::Policy(Decision::Deferred {
                retry_after_ms: 1..
            }))
        );
        assert!(deferred, "{result:?}");
    }
    s.wait(5000);
    let flashes = s.room.borrow().flashes_ms.len();
    s.call("calibrate", Some("empty"), once(true)).unwrap();
    s.wait(5000);
    assert_eq!(s.room.borrow().flashes_ms.len(), flashes);
    // A retry isn't called a failure, only because there is no reading now.
    s.set(|w| w.fault = Fault::NoAnswer);
    s.wait(10_000);
    let retry = s.call("calibrate", Some("empty"), once(true));
    assert_eq!(retry, Err(CallError::UnknownDelivery));
    assert_eq!(s.start_calibrating("empty"), Err(CallError::Transmit));
}

#[test]
fn a_sensor_that_stops_answering_is_noticed() {
    for fault in [Fault::NoAnswer, Fault::Stuck] {
        let mut s = calibrated();
        s.call("look", None, CallMeta::default()).unwrap();
        s.wait(200);
        s.room.borrow_mut().fault = fault;
        s.wait(2000);
        let look = s.state()["look"].take();
        assert_eq!(look["status"], "failed");
        assert_eq!(look["problem"], "no_answer");
        // An old reading isn't given as a new one.
        s.wait(10_000);
        assert_eq!(s.try_state(), Err(CallError::Transmit));
        s.set(|w| w.fault = Fault::None);
        assert_eq!(s.look()["seen"], "nothing");
    }
}

#[test]
fn light_that_changes_during_the_flash_is_not_taken_for_an_object() {
    let mut s = calibrated();
    let mut unsteady = 0;
    for moment in 0..60 {
        for (from, to) in [(200.0, 260.0), (260.0, 200.0), (20.0, 2000.0)] {
            s.set(|w| w.lux = from);
            s.call("look", None, CallMeta::default()).unwrap();
            s.wait(moment * 10);
            s.set(|w| w.lux = to);
            let look = s.state()["look"].take();
            assert_ne!(look["seen"], "object", "{moment}: {look}");
            assert_ne!(look["self_check"], "failed", "{moment}: {look}");
            unsteady += u32::from(look["problem"] == "unsteady");
        }
    }
    assert!(unsteady > 0);
}

#[test]
fn the_lamp_flashes_less_than_three_times_a_second() {
    let mut s = calibrated();
    for lux in [0.0, 100_000.0, 0.0] {
        s.set(|w| w.lux = lux);
        for _ in 0..10 {
            s.call("look", None, CallMeta::default()).unwrap();
            while s.state()["look"]["status"] == "looking" {
                s.wait(10);
            }
        }
    }
    let room = s.room.borrow();
    assert!(room.flashes_ms.len() > 30);
    for pair in room.flashes_ms.windows(2) {
        assert!(pair[1] - pair[0] >= 400, "{pair:?}");
    }
    // Looking at the room needs no lamp.
    let flashes = room.flashes_ms.len();
    drop(room);
    s.wait(60_000);
    assert_eq!(s.room.borrow().flashes_ms.len(), flashes);
}

#[test]
fn each_look_ends_with_an_event() {
    let mut s = calibrated();
    s.events.clear();
    s.look();
    assert_eq!(s.events, ["look"]);
    s.calibrate("empty");
    assert_eq!(s.events, ["look", "calibration"]);
}

/// The event since the last call. There must be at most one.
fn light_changed(s: &mut Setup, ms: u64) -> Option<Value> {
    let mut found = None;
    for _ in 0..ms / 10 {
        s.now += 10;
        s.room.borrow_mut().now_ms = s.now;
        let mut out = String::new();
        if s.eye.poll(s.now, &mut out) == Some("light_changed") {
            assert!(found.is_none(), "twice");
            found = Some(serde_json::from_str(&out).unwrap());
        }
    }
    found
}

fn change(s: &mut Setup, ms: u64, change: impl FnOnce(&mut World)) -> Option<Value> {
    change(&mut s.room.borrow_mut());
    light_changed(s, ms)
}

#[test]
fn a_lamp_that_goes_on_or_off_is_an_event() {
    for light in LIGHTS {
        let mut s = new();
        s.set(|w| (w.light, w.lux) = (light, 0.5));
        light_changed(&mut s, 20_000);
        let event = change(&mut s, 4000, |w| w.lux = 100.0).expect("on");
        assert_eq!(event["previous_light"], "dark");
        assert!(
            (90..110).contains(&event["lux"].as_i64().unwrap()),
            "{event}"
        );
        assert_eq!(s.state()["light"], event["light"]);
        light_changed(&mut s, 10_000);
        let event = change(&mut s, 4000, |w| w.lux = 0.0).expect("off");
        assert_eq!(event["light"], "dark");
        assert!(event["lux"].as_f64().unwrap() < 0.3, "{event}");
    }
}

#[test]
fn another_kind_of_light_is_an_event() {
    let mut s = new();
    s.set(|w| (w.light, w.lux) = (Light::Daylight, 200.0));
    light_changed(&mut s, 20_000);
    for (light, name) in [
        (Light::Led, "led_or_fluorescent"),
        (Light::Incandescent, "incandescent"),
        (Light::Daylight, "daylight"),
    ] {
        let event = change(&mut s, 20_000, |w| w.light = light).expect(name);
        assert_eq!(event["light"], name);
    }
}

#[test]
fn small_or_short_changes_are_no_event() {
    let mut s = new();
    s.set(|w| (w.light, w.lux) = (Light::Daylight, 200.0));
    light_changed(&mut s, 20_000);
    assert_eq!(light_changed(&mut s, 60_000), None);
    for lux in [100.0, 390.0, 200.0] {
        assert_eq!(change(&mut s, 20_000, |w| w.lux = lux), None, "{lux}");
    }
    // Someone walks past.
    for _ in 0..20 {
        assert_eq!(change(&mut s, 1000, |w| w.covered = true), None);
        assert_eq!(change(&mut s, 3000, |w| w.covered = false), None);
    }
    // Its own lamp.
    for _ in 0..5 {
        s.call("look", None, CallMeta::default()).unwrap();
        assert_eq!(light_changed(&mut s, 5000), None);
    }
}

/// Only what is left after a while counts, so that an agent isn't woken all the time.
#[test]
fn events_keep_their_distance() {
    let mut s = new();
    s.set(|w| w.lux = 200.0);
    light_changed(&mut s, 20_000);
    assert!(change(&mut s, 3000, |w| w.lux = 0.0).is_some());
    assert_eq!(change(&mut s, 3000, |w| w.lux = 200.0), None, "too soon");
    let event = light_changed(&mut s, 10_000).expect("later");
    assert_eq!(event["previous_light"], "dark");

    assert!(change(&mut s, 13_000, |w| w.lux = 0.0).is_some());
    assert!(change(&mut s, 13_000, |w| w.lux = 200.0).is_some());
}

/// Dusk, from 10 000 lux to nothing.
#[test]
fn slow_changes_are_reported_now_and_then() {
    let mut s = new();
    s.set(|w| w.lux = 10_000.0);
    light_changed(&mut s, 20_000);
    let (mut lux, mut events) = (10_000.0, vec![]);
    while lux > 0.1 {
        lux *= 0.97;
        events.extend(change(&mut s, 5000, |w| w.lux = lux));
    }
    assert!((7..=9).contains(&events.len()), "{events:?}");
    assert_eq!(events.last().unwrap()["light"], "dark");
}

#[test]
fn a_silent_sensor_is_no_event() {
    let mut s = new();
    light_changed(&mut s, 20_000);
    assert_eq!(change(&mut s, 30_000, |w| w.fault = Fault::NoAnswer), None);
    assert!(s.try_state().is_err());
    assert_eq!(change(&mut s, 30_000, |w| w.fault = Fault::None), None);
}
