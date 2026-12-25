//! The whiskers in a simulated room.

use mcp_device::device::{CallError, CallMeta, Device};
use mcp_device::outcome::Outcome;
use serde_json::{Value, json};
use whiskers::sim::{Fault, OBJECT, Object, Room, SimSensor, Surface, World, room};
use whiskers::{Frame, Sensor, Whiskers, ZONES, Zone};

struct Setup {
    room: Room,
    whiskers: Whiskers<SimSensor>,
    now: u64,
    events: Vec<(u64, Value)>,
}

fn setup() -> Setup {
    let (room, sensor) = room();
    let mut s = Setup {
        room,
        whiskers: Whiskers::new(sensor),
        now: 0,
        events: vec![],
    };
    s.wait(3000);
    s
}

impl Setup {
    fn set(&mut self, change: impl FnOnce(&mut World)) {
        change(&mut self.room.borrow_mut());
    }

    fn wait(&mut self, ms: u64) {
        for _ in 0..ms / 10 {
            self.now += 10;
            self.room.borrow_mut().now_ms = self.now;
            let mut out = String::new();
            if let Some(name) = self.whiskers.poll(self.now, &mut out) {
                assert_eq!(name, "something_moved");
                assert!(out.len() < 192, "too long for the log of events: {out}");
                self.events
                    .push((self.now, serde_json::from_str(&out).expect(&out)));
            }
        }
    }

    /// Change something, and return the event that follows.
    fn event(&mut self, change: impl FnOnce(&mut World)) -> Value {
        self.wait(10_000);
        self.events.clear();
        self.set(change);
        let since = self.now;
        self.wait(10_000);
        assert_eq!(self.events.len(), 1, "{:?}", self.events);
        let (at, event) = self.events.remove(0);
        assert!((1500..4000).contains(&(at - since)), "after {}", at - since);
        event
    }

    fn quiet(&mut self, ms: u64) {
        self.wait(ms);
        assert_eq!(self.events, []);
    }

    fn call(&mut self, tool: &str) -> Result<Value, CallError> {
        let meta = CallMeta {
            now_ms: self.now,
            ..CallMeta::default()
        };
        let mut out = String::new();
        let outcome = self
            .whiskers
            .call(tool, &mut std::iter::empty(), meta, &mut out)?;
        assert_eq!(outcome, Outcome::Applied);
        assert!(out.len() < 1000, "too long for a small buffer: {out}");
        Ok(serde_json::from_str(&out).expect(&out))
    }

    fn state(&mut self) -> Value {
        self.call("read_state").unwrap()
    }

    fn map(&mut self) -> Vec<Vec<String>> {
        let state = self.call("read_map").unwrap();
        let rows = state["map_cm"].as_array().unwrap();
        let cells = |row: &Value| {
            let row = row.as_str().unwrap();
            row.split(' ').map(String::from).collect::<Vec<_>>()
        };
        let map: Vec<_> = rows.iter().map(cells).collect();
        assert!(map.len() == 8 && map.iter().all(|row| row.len() == 8));
        map
    }
}

fn near(value: &Value, expected: u64) {
    let got = value.as_u64().unwrap();
    // The datasheet's 1.5 cm or 8 %, and some more since the nearest of 64 counts.
    let allowed = (expected * 8).div_ceil(100).max(2);
    assert!(got.abs_diff(expected) <= allowed, "{got}, not {expected}");
}

#[test]
fn a_wall_and_something_in_front() {
    let mut s = setup();
    let state = s.state();
    assert_eq!(state["feels"], "something");
    near(&state["nearest_cm"], 120);
    assert_eq!(
        (&state["where"], &state["zones"]),
        (&json!("middle"), &json!(64))
    );
    assert_eq!(state["source"], "measured");
    assert!(state.get("hint").is_none(), "{state}");

    for (right_cm, up_cm, place) in [
        (0.0, 0.0, "middle"),
        (-15.0, 0.0, "left"),
        (15.0, 0.0, "right"),
        (0.0, 15.0, "top"),
        (0.0, -15.0, "bottom"),
        (-15.0, 15.0, "top_left"),
        (15.0, -15.0, "bottom_right"),
    ] {
        let object = Object {
            right_cm,
            up_cm,
            size_cm: 10.0,
            ..OBJECT
        };
        s.set(|w| w.object = Some(object));
        s.wait(3000);
        let state = s.state();
        near(&state["nearest_cm"], 50);
        assert_eq!(state["where"], place, "{state}");
        assert_eq!(state["zones"], 4, "{state}");
    }
}

