//! Device link round trips with the simulated light.

use dcp_wire::cobs::Deframer;
use mcp_device::desc::table_digest;
use mcp_device::device::CallMeta;
use mcp_device::validate::ArgValue::{self, Int, Number};
use mcp_serial::DeviceLink;
use mcp_serial::host::{self, Incoming};
use rgb_light::sim::{Fault, Room, SimLed, SimSensor, room};
use rgb_light::{RgbLight, SET_LIGHT, STROBE, TOOLS};

const N: usize = 1024;

struct Rig {
    world: Room,
    light: RgbLight<SimLed, SimSensor>,
    link: DeviceLink<N>,
    host_rx: Deframer<2048>,
}

impl Rig {
    fn new() -> Self {
        let (world, led, sensor) = room();
        let mut light = RgbLight::new(led, sensor);
        light.calibrate(&mut || {}).unwrap();
        Rig {
            world,
            light,
            link: DeviceLink::new(),
            host_rx: Deframer::new(),
        }
    }

    /// Send wire bytes to the device; return everything it answered.
    fn send(&mut self, wire: &[u8], now: u64) -> Vec<Incoming> {
        let mut out = vec![0u8; DeviceLink::<N>::OUT_LEN];
        let mut got = vec![];
        for &b in wire {
            if let Some(n) = self.link.push(&mut self.light, b, now, &mut out) {
                got.extend(self.receive(&out[..n]));
            }
        }
        got
    }

    fn poll(&mut self, from: u64, to: u64) -> Vec<Incoming> {
        let mut out = vec![0u8; DeviceLink::<N>::OUT_LEN];
        let mut got = vec![];
        for t in (from..=to).step_by(10) {
            if let Some(n) = self.link.poll(&mut self.light, t, &mut out) {
                got.extend(self.receive(&out[..n]));
            }
        }
        got
    }

    fn receive(&mut self, bytes: &[u8]) -> Vec<Incoming> {
        let mut v = vec![];
        for &b in bytes {
            if let Some(f) = self.host_rx.push(b) {
                v.push(host::decode(f.unwrap()).unwrap());
            }
        }
        v
    }
}

fn args(a: &[(&'static str, ArgValue<'static>)]) -> Vec<(&'static str, ArgValue<'static>)> {
    a.to_vec()
}

#[test]
fn discover_reports_matching_digest() {
    let mut r = Rig::new();
    let got = r.send(&host::discover(1), 0);
    assert_eq!(
        got,
        [Incoming::Discover {
            seq: 1,
            name: "rgb-light".into(),
            version: env!("CARGO_PKG_VERSION").into(),
            digest: table_digest(TOOLS)
        }]
    );
}

#[test]
fn call_reply_and_structured_content() {
    let mut r = Rig::new();
    let wire = host::call(
        7,
        &SET_LIGHT,
        args(&[("brightness", Int(60)), ("hue", Number(200.0))]),
        &CallMeta::default(),
    )
    .unwrap();
    let got = r.send(&wire, 1_000);
    let Incoming::Reply {
        seq,
        outcome,
        json,
        picture: None,
    } = &got[0]
    else {
        panic!("{got:?}")
    };
    assert_eq!((*seq, outcome.as_str()), (7, "applied"));
    let s: serde_json::Value = serde_json::from_str(json).unwrap();
    assert_eq!(s["verification"], "pending");
    assert_ne!(r.world.borrow().led, rgb_light::Rgb::OFF);
    // Verification later moves to verified (silently).
    assert!(r.poll(1_000, 1_500).is_empty());
}

