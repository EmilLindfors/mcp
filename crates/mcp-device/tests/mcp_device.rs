use mcp_device::desc::find_collision;
use mcp_device::guard::{REVERT_RETRY_MS, Request};
use mcp_device::json::{self, SliceWriter};
use mcp_device::units::{CELSIUS, MINUTE};
use mcp_device::validate::validate;
use mcp_device::*;

const SET: Tool = Tool {
    name: "set_level",
    title: "Set level",
    description: "Set the \"level\".\nSecond line.",
    params: &[
        Param {
            name: "level",
            description: "Target",
            kind: ParamKind::Number {
                min: 0.0,
                max: 100.0,
                unit: units::PERCENT,
            },
            required: true,
        },
        Param {
            name: "count",
            description: "Repeats",
            kind: ParamKind::Integer {
                min: 0,
                max: 10,
                unit: None,
            },
            required: false,
        },
        Param {
            name: "on",
            description: "Enable",
            kind: ParamKind::Bool,
            required: false,
        },
        Param {
            name: "mode",
            description: "Mode",
            kind: ParamKind::Enum(&["heat", "cool"]),
            required: false,
        },
    ],
    output: &[Field {
        name: "applied",
        description: "Outcome",
        kind: ParamKind::Bool,
    }],
    safety: SafetyClass::Actuate,
    idempotent: true,
    dry_run: true,
    lease: Some(LeaseSpec {
        max_ms: 60_000,
        default_ms: None,
        required: true,
    }),
    min_interval_ms: 1_000,
};

const UNLOCK: Tool = Tool {
    safety: SafetyClass::Hazardous,
    lease: None,
    min_interval_ms: 0,
    idempotent: false,
    ..Tool::observe("unlock", "Unlock", "Unlock the door")
};

fn v(args: &[(&'static str, ArgValue<'static>)]) -> Result<(), Reject> {
    validate(&SET, args.iter().copied()).map(|_| ())
}

#[test]
fn rejects_what_pydcp_accepts() {
    use ArgValue::*;
    assert_eq!(
        v(&[("level", Number(f64::NAN))]),
        Err(Reject::NotFinite("level"))
    );
    assert_eq!(
        v(&[("level", Number(f64::INFINITY))]),
        Err(Reject::NotFinite("level"))
    );
    assert_eq!(v(&[("level", Str("nan"))]), Err(Reject::Type("level")));
    assert_eq!(
        v(&[("level", Int(1)), ("on", Str("false"))]),
        Err(Reject::Type("on"))
    );
    assert_eq!(
        v(&[("level", Int(1)), ("count", Number(9.99))]),
        Err(Reject::NotIntegral("count"))
    );
    assert_eq!(
        v(&[("level", Int(1)), ("count", Number(10.9))]),
        Err(Reject::NotIntegral("count"))
    );
}

#[test]
fn validation_rules() {
    use ArgValue::*;
    assert_eq!(v(&[]), Err(Reject::Missing("level")));
    assert_eq!(v(&[("level", Number(100.5))]), Err(Reject::Range("level")));
    assert_eq!(
        v(&[("level", Int(5)), ("level", Int(6))]),
        Err(Reject::Duplicate("level"))
    );
    assert_eq!(
        v(&[("level", Int(5)), ("pin", Int(5))]),
        Err(Reject::UnknownParam)
    );
    assert_eq!(
        v(&[("level", Int(5)), ("mode", Str("blast"))]),
        Err(Reject::UnknownVariant("mode"))
    );
    assert_eq!(v(&[("level", Null)]), Err(Reject::Type("level")));

    let args = validate(
        &SET,
        [
            ("level", Int(50)),
            ("count", Number(3.0)),
            ("mode", Str("cool")),
        ],
    )
    .unwrap();
    assert_eq!(args.number("level"), Some(50.0));
    assert_eq!(args.int("count"), Some(3));
    assert_eq!(args.variant("mode"), Some("cool"));
    assert!(!args.has("on"));

    let digest = |args: &[(&'static str, ArgValue<'static>)]| {
        validate(&SET, args.iter().copied()).unwrap().digest()
    };
    let a = digest(&[("level", Int(50)), ("count", Int(3))]);
    assert_eq!(
        a,
        digest(&[("count", Number(3.0)), ("level", Number(50.0))])
    );
    assert_ne!(a, digest(&[("level", Int(3))]));
    assert_ne!(a, digest(&[("level", Int(51)), ("count", Int(3))]));
}