#[test]
fn the_map_is_as_the_whiskers_look() {
    let mut s = setup();
    let corner = Object {
        right_cm: 20.0,
        up_cm: 20.0,
        ..OBJECT
    };
    s.set(|w| (w.object, w.wall_cm) = (Some(corner), None));
    s.wait(1000);
    let map = s.map();
    let zone = |row: usize, column: usize| map[row][column].as_str();
    assert!(
        ["48", "49", "50", "51", "52"].contains(&zone(0, 7)),
        "{map:?}"
    );
    assert_eq!((zone(0, 0), zone(7, 7), zone(7, 0)), (".", ".", "."));
}

#[test]
fn nothing_and_unsure_are_different() {
    let mut s = setup();
    s.set(|w| w.wall_cm = None);
    s.wait(5000);
    let state = s.state();
    assert_eq!(state["feels"], "nothing");
    assert_eq!(state["last_felt_s"], 5, "{state}");
    assert!(state.get("nearest_cm").is_none() && state.get("hint").is_none());

    // At the end of its reach.
    s.set(|w| w.wall_cm = Some(360.0));
    s.wait(2000);
    let state = s.state();
    assert!(state["unsure_zones"].as_u64().unwrap() > 20, "{state}");
    assert!(s.map().iter().flatten().any(|cell| cell == "?"));
    // Something black in the sun could be missed. It must say so if it can.
    let black = Object {
        surface: Surface::Black,
        distance_cm: 41.0,
        size_cm: 90.0,
        ..OBJECT
    };
    s.set(|w| (w.wall_cm, w.object, w.sunny) = (None, Some(black), true));
    s.wait(2000);
    assert_ne!(s.state()["feels"], "nothing");
}

/// A sensor that gives this frame again and again.
struct Always(Zone);

impl Sensor for Always {
    fn take(&mut self) -> Option<Frame> {
        Some([self.0; ZONES])
    }
}

#[test]
fn unsure_everywhere_is_unknown() {
    let mut whiskers = Whiskers::new(Always(Zone::Unsure));
    whiskers.poll(0, &mut String::new());
    let mut out = String::new();
    whiskers
        .call(
            "read_state",
            &mut std::iter::empty(),
            CallMeta::default(),
            &mut out,
        )
        .unwrap();
    let state: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(state["feels"], "unknown");
    assert_eq!(state["unsure_zones"], 64);
    assert!(state["hint"].as_str().unwrap().starts_with("Something may"));
}

#[test]
fn it_admits_that_it_may_be_broken() {
    let (room, sensor) = room();
    room.borrow_mut().fault = Fault::NoLaser;
    let mut s = Setup {
        room,
        whiskers: Whiskers::new(sensor),
        now: 0,
        events: vec![],
    };
    s.wait(1000);
    let state = s.state();
    assert_eq!(state["feels"], "nothing");
    assert!(
        state["hint"].as_str().unwrap().contains("broken"),
        "{state}"
    );
    // It worked before, so an empty room is likely. But it says since when.
    let mut s = setup();
    s.set(|w| w.fault = Fault::NoLaser);
    s.wait(60_000);
    assert_eq!(s.state()["last_felt_s"], 60);
}

#[test]
fn covered() {
    let mut s = setup();
    s.set(|w| w.covered = true);
    s.wait(3000);
    let state = s.state();
    assert!(state["nearest_cm"].as_u64().unwrap() < 2);
    assert!(
        state["hint"].as_str().unwrap().contains("covers"),
        "{state}"
    );
}