#[test]
fn errors_carry_code_param_and_retry() {
    let mut r = Rig::new();
    let got = r.send(
        &host::call(
            1,
            &SET_LIGHT,
            args(&[("brightness", Int(150))]),
            &CallMeta::default(),
        )
        .unwrap(),
        0,
    );
    assert_eq!(
        got,
        [Incoming::Error {
            seq: 1,
            status: 2,
            code: "range".into(),
            param: Some("brightness".into()),
            retry_ms: None
        }]
    );

    r.send(
        &host::call(
            2,
            &SET_LIGHT,
            args(&[("brightness", Int(10))]),
            &CallMeta::default(),
        )
        .unwrap(),
        1_000,
    );
    let got = r.send(
        &host::call(
            3,
            &SET_LIGHT,
            args(&[("brightness", Int(20))]),
            &CallMeta::default(),
        )
        .unwrap(),
        1_030,
    );
    assert_eq!(
        got,
        [Incoming::Error {
            seq: 3,
            status: 3,
            code: "deferred".into(),
            param: None,
            retry_ms: Some(70)
        }]
    );

    let strobe = args(&[("rate_hz", Number(5.0)), ("count", Int(2))]);
    let got = r.send(
        &host::call(4, &STROBE, strobe.clone(), &CallMeta::default()).unwrap(),
        2_000,
    );
    assert!(
        matches!(&got[0], Incoming::Error { status: 5, code, .. } if code == "needs_confirmation")
    );
    let confirmed = CallMeta {
        confirmed: true,
        ..Default::default()
    };
    let got = r.send(&host::call(5, &STROBE, strobe, &confirmed).unwrap(), 2_000);
    assert!(matches!(&got[0], Incoming::Reply { outcome, .. } if outcome == "applied"));
}

#[test]
fn dry_run_and_idempotency_over_the_wire() {
    let mut r = Rig::new();
    let writes = r.world.borrow().writes;
    let dry = CallMeta {
        dry_run: true,
        ..Default::default()
    };
    let got = r.send(
        &host::call(
            1,
            &SET_LIGHT,
            args(&[("brightness", Int(30)), ("kelvin", Int(3000))]),
            &dry,
        )
        .unwrap(),
        0,
    );
    let Incoming::Reply { json, .. } = &got[0] else {
        panic!()
    };
    assert!(json.contains("\"preview\":{\"admitted\":true"));
    assert_eq!(r.world.borrow().writes, writes);

    let idem = CallMeta {
        idempotency_key: Some(42),
        ..Default::default()
    };
    let call = host::call(
        2,
        &SET_LIGHT,
        args(&[("brightness", Int(30)), ("hue", Int(10))]),
        &idem,
    )
    .unwrap();
    r.send(&call, 0);
    let w = r.world.borrow().writes;
    let got = r.send(&call, 20);
    assert!(
        matches!(&got[0], Incoming::Reply { .. }),
        "replayed, not deferred"
    );
    assert_eq!(r.world.borrow().writes, w);
}

#[test]
fn events_are_framed() {
    let mut r = Rig::new();
    r.world.borrow_mut().fault = Fault::Unplugged;
    r.send(
        &host::call(
            1,
            &SET_LIGHT,
            args(&[("brightness", Int(100))]),
            &CallMeta::default(),
        )
        .unwrap(),
        0,
    );
    let ev = r.poll(0, 600);
    assert_eq!(ev.len(), 1);
    let Incoming::Event { name, json } = &ev[0] else {
        panic!()
    };
    assert_eq!(name, "mismatch");
    assert!(json.contains("\"verification\":\"mismatch\""));
}

#[test]
fn unknown_tool_and_garbage() {
    let mut r = Rig::new();
    let mut fake = SET_LIGHT;
    fake.name = "self_destruct";
    let got = r.send(
        &host::call(9, &fake, args(&[]), &CallMeta::default()).unwrap(),
        0,
    );
    assert!(matches!(&got[0], Incoming::Error { status: 4, .. }));
    // Line noise and frames with a bad CRC are dropped without an answer.
    assert!(
        r.send(&[0x13, 0x37, 0x00, 0x01, 0x02, 0x03, 0x00], 0)
            .is_empty()
    );
    // Noise without a delimiter right before a request doesn't corrupt it.
    let mut wire = b"ESP-ROM:esp32c6 boot".to_vec();
    wire.extend(host::discover(10));
    assert!(matches!(
        r.send(&wire, 0)[..],
        [Incoming::Discover { seq: 10, .. }]
    ));
}

