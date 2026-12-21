use heatpump::*;
use mcp_device::Outcome;
use mcp_device::fnv1a64;
use mcp_device::guard::Decision;
use mcp_device::validate::ArgValue::{self, Int, Number, Str};
use mcp_device::validate::Reject;

#[derive(Default)]
struct MockIr {
    sent: Vec<Command>,
    fail: bool,
}

impl IrSink for MockIr {
    fn send(&mut self, cmd: &Command) -> Result<(), IrError> {
        if self.fail {
            return Err(IrError);
        }
        self.sent.push(*cmd);
        Ok(())
    }
}

const MIN: u64 = 60_000;

fn at(t: u64) -> CallMeta {
    CallMeta {
        now_ms: t,
        ..Default::default()
    }
}

fn heat(target: i64) -> [(&'static str, ArgValue<'static>); 2] {
    [("mode", Str("heat")), ("target", Int(target))]
}

#[test]
fn set_and_read_report_commanded_unknown() {
    let mut hp = HeatPump::new(MockIr::default());
    let s = hp.call("set_climate", heat(21), at(1_000)).unwrap();
    assert_eq!(
        s.state.value,
        Command {
            power: true,
            mode: Mode::Heat,
            target_c: 21,
            fan: FanSpeed::Auto
        }
    );
    assert_eq!(s.last_outcome, Outcome::Unknown, "IR is never acknowledged");
    let r = hp.call("read_state", [], at(61_000)).unwrap();
    assert_eq!(r.state.age_ms(r.now_ms), 60_000);
    assert_eq!(hp.ir().sent.len(), 1, "reads never transmit");
}

#[test]
fn strict_arguments() {
    let mut hp = HeatPump::new(MockIr::default());
    let e = |r: Result<Snapshot, CallError>| r.unwrap_err();
    assert_eq!(
        e(hp.call("set_climate", heat(31), at(0))),
        CallError::Invalid(Reject::Range("target"))
    );
    assert_eq!(
        e(hp.call(
            "set_climate",
            [("mode", Str("heat")), ("target", Number(21.5))],
            at(0)
        )),
        CallError::Invalid(Reject::NotIntegral("target"))
    );
    assert_eq!(
        e(hp.call(
            "set_climate",
            [("mode", Str("turbo")), ("target", Int(21))],
            at(0)
        )),
        CallError::Invalid(Reject::UnknownVariant("mode"))
    );
    assert_eq!(
        e(hp.call("set_climate", [("target", Int(21))], at(0))),
        CallError::Invalid(Reject::Missing("mode"))
    );
    assert_eq!(
        e(hp.call(
            "set_climate",
            [
                ("mode", Str("heat")),
                ("target", Int(21)),
                ("for_min", Int(500))
            ],
            at(0)
        )),
        CallError::Invalid(Reject::Range("for_min"))
    );
    assert_eq!(
        e(hp.call("self_destruct", [], at(0))),
        CallError::UnknownTool
    );
    assert!(
        hp.ir().sent.is_empty(),
        "nothing invalid reaches the IR LED"
    );
}

#[test]
fn temporary_run_restores_previous_state_on_device() {
    let mut hp = HeatPump::new(MockIr::default());
    hp.call("set_climate", heat(20), at(0)).unwrap();
    let boost = [
        ("mode", Str("heat")),
        ("target", Int(24)),
        ("fan", Str("high")),
        ("for_min", Int(30)),
    ];
    let s = hp.call("set_climate", boost, at(10_000)).unwrap();
    assert_eq!(s.lease_remaining_ms, Some(30 * MIN));

    assert_eq!(hp.poll(10_000 + 30 * MIN - 1), None);
    let restored = hp.poll(10_000 + 30 * MIN).expect("lease expired");
    assert_eq!(restored.state.value.target_c, 20);
    assert_eq!(restored.state.value.fan, FanSpeed::Auto);
    assert_eq!(restored.lease_remaining_ms, None);
    assert_eq!(hp.ir().sent.len(), 3);
}

#[test]
fn temporary_run_from_off_turns_off_again() {
    let mut hp = HeatPump::new(MockIr::default());
    let s = hp
        .call(
            "set_climate",
            [
                ("mode", Str("heat")),
                ("target", Int(22)),
                ("for_min", Int(5)),
            ],
            at(0),
        )
        .unwrap();
    assert!(s.state.value.power);
    let r = hp.poll(5 * MIN).unwrap();
    assert!(!r.state.value.power);
}