fn req<'t>(tool: &'t Tool, now: u64) -> Request<'t> {
    Request {
        tool,
        now_ms: now,
        idempotency_key: None,
        args_digest: 0,
        lease_ms: Some(10_000),
        confirmed: false,
    }
}

#[test]
fn guard_leases_expire_on_device() {
    let mut g = Guard::<4, 4>::new();
    let r = req(&SET, 1_000);
    let d = g.admit(&r);
    assert_eq!(
        d,
        Decision::Proceed {
            lease_until: Some(11_000)
        }
    );
    g.record(&r, d, Outcome::Unknown);
    assert_eq!(g.lease_remaining(&SET, 4_000), Some(7_000));
    assert_eq!(g.take_expired(10_999), None);
    assert_eq!(g.take_expired(11_000), Some(SET.id()));
    assert_eq!(g.take_expired(11_000), None, "reported once");

    // The driver could not revert: report it again later, until cancelled.
    g.retry_expired(&SET, 11_000);
    assert_eq!(g.take_expired(11_000 + REVERT_RETRY_MS - 1), None);
    assert_eq!(g.take_expired(11_000 + REVERT_RETRY_MS), Some(SET.id()));
    g.retry_expired(&SET, 20_000);
    g.cancel_lease(&SET);
    assert_eq!(g.take_expired(u64::MAX), None);
}

#[test]
fn guard_lease_policy() {
    let g = Guard::<4, 4>::new();
    let mut r = req(&SET, 0);
    r.lease_ms = None;
    assert_eq!(g.admit(&r), Decision::LeaseRequired);
    r.lease_ms = Some(120_000);
    assert_eq!(g.admit(&r), Decision::LeaseTooLong { max_ms: 60_000 });
    r.lease_ms = Some(0);
    assert_eq!(g.admit(&r), Decision::LeaseTooLong { max_ms: 60_000 });
    let mut u = req(&UNLOCK, 0);
    u.confirmed = true;
    assert_eq!(g.admit(&u), Decision::LeaseNotSupported);
}

#[test]
fn guard_min_interval_and_idempotency() {
    let mut g = Guard::<2, 4>::new();
    let mut r = req(&SET, 5_000);
    r.idempotency_key = Some(fnv1a64(b"call-1"));
    let d = g.admit(&r);
    g.record(&r, d, Outcome::Unknown);

    // Retry with the same key: replayed, no second actuation, even inside the interval.
    let mut retry = r;
    retry.now_ms = 5_200;
    assert_eq!(g.admit(&retry), Decision::Replay(Outcome::Unknown));

    // A new call too soon is deferred.
    let mut next = req(&SET, 5_400);
    next.idempotency_key = Some(fnv1a64(b"call-2"));
    assert_eq!(
        g.admit(&next),
        Decision::Deferred {
            retry_after_ms: 600
        }
    );
    // Deferred calls aren't recorded as actuations.
    g.record(
        &next,
        Decision::Deferred {
            retry_after_ms: 600,
        },
        Outcome::Deferred {
            retry_after_ms: 600,
        },
    );
    next.now_ms = 6_000;
    // Retry the same key once the delay has passed.
    assert!(matches!(g.admit(&next), Decision::Proceed { .. }));

    // Same key with other arguments is another call, not a retry.
    let mut changed = retry;
    changed.args_digest = 1;
    assert_eq!(g.admit(&changed), Decision::KeyReused);

    // Same key on another tool is refused.
    let mut other = req(&UNLOCK, 6_000);
    other.lease_ms = None;
    other.idempotency_key = r.idempotency_key;
    assert_eq!(g.admit(&other), Decision::KeyReused);
}

#[test]
fn hazardous_needs_confirmation() {
    let g = Guard::<1, 1>::new();
    let mut u = req(&UNLOCK, 0);
    u.lease_ms = None;
    assert_eq!(g.admit(&u), Decision::NeedsConfirmation);
    u.confirmed = true;
    assert_eq!(g.admit(&u), Decision::Proceed { lease_until: None });
}