#[test]
fn malformed_serial_controls_are_rejected_on_device() {
    use dcp_wire::cbor::{MapWriter, Value::*};
    use dcp_wire::{HEADER_LEN, Header, Kind, cobs};
    for controls in [
        vec![("_confirmed", Int(1))],
        vec![("_confirmed", Bool(false)), ("_confirmed", Bool(true))],
        vec![("_idem", Bool(false))],
        vec![("_idem", Int(1)), ("_idem", Int(2))],
        vec![("_other", Bool(true))],
    ] {
        let mut r = Rig::new();
        let mut frame = [0; 128];
        frame[..HEADER_LEN].copy_from_slice(&Header::new(Kind::Call, 1, SET_LIGHT.id()).to_bytes());
        let mut m = MapWriter::new(&mut frame[HEADER_LEN..]).unwrap();
        m.int("brightness", 50).unwrap();
        for (k, v) in controls {
            m.value(k, v).unwrap();
        }
        let n = HEADER_LEN + m.finish();
        let mut wire = [0; 160];
        let n = cobs::wrap(&frame[..n], &mut wire).unwrap();
        let writes = r.world.borrow().writes;
        let got = r.send(&wire[..n], 0);
        assert!(
            matches!(&got[..], [Incoming::Error {code, ..}] if code == "malformed"),
            "{got:?}"
        );
        assert_eq!(r.world.borrow().writes, writes);
    }
}

#[test]
fn link_needs_only_receive_and_reply_storage() {
    assert!(size_of::<DeviceLink<N>>() <= 2 * N + 2 * size_of::<usize>());
}

#[test]
fn small_reply_budget_never_returns_partial_json() {
    let mut r = Rig::new();
    let mut link = DeviceLink::<96>::new();
    let mut out = [0; DeviceLink::<96>::OUT_LEN];
    let wire = host::call(
        1,
        &SET_LIGHT,
        [("brightness", Int(50))],
        &CallMeta::default(),
    )
    .unwrap();
    let writes = r.world.borrow().writes;
    for b in wire {
        assert_eq!(link.push(&mut r.light, b, 0, &mut out), None);
    }
    assert!(r.world.borrow().writes > writes);
}

#[test]
fn light_firmware_budget_fits_all_fields_and_resyncs_after_overflow() {
    type Link = DeviceLink<1024, 256>;
    assert!(size_of::<Link>() <= 1280 + 2 * size_of::<usize>());
    let mut r = Rig::new();
    let mut link = Link::new();
    let mut out = [0; Link::OUT_LEN];
    // Bound the longest names and encodings even for conflicting arguments.
    let all = SET_LIGHT.params.iter().map(|p| (p.name, Number(100.0)));
    let meta = CallMeta {
        confirmed: true,
        idempotency_key: Some(i64::MAX as u64),
        ..Default::default()
    };
    let max = host::call(1, &SET_LIGHT, all, &meta).unwrap();
    assert!(max.len() <= 256);
    let mut wire = vec![1; 257];
    wire.extend(host::call(2, &SET_LIGHT, [("brightness", Int(40))], &meta).unwrap());
    let mut replies = vec![];
    for b in wire {
        if let Some(n) = link.push(&mut r.light, b, 0, &mut out) {
            replies.extend(r.receive(&out[..n]));
        }
    }
    assert!(matches!(&replies[..], [Incoming::Reply { seq: 2, .. }]));
}

#[test]
fn incomplete_replies_cannot_stand_in_for_device_state() {
    use dcp_wire::{HEADER_LEN, Header, Kind, cbor::MapWriter};
    let mut frame = [0; 64];
    frame[..HEADER_LEN]
        .copy_from_slice(&Header::new(Kind::Reply, 2, rgb_light::READ_STATE.id()).to_bytes());
    for wrong_type in [false, true] {
        let mut m = MapWriter::new(&mut frame[HEADER_LEN..]).unwrap();
        m.str("o", "applied").unwrap();
        if wrong_type {
            m.bool("s", false).unwrap();
        }
        let n = HEADER_LEN + m.finish();
        assert!(matches!(
            host::decode(&frame[..n]),
            Err(host::CodecError::Unexpected("structuredContent"))
        ));
    }
}