#[test]
fn open_ended_setting_cancels_temporary_run() {
    let mut hp = HeatPump::new(MockIr::default());
    hp.call(
        "set_climate",
        [
            ("mode", Str("heat")),
            ("target", Int(22)),
            ("for_min", Int(5)),
        ],
        at(0),
    )
    .unwrap();
    hp.call("set_climate", heat(21), at(10_000)).unwrap();
    assert_eq!(hp.poll(10 * MIN), None);
    assert_eq!(hp.ir().sent.last().unwrap().target_c, 21);
}

#[test]
fn compressor_rest_after_power_off() {
    let mut hp = HeatPump::new(MockIr::default());
    hp.call("set_climate", heat(21), at(0)).unwrap();
    hp.call("power_off", [], at(10 * MIN)).unwrap();
    let e = hp.call("set_climate", heat(21), at(11 * MIN)).unwrap_err();
    assert_eq!(
        e,
        CallError::Policy(Decision::Deferred {
            retry_after_ms: 2 * MIN as u32
        })
    );
    assert!(hp.call("set_climate", heat(21), at(13 * MIN)).is_ok());
}

#[test]
fn rate_limit_between_commands_but_off_always_allowed() {
    let mut hp = HeatPump::new(MockIr::default());
    hp.call("set_climate", heat(21), at(0)).unwrap();
    let e = hp.call("set_climate", heat(22), at(500)).unwrap_err();
    assert_eq!(
        e,
        CallError::Policy(Decision::Deferred {
            retry_after_ms: 1_500
        })
    );
    assert!(
        hp.call("power_off", [], at(600)).is_ok(),
        "the safe state is never rate-limited"
    );
}

#[test]
fn idempotent_retry_does_not_resend() {
    let mut hp = HeatPump::new(MockIr::default());
    let key = Some(fnv1a64(b"assistant-call-17"));
    let meta = |t| CallMeta {
        now_ms: t,
        idempotency_key: key,
        ..Default::default()
    };
    hp.call("set_climate", heat(23), meta(0)).unwrap();
    // The gateway timed out and retries with the same key, inside the rate limit.
    let again = hp.call("set_climate", heat(23), meta(300)).unwrap();
    assert_eq!(again.state.value.target_c, 23);
    assert_eq!(hp.ir().sent.len(), 1);
}

#[test]
fn transmit_failure_is_not_unknown() {
    let mut hp = HeatPump::new(MockIr {
        fail: true,
        ..Default::default()
    });
    assert_eq!(
        hp.call("set_climate", heat(21), at(0)).unwrap_err(),
        CallError::Transmit
    );
    let s = hp.snapshot(0);
    assert!(
        !s.state.value.power,
        "state not updated when nothing was sent"
    );
    assert_eq!(s.last_outcome, Outcome::Failed);
}

#[test]
fn tools_list_and_result_json() {
    let mut list = String::new();
    write_tools_list(&mut list).unwrap();
    let v: serde_json::Value = serde_json::from_str(&list).unwrap();
    let names: Vec<_> = v["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["set_climate", "power_off", "read_state"]);
    let set = &v["tools"][0];
    assert_eq!(set["inputSchema"]["properties"]["target"]["minimum"], 16);
    assert_eq!(set["_meta"]["no.lindfors/device"]["units"]["target"], "Cel");
    assert_eq!(
        set["_meta"]["no.lindfors/device"]["lease"]["maxMs"],
        240 * MIN
    );
    assert_eq!(v["tools"][2]["annotations"]["readOnlyHint"], true);

    let mut hp = HeatPump::new(MockIr::default());
    let s = hp
        .call(
            "set_climate",
            [
                ("mode", Str("cool")),
                ("target", Int(24)),
                ("for_min", Int(10)),
            ],
            at(0),
        )
        .unwrap();
    let mut out = String::new();
    s.write_json(&mut out).unwrap();
    let o: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(
        o,
        serde_json::json!({
            "power": true, "mode": "cool", "target": 24, "fan": "auto",
            "source": "commanded", "outcome": "unknown", "age_s": 0, "lease_s": 600
        })
    );
}