#[test]
fn tools_list_is_valid_mcp_json() {
    let mut buf = [0u8; 4096];
    let mut w = SliceWriter::new(&mut buf);
    json::tools_list_result(&mut w, &[SET, UNLOCK], 3_600_000).unwrap();
    let v: serde_json::Value = serde_json::from_slice(w.as_bytes()).expect("valid JSON");

    assert_eq!(v["resultType"], "complete");
    assert_eq!(v["ttlMs"], 3_600_000);
    let set = &v["tools"][0];
    assert_eq!(set["description"], "Set the \"level\".\nSecond line.");
    assert_eq!(set["inputSchema"]["additionalProperties"], false);
    assert_eq!(set["inputSchema"]["required"], serde_json::json!(["level"]));
    assert_eq!(set["inputSchema"]["properties"]["level"]["maximum"], 100.0);
    assert_eq!(
        set["inputSchema"]["properties"]["level"]["description"],
        "Target [unit: %]"
    );
    assert_eq!(
        set["inputSchema"]["properties"]["mode"]["enum"],
        serde_json::json!(["heat", "cool"])
    );
    assert_eq!(
        set["outputSchema"]["properties"]["applied"]["type"],
        "boolean"
    );
    assert_eq!(set["annotations"]["idempotentHint"], true);
    assert_eq!(set["annotations"]["destructiveHint"], false);
    let ext = &set["_meta"][EXTENSION_ID];
    assert_eq!(ext["safety"], "actuate");
    assert_eq!(ext["lease"]["maxMs"], 60_000);
    assert_eq!(ext["units"]["level"], "%");
    assert!(ext.get("id").is_none(), "belongs to the serial binding");

    let unlock = &v["tools"][1];
    assert_eq!(unlock["annotations"]["destructiveHint"], true);
    assert_eq!(unlock["_meta"][EXTENSION_ID]["requiresConfirmation"], true);
    assert!(unlock.get("outputSchema").is_none());
}

#[test]
fn ids_are_dcp_compatible_and_unique() {
    assert_eq!(SET.id(), dcp_style_crc(b"set_level"));
    assert_eq!(find_collision(&[SET, UNLOCK]), None);
    let _ = (CELSIUS, MINUTE);
}

fn dcp_style_crc(b: &[u8]) -> u16 {
    let mut crc: u16 = 0xFFFF;
    for &x in b {
        crc ^= (x as u16) << 8;
        for _ in 0..8 {
            crc = if crc & 0x8000 != 0 {
                (crc << 1) ^ 0x1021
            } else {
                crc << 1
            };
        }
    }
    crc
}

#[test]
fn slice_writer_remembers_overflow_even_if_the_suffix_fits() {
    use core::fmt::Write;
    let mut buf = [0; 2];
    let mut w = SliceWriter::new(&mut buf);
    w.write_str("{").unwrap();
    assert!(w.write_str("\"on\":true").is_err());
    let _ = w.write_str("}");
    assert_eq!(w.finish(), None);
    let mut w = SliceWriter::new(&mut buf);
    w.write_str("{}").unwrap();
    assert_eq!(w.finish(), Some("{}"));
}

#[test]
fn guard_reserves_capacity_for_leases_and_intervals_before_acting() {
    let mut g = Guard::<0, 1>::new();
    let mut stop = req(&UNLOCK, 0);
    stop.lease_ms = None;
    stop.confirmed = true;
    assert!(g.record(&stop, g.admit(&stop), Outcome::Applied));
    let r = req(&SET, 0);
    assert!(matches!(g.admit(&r), Decision::Proceed { .. }));
    assert!(g.record(&r, g.admit(&r), Outcome::Mismatch));
    assert_eq!(g.lease_remaining(&SET, 0), Some(10_000));
    let other = Tool {
        name: "second",
        ..SET
    };
    assert_eq!(g.admit(&req(&other, 0)), Decision::Capacity);
    assert!(matches!(g.admit(&stop), Decision::Proceed { .. }));
    stop.idempotency_key = Some(1);
    assert_eq!(g.admit(&stop), Decision::Capacity);
}

#[test]
fn unrepresentable_deadlines_and_invalid_defaults_are_refused() {
    let g = Guard::<1, 1>::new();
    for ms in [0, 60_001] {
        let mut tool = SET;
        tool.lease.as_mut().unwrap().default_ms = Some(ms);
        let mut r = req(&tool, 0);
        r.lease_ms = None;
        assert!(matches!(g.admit(&r), Decision::LeaseTooLong { .. }));
    }
    assert!(matches!(
        g.admit(&req(&SET, u64::MAX)),
        Decision::LeaseTooLong { .. }
    ));
}
