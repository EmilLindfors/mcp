#[path = "../examples/common/lamp.rs"]
mod lamp;

use dcp_device::{Device, Endpoint, StreamEndpoint, find_collision};
use dcp_wire::cbor::{MapReader, MapWriter, Value};
use dcp_wire::cobs::{Deframer, max_wire_len, wrap};
use dcp_wire::{Frame, Header, Kind, Status, intent_id};
use lamp::*;

fn call(kind: Kind, seq: u16, id: u16, build: impl FnOnce(&mut MapWriter<'_>)) -> Vec<u8> {
    let mut body = [0u8; 64];
    let mut w = MapWriter::new(&mut body).unwrap();
    build(&mut w);
    let n = w.finish();
    let mut out = [0u8; 96];
    let len = Frame::encode(&Header::new(kind, seq, id), &body[..n], &mut out).unwrap();
    out[..len].to_vec()
}

fn status(resp: &[u8]) -> (Kind, u16, Option<Status>) {
    let f = Frame::decode(resp).unwrap();
    let st = MapReader::new(f.body)
        .unwrap()
        .get("status")
        .unwrap()
        .and_then(|v| v.as_i64())
        .map(Status::from_code);
    (f.header.kind, f.header.seq, st)
}

fn deframe(d: &mut Deframer<128>, bytes: &[u8]) -> Vec<u8> {
    for &b in bytes {
        if let Some(r) = d.push(b) {
            return r.unwrap().to_vec();
        }
    }
    panic!("no complete frame");
}

#[test]
fn table_has_no_id_collisions() {
    assert_eq!(find_collision(Lamp::INTENTS), None);
}

#[test]
fn set_then_read() {
    let mut ep = Endpoint::new(Lamp::default());
    let mut out = [0u8; 64];

    let n = ep
        .handle_frame(
            &call(Kind::Call, 1, SET_BRIGHTNESS, |w| {
                w.float("level", 60.0).unwrap();
            }),
            &mut out,
        )
        .unwrap();
    assert_eq!(status(&out[..n]), (Kind::Reply, 1, None));
    assert_eq!(ep.device().level, 60.0);

    let n = ep
        .handle_frame(&call(Kind::Call, 2, READ_BRIGHTNESS, |_| {}), &mut out)
        .unwrap();
    let f = Frame::decode(&out[..n]).unwrap();
    assert_eq!(f.header.kind, Kind::Reply);
    assert_eq!(
        MapReader::new(f.body).unwrap().get("value").unwrap(),
        Some(Value::Float(60.0))
    );
}

#[test]
fn integer_params_are_promoted() {
    // Hosts may send 50 instead of 50.0; the reference firmware's int/float
    // mismatch caused a real bug (CHANGELOG 0.3.1). as_f64() accepts both.
    let mut ep = Endpoint::new(Lamp::default());
    let mut out = [0u8; 64];
    ep.handle_frame(
        &call(Kind::Call, 1, SET_BRIGHTNESS, |w| {
            w.int("level", 50).unwrap();
        }),
        &mut out,
    )
    .unwrap();
    assert_eq!(ep.device().level, 50.0);
}

#[test]
fn dry_run_has_no_side_effects() {
    let mut ep = Endpoint::new(Lamp::default());
    let mut out = [0u8; 64];
    let n = ep
        .handle_frame(
            &call(Kind::DryRun, 9, SET_BRIGHTNESS, |w| {
                w.float("level", 80.0).unwrap();
            }),
            &mut out,
        )
        .unwrap();
    let f = Frame::decode(&out[..n]).unwrap();
    assert_eq!(f.header.kind, Kind::Reply);
    assert_eq!(
        MapReader::new(f.body).unwrap().get("to").unwrap(),
        Some(Value::Float(80.0))
    );
    assert_eq!(ep.device().level, 0.0);
    assert_eq!(ep.device().writes, 0);
}

#[test]
fn dry_run_refused_for_undeclared_intent() {
    let mut ep = Endpoint::new(Lamp::default());
    let mut out = [0u8; 64];
    let n = ep
        .handle_frame(&call(Kind::DryRun, 3, READ_BRIGHTNESS, |_| {}), &mut out)
        .unwrap();
    assert_eq!(status(&out[..n]), (Kind::Error, 3, Some(Status::Denied)));
}

#[test]
fn errors() {
    let mut ep = Endpoint::new(Lamp::default());
    let mut out = [0u8; 64];
    let n = ep
        .handle_frame(
            &call(Kind::Call, 4, intent_id("self_destruct"), |_| {}),
            &mut out,
        )
        .unwrap();
    assert_eq!(
        status(&out[..n]),
        (Kind::Error, 4, Some(Status::UnknownIntent))
    );

    let n = ep
        .handle_frame(
            &call(Kind::Call, 5, SET_BRIGHTNESS, |w| {
                w.float("level", 140.0).unwrap();
            }),
            &mut out,
        )
        .unwrap();
    assert_eq!(status(&out[..n]), (Kind::Error, 5, Some(Status::Range)));

    let mut bad = Header::new(Kind::Call, 6, SET_BRIGHTNESS)
        .to_bytes()
        .to_vec();
    bad.extend([0xa1, 0x61]); // truncated map
    let n = ep.handle_frame(&bad, &mut out).unwrap();
    assert_eq!(status(&out[..n]), (Kind::Error, 6, Some(Status::Denied)));

    let mut reply_kind = Header::new(Kind::Reply, 7, SET_BRIGHTNESS)
        .to_bytes()
        .to_vec();
    reply_kind.push(0xa0);
    let n = ep.handle_frame(&reply_kind, &mut out).unwrap();
    assert_eq!(status(&out[..n]), (Kind::Error, 7, Some(Status::Denied)));

    assert_eq!(
        ep.handle_frame(&[0x02, 1, 0, 0, 0, 0], &mut out),
        None,
        "wrong version is dropped"
    );
    assert_eq!(ep.device().writes, 0);
}

#[test]
fn stream_endpoint_over_cobs() {
    let mut dev = StreamEndpoint::<Lamp, 128>::new(Lamp::default());
    let frame = call(Kind::Call, 0x1234, SET_BRIGHTNESS, |w| {
        w.float("level", 25.0).unwrap();
    });
    let mut wire = [0u8; 160];
    let n = wrap(&frame, &mut wire).unwrap();
    let mut out = [0u8; max_wire_len(128)];
    let mut resp = None;
    for &b in &wire[..n] {
        if let Some(m) = dev.push(b, &mut out) {
            resp = Some(out[..m].to_vec());
        }
    }
    let resp = resp.expect("a reply");
    let mut d = Deframer::<128>::new();
    let f = deframe(&mut d, &resp);
    assert_eq!(status(&f), (Kind::Reply, 0x1234, None));
    assert_eq!(dev.endpoint().device().level, 25.0);

    let n = dev
        .event(
            MOTION_DETECTED,
            |w| w.float("confidence", 0.9).map(|_| ()),
            &mut out,
        )
        .unwrap();
    let ev = deframe(&mut d, &out[..n]);
    let f = Frame::decode(&ev).unwrap();
    assert_eq!(
        (f.header.kind, f.header.intent_id),
        (Kind::Event, MOTION_DETECTED)
    );
}

#[cfg(feature = "hmac")]
mod signed {
    use super::*;
    const SECRET: &[u8] = b"an example wire secret, 32 bytes";

    fn signed(frame: &[u8]) -> Vec<u8> {
        let mut buf = frame.to_vec();
        buf.extend(dcp_wire::hmac::tag(SECRET, frame));
        buf
    }

    #[test]
    fn unsigned_and_tampered_frames_are_dropped() {
        let mut ep = Endpoint::new(Lamp::default());
        ep.set_wire_secret(SECRET).unwrap();
        let mut out = [0u8; 64];
        let frame = call(Kind::Call, 1, SET_BRIGHTNESS, |w| {
            w.float("level", 10.0).unwrap();
        });
        assert_eq!(ep.handle_frame(&frame, &mut out), None);
        let mut s = signed(&frame);
        s[8] ^= 1;
        assert_eq!(ep.handle_frame(&s, &mut out), None);
        assert_eq!(ep.device().writes, 0);

        let n = ep.handle_frame(&signed(&frame), &mut out).unwrap();
        let reply = dcp_wire::hmac::verify(SECRET, &out[..n]).expect("reply is signed");
        assert_eq!(status(reply), (Kind::Reply, 1, None));
    }

    /// SPEC §7 has no freshness: a captured signed frame is valid forever.
    /// This test documents current behaviour; it is not a desirable property.
    #[test]
    fn replayed_frame_is_accepted() {
        let mut ep = Endpoint::new(Lamp::default());
        ep.set_wire_secret(SECRET).unwrap();
        let mut out = [0u8; 64];
        let captured = signed(&call(Kind::Call, 42, SET_BRIGHTNESS, |w| {
            w.float("level", 100.0).unwrap();
        }));
        ep.handle_frame(&captured, &mut out).unwrap();
        ep.handle_frame(
            &call(Kind::Call, 43, SET_BRIGHTNESS, |w| {
                w.float("level", 0.0).unwrap();
            })
            .as_slice()
            .pipe(signed),
            &mut out,
        )
        .unwrap();
        assert_eq!(ep.device().level, 0.0);
        ep.handle_frame(&captured, &mut out).unwrap();
        assert_eq!(ep.device().level, 100.0, "replay succeeded");
        assert_eq!(ep.device().writes, 3);
    }

    trait Pipe: Sized {
        fn pipe<R>(self, f: impl FnOnce(Self) -> R) -> R {
            f(self)
        }
    }
    impl<T> Pipe for T {}
}