#[test]
fn an_old_reading_is_no_reading() {
    let mut s = setup();
    s.set(|w| w.fault = Fault::NoAnswer);
    s.wait(2000);
    assert_eq!(s.state()["age_s"], 2);
    s.wait(1500);
    assert_eq!(s.call("read_state"), Err(CallError::Transmit));
    assert_eq!(s.call("read_map"), Err(CallError::Transmit));
    s.set(|w| w.fault = Fault::None);
    s.wait(500);
    assert_eq!(s.state()["age_s"], 0);
}

#[test]
fn something_comes_moves_and_goes() {
    let mut s = setup();
    let event = s.event(|w| {
        w.object = Some(Object {
            right_cm: -12.0,
            ..OBJECT
        })
    });
    assert_eq!(
        (&event["change"], &event["where"]),
        (&json!("closer"), &json!("left"))
    );
    near(&event["distance_cm"], 50);
    near(&event["previous_cm"], 120);
    assert_eq!(event["zones"], 16, "{event}");

    let event = s.event(|w| w.object.as_mut().unwrap().right_cm = 12.0);
    assert_eq!(
        (&event["change"], &event["where"]),
        (&json!("moved"), &json!("right"))
    );
    near(&event["distance_cm"], 50);

    let event = s.event(|w| w.object = None);
    assert_eq!(
        (&event["change"], &event["where"]),
        (&json!("farther"), &json!("right"))
    );
    near(&event["distance_cm"], 120);
    near(&event["previous_cm"], 50);
}

#[test]
fn without_a_wall() {
    let mut s = setup();
    s.event(|w| w.wall_cm = None);
    let event = s.event(|w| w.object = Some(OBJECT));
    assert_eq!(
        (&event["change"], &event["previous_cm"]),
        (&json!("closer"), &json!(150))
    );
    // A cup on a table that it looks down at.
    let table = Object {
        size_cm: 200.0,
        ..OBJECT
    };
    s.event(|w| (w.object, w.wall_cm) = (None, Some(50.0)));
    let cup = Object {
        distance_cm: 39.0,
        size_cm: 9.0,
        ..table
    };
    let event = s.event(|w| w.object = Some(cup));
    assert_eq!(event["change"], "closer");
    near(&event["distance_cm"], 39);
    assert_eq!(s.event(|w| w.object = None)["change"], "farther");
}

#[test]
fn someone_who_walks_past_is_no_event() {
    let mut s = setup();
    for _ in 0..10 {
        s.set(|w| {
            w.object = Some(Object {
                size_cm: 60.0,
                ..OBJECT
            })
        });
        s.wait(1200);
        s.set(|w| w.object = None);
        s.wait(3000);
    }
    s.quiet(10_000);
}

#[test]
fn someone_who_never_stands_still() {
    let mut s = setup();
    s.wait(10_000);
    let start = s.now;
    for i in 0..60 {
        let right_cm = [-12.0, 0.0, 12.0][i % 3];
        s.set(|w| w.object = Some(Object { right_cm, ..OBJECT }));
        s.wait(1000);
    }
    let times: Vec<_> = s.events.iter().map(|(at, _)| at - start).collect();
    assert!((5000..6000).contains(&times[0]), "{times:?}");
    // Coming back to the same place is no news.
    assert!((1..=6).contains(&times.len()), "{times:?}");
    assert!(times.windows(2).all(|t| t[1] - t[0] >= 10_000), "{times:?}");
}

