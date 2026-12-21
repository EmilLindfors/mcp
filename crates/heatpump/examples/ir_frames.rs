//! Drive the heat pump device with real Panasonic IR encoding and print the
//! frames that would be transmitted. Model: pass DKE/JKE/NKE/LKE/CKP/RKR
//! (default DKE; confirm against a capture from your remote).
use std::{cell::RefCell, rc::Rc};

use heatpump::{CallMeta, HeatPump, panasonic::PanasonicIr};
use mcp_device::validate::ArgValue::{Int, Str};
use panasonic_ac::PanasonicAcModel;

type Frames = Rc<RefCell<Vec<(Vec<u8>, u32)>>>;

fn main() {
    let model = match std::env::args().nth(1).as_deref() {
        Some("JKE") => PanasonicAcModel::Jke,
        Some("NKE") => PanasonicAcModel::Nke,
        Some("LKE") => PanasonicAcModel::Lke,
        Some("CKP") => PanasonicAcModel::Ckp,
        Some("RKR") => PanasonicAcModel::Rkr,
        _ => PanasonicAcModel::Dke,
    };
    let frames: Frames = Rc::default();
    let sink = frames.clone();
    let ir = PanasonicIr::new(model, move |data, freq, _| {
        sink.borrow_mut().push((data.to_vec(), freq));
        Ok(())
    })
    .expect("model");
    let mut hp = HeatPump::new(ir);

    let show = |label: &str, r: Result<heatpump::Snapshot, heatpump::CallError>| {
        let mut j = String::new();
        match r {
            Ok(s) => s.write_json(&mut j).unwrap(),
            Err(e) => j = format!("error: {}", e.code()),
        }
        println!("{label:38} {j}");
        if let Some((f, hz)) = frames.borrow_mut().pop() {
            let hex: Vec<String> = f.iter().map(|b| format!("{b:02x}")).collect();
            println!("{:38} IR @ {hz} Hz: {}", "", hex.join(" "));
        }
    };

    let meta = |t: u64| CallMeta {
        now_ms: t,
        ..Default::default()
    };
    show(
        "heat 21 for 30 min",
        hp.call(
            "set_climate",
            [
                ("mode", Str("heat")),
                ("target", Int(21)),
                ("for_min", Int(30)),
            ],
            meta(0),
        ),
    );
    show(
        "after 30 min (lease expiry)",
        hp.poll(30 * 60_000).ok_or(heatpump::CallError::UnknownTool),
    );
    show(
        "heat 22 right after power-off",
        hp.call(
            "set_climate",
            [("mode", Str("heat")), ("target", Int(22))],
            meta(30 * 60_000 + 1_000),
        ),
    );
    show(
        "heat 22 after compressor rest",
        hp.call(
            "set_climate",
            [("mode", Str("heat")), ("target", Int(22))],
            meta(34 * 60_000),
        ),
    );
}
