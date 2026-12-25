//! The camera in front of a simulated desk.

use camera::sim::{DESK, Room, SimCamera, World, room};
use camera::{Photographer, Size};
use mcp_device::device::{CallError, CallMeta, Device};
use mcp_device::guard::Decision;
use mcp_device::outcome::Outcome;
use mcp_device::validate::ArgValue;
use serde_json::{Value, json};

struct Setup {
    room: Room,
    camera: Photographer<SimCamera>,
}

fn setup() -> Setup {
    let (room, camera) = room();
    Setup {
        room,
        camera: Photographer::new(camera),
    }
}

const LATER: CallError = CallError::Policy(Decision::Deferred {
    retry_after_ms: 100,
});

impl Setup {
    fn set(&mut self, change: impl FnOnce(&mut World)) {
        change(&mut self.room.borrow_mut());
    }

    fn wait(&mut self, ms: u64) {
        self.set(|w| w.now_ms += ms);
    }

    fn call(&mut self, tool: &str, size: Option<&str>) -> Result<Value, CallError> {
        let meta = CallMeta {
            now_ms: self.room.borrow().now_ms,
            ..CallMeta::default()
        };
        let mut args = size.map(|size| ("size", ArgValue::Str(size))).into_iter();
        let mut out = String::new();
        let result = self.camera.call(tool, &mut args, meta, &mut out);
        assert_eq!(result.unwrap_or(Outcome::Applied), Outcome::Applied);
        let has_picture = result.is_ok() && tool == "look";
        assert_eq!(self.camera.jpeg().is_some(), has_picture, "{tool}");
        result.map(|_| serde_json::from_str(&out).expect(&out))
    }

    fn look(&mut self) -> Result<Value, CallError> {
        self.call("look", None)
    }

    fn state(&mut self) -> Value {
        self.call("read_state", None).unwrap()
    }
}

#[test]
fn a_picture() {
    let mut s = setup();
    let first = s.state();
    assert_eq!(
        (&first["status"], &first["pictures"]),
        (&json!("ready"), &json!(0))
    );
    assert!(first["last_picture_s"].is_null());
    assert_eq!(s.room.borrow().taken, [], "nobody has asked for one");

    let result = s.look().unwrap();
    assert_eq!(
        (&result["width"], &result["height"]),
        (&json!(640), &json!(480))
    );
    assert_eq!(s.camera.jpeg(), Some(DESK));
    s.wait(5000);
    let state = s.state();
    assert_eq!(state["pictures"], 1);
    assert_eq!(state["last_picture_s"], 5);
}

#[test]
fn sizes() {
    let mut s = setup();
    for size in [None, Some("small"), Some("normal"), Some("large")] {
        s.call("look", size).unwrap();
    }
    let taken = [Size::Normal, Size::Small, Size::Normal, Size::Large];
    assert_eq!(s.room.borrow().taken, taken);
    assert!(matches!(
        s.call("look", Some("huge")),
        Err(CallError::Invalid(_))
    ));
    assert_eq!(s.room.borrow().taken.len(), 4);
}

#[test]
fn it_waits_for_the_picture() {
    let mut s = setup();
    s.set(|w| w.takes_ms = 1500);
    for _ in 0..15 {
        assert_eq!(s.look(), Err(LATER));
        assert_eq!(s.state()["pictures"], 0);
        s.wait(100);
    }
    // It's the same picture, not one for each try.
    assert_eq!(s.look().unwrap()["age_s"], 1);
    assert_eq!(s.room.borrow().taken.len(), 1);
    // The next call gets a new one.
    assert_eq!(s.look(), Err(LATER));
    assert_eq!(s.room.borrow().taken.len(), 2);
}

#[test]
fn a_picture_that_nobody_fetched_gets_too_old() {
    let mut s = setup();
    s.set(|w| w.takes_ms = 100);
    assert_eq!(s.look(), Err(LATER));
    s.wait(10_001);
    assert_eq!(s.look(), Err(LATER));
    assert_eq!(s.room.borrow().taken.len(), 2);
    s.wait(100);
    assert_eq!(s.look().unwrap()["age_s"], 0);
}

#[test]
fn another_size_waits_for_the_first() {
    let mut s = setup();
    s.set(|w| w.takes_ms = 100);
    assert_eq!(s.look(), Err(LATER));
    assert_eq!(s.call("look", Some("large")), Err(LATER));
    assert_eq!(s.room.borrow().taken, [Size::Normal]);
    s.wait(100);
    assert_eq!(s.call("look", Some("large")), Err(LATER));
    assert_eq!(s.room.borrow().taken, [Size::Normal, Size::Large]);
    s.wait(100);
    s.call("look", Some("large")).unwrap();
}

#[test]
fn part_of_a_picture_is_no_picture() {
    let mut s = setup();
    for len in [0, 1, 1000, DESK.len() - 1] {
        s.set(|w| w.scene = Some(DESK[..len].to_vec()));
        assert_eq!(s.look(), Err(CallError::Transmit), "{len} bytes");
        let state = s.state();
        assert!(state["hint"].as_str().unwrap().contains("damaged"));
        assert_eq!(state["pictures"], 0);
    }
    // What a camera adds isn't part of it.
    s.set(|w| w.scene = Some([DESK, &[0; 7]].concat()));
    s.look().unwrap();
    assert_eq!(s.camera.jpeg(), Some(DESK));
    assert!(s.state()["hint"].is_null());
}

#[test]
fn without_a_camera() {
    let mut s = setup();
    s.look().unwrap();
    s.set(|w| w.scene = None);
    assert_eq!(s.look(), Err(CallError::Transmit));
    let state = s.state();
    assert_eq!(state["status"], "no_answer");
    assert!(state["hint"].as_str().unwrap().contains("wires"));
    s.set(|w| w.scene = Some(DESK.to_vec()));
    s.look().unwrap();
}