#[test]
fn noise_is_no_event() {
    // Also where the wall is hardly within reach, and in the sun.
    for (wall_cm, sunny) in [
        (Some(5.0), false),
        (Some(20.0), true),
        (Some(120.0), false),
        (Some(150.0), false),
        (Some(340.0), false),
        (Some(500.0), false),
        (None, false),
    ] {
        let (room, sensor) = room();
        {
            let mut world = room.borrow_mut();
            (world.wall_cm, world.sunny) = (wall_cm, sunny);
            world.object = Some(Object {
                surface: Surface::Grey,
                ..OBJECT
            });
        }
        let mut s = Setup {
            room,
            whiskers: Whiskers::new(sensor),
            now: 0,
            events: vec![],
        };
        s.wait(3_600_000);
        assert_eq!(s.events, [], "{wall_cm:?} {sunny}");
        let still = s.state()["still_s"].as_u64().unwrap();
        assert!(still >= 3590, "{wall_cm:?} {sunny}: {still}");
    }
}

#[test]
fn still_s_starts_again_when_something_moves() {
    let mut s = setup();
    s.wait(20_000);
    assert!(s.state()["still_s"].as_u64().unwrap() >= 20);
    s.set(|w| w.object = Some(OBJECT));
    s.wait(5000);
    assert_eq!(s.state()["still_s"], 4);
}

#[test]
fn unknown_tools_and_dry_runs() {
    let mut s = setup();
    assert_eq!(s.call("poke"), Err(CallError::UnknownTool));
    let meta = CallMeta {
        dry_run: true,
        now_ms: s.now,
        ..CallMeta::default()
    };
    let result = s.whiskers.call(
        "read_state",
        &mut std::iter::empty(),
        meta,
        &mut String::new(),
    );
    assert_eq!(result, Err(CallError::DryRunUnsupported));
}

#[test]
fn a_wall_at_the_end_of_its_reach() {
    for wall_cm in [95.0, 100.0, 105.0, 110.0, 113.0, 116.0, 120.0, 130.0] {
        let (room, sensor) = room();
        (room.borrow_mut().wall_cm, room.borrow_mut().sunny) = (Some(wall_cm), true);
        let mut s = Setup {
            room,
            whiskers: Whiskers::new(sensor),
            now: 0,
            events: vec![],
        };
        // It comes and goes by itself, which is no event.
        s.quiet(3_600_000);
        // But something in front of it is.
        s.set(|w| w.object = Some(OBJECT));
        s.wait(5000);
        assert_eq!(s.events.len(), 1, "{wall_cm}: {:?}", s.events);
        assert_eq!(s.events[0].1["change"], "closer");
        // Some of the wall can be in the average.
        let distance = s.events[0].1["distance_cm"].as_u64().unwrap();
        assert!((45..75).contains(&distance), "{distance}");
    }
}

/// Something new often starts with a doubtful frame or two.
#[test]
fn a_little_doubt_doesnt_hide_an_arrival() {
    struct Script(u64);
    impl Sensor for Script {
        fn take(&mut self) -> Option<Frame> {
            self.0 += 1;
            Some(match self.0 {
                0..50 => [Zone::Nothing; ZONES],
                50 | 53 => [Zone::Unsure; ZONES],
                _ => [Zone::Mm(500); ZONES],
            })
        }
    }
    let mut whiskers = Whiskers::new(Script(0));
    let event = (0..200u64).find(|i| whiskers.poll(i * 200, &mut String::new()).is_some());
    let delay = (event.unwrap() - 50) * 200;
    assert!((1500..=4000).contains(&delay), "{delay}");
}

#[test]
fn at_most_one_event_every_ten_seconds() {
    let mut s = setup();
    for i in 0..20 {
        s.set(|w| w.object = (i % 2 == 0).then_some(OBJECT));
        s.wait(3500);
    }
    let times: Vec<_> = s.events.iter().map(|(at, _)| *at).collect();
    assert!(times.len() >= 4, "{times:?}");
    assert!(times.windows(2).all(|t| t[1] - t[0] >= 10_000), "{times:?}");
}

/// The nearest of 64 readings would otherwise always be too near.
#[test]
fn a_steady_distance() {
    let mut s = setup();
    for _ in 0..100 {
        s.wait(500);
        let nearest = s.state()["nearest_cm"].as_u64().unwrap();
        assert!((116..=120).contains(&nearest), "{nearest}");
    }
}
