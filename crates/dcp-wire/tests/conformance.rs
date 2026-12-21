//! Runs the language-neutral DCP conformance suite
//! (`tests/data/golden_frames.yaml`, copied verbatim from
//! device-context-protocol/dcp, MIT) against this crate.

use dcp_wire::cbor::{MapReader, MapWriter, Value};
use dcp_wire::cobs::{Deframer, wrap};
use dcp_wire::{Frame, Header, Kind, crc16_ccitt, intent_id};
use serde::Deserialize;
use serde_yaml::Value as Y;

#[derive(Debug, Deserialize)]
struct Case {
    name: String,
    kind: u8,
    seq: u16,
    intent: String,
    payload: serde_yaml::Mapping,
    cbor_hex: String,
    uart_wire_hex: Option<String>,
    crc16: Option<u16>,
}

fn cases() -> Vec<Case> {
    let src = include_str!("data/golden_frames.yaml");
    serde_yaml::from_str(src).expect("golden_frames.yaml parses")
}

fn hex(s: &str) -> Vec<u8> {
    let s: String = s.chars().filter(|c| !c.is_whitespace()).collect();
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
        .collect()
}

fn golden_frame(c: &Case) -> Vec<u8> {
    let mut f = Header::new(Kind::try_from(c.kind).unwrap(), c.seq, intent_id(&c.intent))
        .to_bytes()
        .to_vec();
    f.extend(hex(&c.cbor_hex));
    f
}

fn write_payload(map: &serde_yaml::Mapping, out: &mut [u8]) -> usize {
    let mut w = MapWriter::new(out).unwrap();
    for (k, v) in map {
        let k = k.as_str().unwrap();
        match v {
            Y::Bool(b) => w.bool(k, *b),
            Y::Number(n) if n.is_f64() => w.float(k, n.as_f64().unwrap()),
            Y::Number(n) => w.int(k, n.as_i64().unwrap()),
            Y::String(s) => w.str(k, s),
            other => panic!("unsupported golden value {other:?}"),
        }
        .unwrap();
    }
    w.finish()
}

fn same_value(got: Value<'_>, want: &Y) -> bool {
    match (got, want) {
        (Value::Bool(a), Y::Bool(b)) => a == *b,
        (Value::Float(a), Y::Number(n)) if n.is_f64() => a == n.as_f64().unwrap(),
        (Value::Int(a), Y::Number(n)) if !n.is_f64() => Some(a) == n.as_i64(),
        (Value::Str(a), Y::String(b)) => a == b,
        _ => false,
    }
}

#[test]
fn encode_matches_golden() {
    for c in cases() {
        let mut body = [0u8; 128];
        let n = write_payload(&c.payload, &mut body);
        let hdr = Header::new(Kind::try_from(c.kind).unwrap(), c.seq, intent_id(&c.intent));
        let mut out = [0u8; 160];
        let len = Frame::encode(&hdr, &body[..n], &mut out).unwrap();
        let expected = golden_frame(&c);
        if c.payload.is_empty() {
            // Either an absent body or an explicit 0xa0 is conformant.
            assert_eq!(&out[..6], &expected[..6], "{}", c.name);
            assert!(matches!(&out[6..len], [] | [0xa0]), "{}", c.name);
        } else {
            assert_eq!(&out[..len], &expected[..], "{}", c.name);
        }
    }
}

#[test]
fn decode_matches_payload() {
    for c in cases() {
        let raw = golden_frame(&c);
        let f = Frame::decode(&raw).unwrap();
        assert_eq!(f.header.kind as u8, c.kind, "{}", c.name);
        assert_eq!(f.header.seq, c.seq, "{}", c.name);
        assert_eq!(f.header.intent_id, intent_id(&c.intent), "{}", c.name);
        let r = MapReader::new(f.body).unwrap();
        r.validate().unwrap();
        assert_eq!(r.remaining(), c.payload.len(), "{}", c.name);
        for (k, want) in &c.payload {
            let got = r.get(k.as_str().unwrap()).unwrap().expect("key present");
            assert!(
                same_value(got, want),
                "{}: {k:?} = {got:?}, want {want:?}",
                c.name
            );
        }
    }
}

#[test]
fn uart_framing_and_crc_match_golden() {
    let mut checked = 0;
    for c in cases() {
        let frame = golden_frame(&c);
        if let Some(crc) = c.crc16 {
            assert_eq!(crc16_ccitt(&frame), crc, "{}", c.name);
        }
        let mut wire = [0u8; 256];
        let n = wrap(&frame, &mut wire).unwrap();
        if let Some(w) = &c.uart_wire_hex {
            let mut want = hex(w);
            want.push(0x00);
            assert_eq!(&wire[..n], &want[..], "{}", c.name);
            checked += 1;
        }
        let mut d = Deframer::<256>::new();
        let mut back = None;
        for &b in &wire[..n] {
            if let Some(r) = d.push(b) {
                back = Some(r.unwrap().to_vec());
            }
        }
        assert_eq!(back.as_deref(), Some(&frame[..]), "{}", c.name);
    }
    assert!(checked > 0, "suite should pin at least one UART encoding");
}

#[test]
fn intent_ids_are_const() {
    const ID: u16 = intent_id("set_color");
    assert_eq!(ID, 0x7a22);
}
