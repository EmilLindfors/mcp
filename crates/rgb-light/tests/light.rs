use mcp_device::device::{CallError, CallMeta, Device};
use mcp_device::guard::Decision;
use mcp_device::validate::ArgValue::{self, Int, Number, Str};
use mcp_device::validate::Reject;
use mcp_device::{Outcome, Source};
use rgb_light::sim::{Fault, Room, SimLed, SimSensor, room};
use rgb_light::*;
use serde_json::Value;

type Light = RgbLight<SimLed, SimSensor>;

fn setup() -> (Room, Light) {
    let (world, led, sensor) = room();
    let mut light = RgbLight::new(led, sensor);
    light.calibrate(&mut || {}).expect("calibrated");
    (world, light)
}

fn call(
    l: &mut Light,
    tool: &str,
    args: &[(&'static str, ArgValue<'static>)],
    meta: CallMeta,
) -> Result<(Outcome, Value), CallError> {
    let mut out = String::new();
    let o = l.call(tool, &mut args.iter().copied(), meta, &mut out)?;
    Ok((o, serde_json::from_str(&out).expect("valid JSON")))
}

fn at(t: u64) -> CallMeta {
    CallMeta {
        now_ms: t,
        ..Default::default()
    }
}

/// Poll every 10 ms up to `until`, collecting event names.
fn run(l: &mut Light, from: u64, until: u64) -> Vec<&'static str> {
    let mut events = vec![];
    let mut t = from;
    while t <= until {
        let mut s = String::new();
        if let Some(e) = l.poll(t, &mut s) {
            serde_json::from_str::<Value>(&s).expect("event JSON");
            events.push(e);
        }
        t += 10;
    }
    events
}

/// `call` and `run` fail on anything that isn't JSON.
#[test]
fn a_reading_that_is_no_number_is_no_reading() {
    for reading in [f64::NAN, f64::INFINITY] {
        let (world, mut l) = setup();
        world.borrow_mut().ambient_lux = reading;
        call(&mut l, "set_light", &[("brightness", Int(60))], at(0)).unwrap();
        run(&mut l, 0, 3_000);
        assert_eq!(l.verification(), Verification::Unverified);
        call(&mut l, "read_state", &[], at(3_000)).unwrap();
        assert!(l.calibrate(&mut || {}).is_none());

        // The old calibration is gone, also when the sensor is back.
        world.borrow_mut().ambient_lux = 40.0;
        call(&mut l, "set_light", &[("brightness", Int(90))], at(4_000)).unwrap();
        run(&mut l, 4_000, 6_000);
        assert_eq!(l.verification(), Verification::Unverified);
    }
}

#[test]
fn set_light_is_applied_then_verified_by_the_sensor() {
    let (world, mut l) = setup();
    let (o, s) = call(
        &mut l,
        "set_light",
        &[("brightness", Int(60)), ("hue", Int(240))],
        at(0),
    )
    .unwrap();
    assert_eq!(
        o,
        Outcome::Applied,
        "drove our own output; not yet verified"
    );
    assert_eq!(s["verification"], "pending");
    assert_eq!(world.borrow().led, Rgb { r: 0, g: 0, b: 153 });

    // It settles, goes dark for a moment, and comes back.
    assert!(run(&mut l, 0, 2 * SETTLE_MS + 20).is_empty());
    assert_eq!(world.borrow().led, Rgb { r: 0, g: 0, b: 153 });
    assert_eq!(l.verification(), Verification::Verified);
    let (_, s) = call(&mut l, "read_state", &[], at(500)).unwrap();
    assert_eq!(s["outcome"], "verified");
    assert!(s["measured_lux"].as_f64().unwrap() > 40.0);
}

#[test]
fn unplugged_strip_is_a_mismatch() {
    let (world, mut l) = setup();
    world.borrow_mut().fault = Fault::Unplugged;
    call(
        &mut l,
        "set_light",
        &[("brightness", Int(100)), ("kelvin", Int(4000))],
        at(0),
    )
    .unwrap();
    assert_eq!(run(&mut l, 0, 500), ["mismatch"]);
    let (_, s) = call(&mut l, "read_state", &[], at(600)).unwrap();
    assert_eq!(s["verification"], "mismatch");
    assert_eq!(s["outcome"], "mismatch");
    assert!(s["expected_lux"].as_f64().unwrap() > s["mismatch_lux"].as_f64().unwrap() + 100.0);
}

#[test]
fn dead_green_channel_is_caught_on_green_but_not_on_red() {
    let (world, mut l) = setup();
    world.borrow_mut().fault = Fault::DeadGreen;
    call(
        &mut l,
        "set_light",
        &[("brightness", Int(100)), ("hue", Int(0))],
        at(0),
    )
    .unwrap();
    assert!(run(&mut l, 0, 500).is_empty(), "pure red doesn't use green");
    call(
        &mut l,
        "set_light",
        &[("brightness", Int(100)), ("hue", Int(120))],
        at(1_000),
    )
    .unwrap();
    assert_eq!(run(&mut l, 1_000, 1_500), ["mismatch"]);
}

#[test]
fn no_sensor_means_unverified_not_verified() {
    let (world, led, sensor) = room();
    world.borrow_mut().fault = Fault::SensorDead;
    let mut l = RgbLight::new(led, sensor);
    assert!(l.calibrate(&mut || {}).is_none());
    let (o, s) = call(&mut l, "set_light", &[("brightness", Int(50))], at(0)).unwrap();
    assert_eq!(o, Outcome::Applied);
    assert_eq!(s["verification"], "unverified");
    run(&mut l, 0, 2_000);
    assert_eq!(l.verification(), Verification::Unverified);
}

#[test]
fn wall_switch_turns_state_into_measured_off() {
    let (world, mut l) = setup();
    call(
        &mut l,
        "set_light",
        &[("brightness", Int(80)), ("kelvin", Int(2700))],
        at(0),
    )
    .unwrap();
    assert!(run(&mut l, 0, 1_000).is_empty());
    world.borrow_mut().powered = false;
    let events = run(&mut l, 1_010, 4_000);
    assert_eq!(events, ["external_change"]);
    let st = l.state();
    assert!(!st.value.on);
    assert_eq!(st.source, Source::Measured);
}

#[test]
fn strict_arguments_and_conflicts() {
    let (world, mut l) = setup();
    let e = |r: Result<(Outcome, Value), CallError>| r.unwrap_err();
    assert_eq!(
        e(call(
            &mut l,
            "set_light",
            &[("brightness", Number(f64::NAN))],
            at(0)
        )),
        CallError::Invalid(Reject::NotFinite("brightness"))
    );
    assert_eq!(
        e(call(
            &mut l,
            "set_light",
            &[("brightness", Int(101))],
            at(0)
        )),
        CallError::Invalid(Reject::Range("brightness"))
    );
    assert_eq!(
        e(call(
            &mut l,
            "set_light",
            &[
                ("brightness", Int(50)),
                ("hue", Int(10)),
                ("kelvin", Int(3000))
            ],
            at(0)
        )),
        CallError::Invalid(Reject::Conflict("kelvin"))
    );
    assert_eq!(
        e(call(
            &mut l,
            "set_light",
            &[("brightness", Int(50)), ("saturation", Int(10))],
            at(0)
        )),
        CallError::Invalid(Reject::Conflict("saturation"))
    );
    assert_eq!(
        e(call(
            &mut l,
            "set_light",
            &[("brightness", Int(50)), ("kelvin", Number(2700.5))],
            at(0)
        )),
        CallError::Invalid(Reject::NotIntegral("kelvin"))
    );
    assert_eq!(
        e(call(
            &mut l,
            "blink",
            &[("rate_hz", Int(5)), ("count", Int(3))],
            at(0)
        )),
        CallError::Invalid(Reject::Range("rate_hz")),
        "blink stops at 3 Hz"
    );
    assert_eq!(world.borrow().writes, 3, "only calibration touched the LED");
}

#[test]
fn strobe_needs_confirmation_blink_does_not() {
    let (world, mut l) = setup();
    let args = [("rate_hz", Number(8.0)), ("count", Int(5))];
    assert_eq!(
        call(&mut l, "strobe", &args, at(0)).unwrap_err(),
        CallError::Policy(Decision::NeedsConfirmation)
    );
    let writes = world.borrow().writes;
    run(&mut l, 0, 1_000);
    assert_eq!(
        world.borrow().writes,
        writes,
        "no flashing without confirmation"
    );

    let confirmed = CallMeta {
        now_ms: 1_000,
        confirmed: true,
        ..Default::default()
    };
    call(&mut l, "strobe", &args, confirmed).unwrap();
    // 5 flashes at 8 Hz = 10 toggles, 62 ms apart.
    let events = run(&mut l, 1_000, 2_000);
    assert_eq!(events, ["effect_done"]);
    assert_eq!(
        world.borrow().led,
        Rgb::OFF,
        "back to the previous (off) state"
    );

    assert!(
        call(
            &mut l,
            "blink",
            &[("rate_hz", Int(2)), ("count", Int(2))],
            at(3_000)
        )
        .is_ok()
    );
}

#[test]
fn blink_returns_to_previous_setting_and_reverifies() {
    let (world, mut l) = setup();
    call(
        &mut l,
        "set_light",
        &[("brightness", Int(40)), ("kelvin", Int(3000))],
        at(0),
    )
    .unwrap();
    run(&mut l, 0, 500);
    let before = world.borrow().led;
    call(
        &mut l,
        "blink",
        &[("rate_hz", Int(2)), ("count", Int(3))],
        at(1_000),
    )
    .unwrap();
    let events = run(&mut l, 1_000, 5_000);
    assert_eq!(events, ["effect_done"]);
    assert_eq!(world.borrow().led, before);
    assert_eq!(l.verification(), Verification::Verified);
}

#[test]
fn temporary_setting_is_restored_by_the_device() {
    let (world, mut l) = setup();
    call(
        &mut l,
        "set_light",
        &[("brightness", Int(30)), ("kelvin", Int(2700))],
        at(0),
    )
    .unwrap();
    let warm = world.borrow().led;
    let (_, s) = call(
        &mut l,
        "set_light",
        &[
            ("brightness", Int(100)),
            ("kelvin", Int(6500)),
            ("for_min", Int(10)),
        ],
        at(1_000),
    )
    .unwrap();
    assert_eq!(s["lease_s"], 600);
    let events = run(&mut l, 1_000, 1_000 + 10 * 60_000 + 500);
    assert!(events.contains(&"lease_expired"), "{events:?}");
    assert_eq!(world.borrow().led, warm);
}

#[test]
fn failed_restore_is_retried_until_the_driver_recovers() {
    let (world, mut l) = setup();
    let args = [("brightness", Int(100)), ("for_min", Int(1))];
    call(&mut l, "set_light", &args, at(0)).unwrap();
    world.borrow_mut().fault = Fault::DriverError;
    let events = run(&mut l, 60_000, 60_500);
    assert_eq!(events, ["restore_failed"], "reported once, then backs off");
    assert_ne!(world.borrow().led, Rgb::OFF);

    world.borrow_mut().fault = Fault::None;
    let events = run(&mut l, 60_510, 120_000);
    assert_eq!(events, ["lease_expired"]);
    assert_eq!(world.borrow().led, Rgb::OFF);
}

#[test]
fn failed_off_keeps_the_pending_restore() {
    let (world, mut l) = setup();
    let args = [("brightness", Int(100)), ("for_min", Int(1))];
    call(&mut l, "set_light", &args, at(0)).unwrap();
    world.borrow_mut().fault = Fault::DriverError;
    assert_eq!(
        call(&mut l, "off", &[], at(1_000)).unwrap_err(),
        CallError::Transmit
    );
    world.borrow_mut().fault = Fault::None;
    run(&mut l, 1_000, 60_500);
    assert_eq!(world.borrow().led, Rgb::OFF, "the lease still ends");
}

#[test]
fn failed_restore_still_returns_to_an_earlier_setting() {
    let (world, mut l) = setup();
    call(&mut l, "set_light", &[("brightness", Int(30))], at(0)).unwrap();
    let before = world.borrow().led;
    let args = [("brightness", Int(100)), ("for_min", Int(1))];
    call(&mut l, "set_light", &args, at(1_000)).unwrap();
    world.borrow_mut().fault = Fault::DriverError;
    run(&mut l, 1_000, 62_000);
    world.borrow_mut().fault = Fault::None;
    run(&mut l, 62_010, 70_000);
    assert_eq!(world.borrow().led, before);
}

#[test]
fn a_fade_on_a_dead_driver_fails_and_keeps_the_lease() {
    let (world, mut l) = setup();
    let args = [("brightness", Int(100)), ("for_min", Int(1))];
    call(&mut l, "set_light", &args, at(0)).unwrap();
    world.borrow_mut().fault = Fault::DriverError;
    let args = [("brightness", Int(0)), ("fade_ms", Int(500))];
    assert_eq!(
        call(&mut l, "set_light", &args, at(1_000)).unwrap_err(),
        CallError::Transmit
    );
    world.borrow_mut().fault = Fault::None;
    run(&mut l, 1_000, 61_000);
    assert_eq!(world.borrow().led, Rgb::OFF, "the lease still ends");
}

#[test]
fn a_fade_that_fails_midway_is_finished_later() {
    let (world, mut l) = setup();
    call(&mut l, "set_light", &[("brightness", Int(100))], at(0)).unwrap();
    let args = [("brightness", Int(0)), ("fade_ms", Int(1_000))];
    call(&mut l, "set_light", &args, at(1_000)).unwrap();
    run(&mut l, 1_000, 1_500);
    world.borrow_mut().fault = Fault::DriverError;
    let events = run(&mut l, 1_510, 3_000);
    assert_eq!(events, ["write_failed"]);
    let (_, s) = call(&mut l, "read_state", &[], at(3_000)).unwrap();
    assert_eq!(s["outcome"], "failed", "it is still lit: {s}");
    assert_eq!(s["verification"], "pending", "checked after the retry: {s}");

    world.borrow_mut().fault = Fault::None;
    assert_eq!(run(&mut l, 3_010, 10_000), ["write_recovered"]);
    assert_eq!(world.borrow().led, Rgb::OFF);
    assert_eq!(l.verification(), Verification::Verified);
}

#[test]
fn failed_off_during_a_fade_or_effect_still_reaches_the_reported_state() {
    for effect in [false, true] {
        let (world, mut l) = setup();
        if effect {
            let args = [("rate_hz", Int(1)), ("count", Int(5))];
            call(&mut l, "blink", &args, at(1_000)).unwrap();
        } else {
            call(&mut l, "set_light", &[("brightness", Int(100))], at(0)).unwrap();
            let args = [("brightness", Int(0)), ("fade_ms", Int(10_000))];
            call(&mut l, "set_light", &args, at(1_000)).unwrap();
        }
        run(&mut l, 1_000, 2_000);
        world.borrow_mut().fault = Fault::DriverError;
        call(&mut l, "off", &[], at(2_000)).unwrap_err();
        world.borrow_mut().fault = Fault::None;
        run(&mut l, 2_000, 9_000);
        assert!(!l.state().value.on);
        assert_eq!(world.borrow().led, Rgb::OFF, "effect: {effect}");
    }
}

#[test]
fn failed_end_of_an_effect_is_retried() {
    let (world, mut l) = setup();
    let args = [("rate_hz", Int(1)), ("count", Int(1))];
    let (_, s) = call(&mut l, "blink", &args, at(0)).unwrap();
    assert_eq!(s["verification"], "pending", "checked after the effect");
    run(&mut l, 0, 100);
    world.borrow_mut().fault = Fault::DriverError;
    run(&mut l, 110, 1_500);
    assert_ne!(world.borrow().led, Rgb::OFF);
    world.borrow_mut().fault = Fault::None;
    run(&mut l, 1_510, 8_000);
    assert_eq!(world.borrow().led, Rgb::OFF);
}

#[test]
fn light_stays_off_after_a_power_cut_as_reported() {
    let (world, mut l) = setup();
    let args = [("brightness", Int(100)), ("for_min", Int(1))];
    call(&mut l, "set_light", &args, at(0)).unwrap();
    run(&mut l, 0, 5_000);
    world.borrow_mut().powered = false;
    assert_eq!(run(&mut l, 5_010, 9_000), ["external_change"]);
    world.borrow_mut().powered = true;
    run(&mut l, 9_010, 120_000);
    assert!(!l.state().value.on);
    assert_eq!(world.borrow().emitted(), Rgb::OFF);
}

#[test]
fn an_owed_write_is_never_verified_even_within_tolerance() {
    let (world, mut l) = setup();
    call(&mut l, "set_light", &[("brightness", Int(2))], at(0)).unwrap();
    let args = [("brightness", Int(0)), ("fade_ms", Int(500))];
    call(&mut l, "set_light", &args, at(1_000)).unwrap();
    world.borrow_mut().fault = Fault::DriverError;
    run(&mut l, 1_000, 4_000);
    assert_ne!(world.borrow().led, Rgb::OFF);
    assert!(matches!(l.verification(), Verification::Pending { .. }));
    world.borrow_mut().fault = Fault::None;
    run(&mut l, 4_010, 10_000);
    assert_eq!(world.borrow().led, Rgb::OFF);
    assert_eq!(l.verification(), Verification::Unverified, "2 % is too dim");
}

#[test]
fn dusk_and_a_weak_channel_are_not_a_wall_switch() {
    for dusk in [true, false] {
        let (world, led, sensor) = room();
        world.borrow_mut().ambient_lux = 500.0;
        let mut l = RgbLight::new(led, sensor);
        l.calibrate(&mut || {}).unwrap();
        let args = [
            ("brightness", Int(if dusk { 30 } else { 100 })),
            ("kelvin", Int(6500)),
        ];
        call(&mut l, "set_light", &args, at(0)).unwrap();
        run(&mut l, 0, 2_000);
        if dusk {
            world.borrow_mut().ambient_lux = 350.0;
        } else {
            world.borrow_mut().fault = Fault::DeadGreen;
        }
        let events = run(&mut l, 2_010, 20_000);
        assert!(!events.contains(&"external_change"), "{events:?}");
        assert!(l.state().value.on);
        assert_ne!(world.borrow().emitted(), Rgb::OFF);
        if dusk {
            assert_eq!(l.verification(), Verification::Verified);
        }
    }
}

#[test]
fn a_power_cut_with_a_failing_driver_is_not_verified() {
    let (world, mut l) = setup();
    call(&mut l, "set_light", &[("brightness", Int(100))], at(0)).unwrap();
    run(&mut l, 0, 2_000);
    assert_eq!(l.verification(), Verification::Verified);
    world.borrow_mut().powered = false;
    world.borrow_mut().fault = Fault::DriverError;
    run(&mut l, 2_010, 6_000);
    assert_eq!(l.verification(), Verification::Unverified);
    world.borrow_mut().fault = Fault::None;
    assert_eq!(run(&mut l, 6_010, 10_000), ["external_change"]);
}

/// Cut the power and stop while the light checks whether it is still lit.
fn during_power_check() -> (Room, Light, u64) {
    let (world, mut l) = setup();
    call(&mut l, "set_light", &[("brightness", Int(100))], at(0)).unwrap();
    run(&mut l, 0, 2_000);
    world.borrow_mut().powered = false;
    let mut now = 2_000;
    while l.output() != Rgb::OFF {
        now += 10;
        assert!(now < 10_000, "never checked");
        l.poll(now, &mut String::new());
    }
    (world, l, now)
}

#[test]
fn a_command_or_calibration_replaces_a_running_power_check() {
    for calibrate in [true, false] {
        let (world, mut l, now) = during_power_check();
        world.borrow_mut().powered = true;
        if calibrate {
            l.calibrate(&mut || {}).unwrap();
        } else {
            call(&mut l, "set_light", &[("brightness", Int(60))], at(now)).unwrap();
        }
        assert!(run(&mut l, now, now + 5_000).is_empty());
        assert!(l.state().value.on);
        assert_eq!(world.borrow().emitted(), l.state().value.rgb());
    }
}

#[test]
fn a_dead_channel_does_not_make_the_light_blink_forever() {
    let (world, mut l) = setup();
    let args = [("brightness", Int(100)), ("kelvin", Int(6500))];
    call(&mut l, "set_light", &args, at(0)).unwrap();
    run(&mut l, 0, 2_000);
    world.borrow_mut().fault = Fault::DeadGreen;
    let writes = world.borrow().writes;
    run(&mut l, 2_010, 120_000);
    assert_eq!(
        world.borrow().writes,
        writes + 2,
        "checked once: off and on"
    );
}

#[test]
fn a_setting_too_dim_to_tell_from_dark_is_unverified() {
    for fault in [Fault::Unplugged, Fault::None] {
        let (world, mut l) = setup();
        world.borrow_mut().fault = fault;
        call(&mut l, "set_light", &[("brightness", Int(1))], at(0)).unwrap();
        run(&mut l, 0, 5_000);
        assert_eq!(l.verification(), Verification::Unverified);
    }
}

#[test]
fn verified_ends_when_the_sensor_dies() {
    let (world, mut l) = setup();
    call(&mut l, "set_light", &[("brightness", Int(100))], at(0)).unwrap();
    run(&mut l, 0, 2_000);
    let (_, s) = call(&mut l, "read_state", &[], at(2_000)).unwrap();
    assert_eq!(s["verification"], "verified");
    assert!(s["checked_age_s"].is_u64(), "{s}");

    world.borrow_mut().fault = Fault::SensorDead;
    run(&mut l, 2_010, 5_000);
    let (_, s) = call(&mut l, "read_state", &[], at(5_000)).unwrap();
    assert_eq!(s["verification"], "unverified");
    assert!(s.get("checked_age_s").is_none(), "{s}");

    // Daylight may have changed meanwhile, so only a new check can confirm it.
    world.borrow_mut().fault = Fault::None;
    run(&mut l, 5_010, 8_000);
    assert_eq!(l.verification(), Verification::Unverified);
    call(&mut l, "set_light", &[("brightness", Int(100))], at(8_000)).unwrap();
    run(&mut l, 8_000, 9_000);
    assert_eq!(l.verification(), Verification::Verified);
}

#[test]
fn a_blink_that_never_happened_stays_failed() {
    let (world, mut l) = setup();
    let args = [("rate_hz", Int(1)), ("count", Int(3))];
    call(&mut l, "blink", &args, at(0)).unwrap();
    world.borrow_mut().fault = Fault::DriverError;
    assert_eq!(run(&mut l, 0, 500), ["write_failed"]);
    world.borrow_mut().fault = Fault::None;
    run(&mut l, 510, 9_000);
    let (_, s) = call(&mut l, "read_state", &[], at(9_000)).unwrap();
    assert_eq!(s["outcome"], "failed", "checking the setting says nothing");
    assert_eq!(s["effect"], Value::Null);
}

/// Turn on at 100 %, verify, then cut the power until the light notices.
fn after_power_cut() -> (Room, Light, u64) {
    let (world, mut l) = setup();
    call(&mut l, "set_light", &[("brightness", Int(100))], at(0)).unwrap();
    run(&mut l, 0, 1_000);
    world.borrow_mut().powered = false;
    assert_eq!(run(&mut l, 1_010, 6_000), ["external_change"]);
    (world, l, 6_010)
}

#[test]
fn a_power_cut_stays_a_mismatch_until_the_next_setting() {
    // The sensor drops out and returns.
    let (world, mut l, t) = after_power_cut();
    world.borrow_mut().fault = Fault::SensorDead;
    run(&mut l, t, t + 3_000);
    world.borrow_mut().fault = Fault::None;
    run(&mut l, t + 3_010, t + 6_000);
    assert!(matches!(l.verification(), Verification::Mismatch { .. }));

    // An effect isn't a new setting.
    let (_, mut l, t) = after_power_cut();
    call(
        &mut l,
        "blink",
        &[("rate_hz", Int(2)), ("count", Int(2))],
        at(t),
    )
    .unwrap();
    run(&mut l, t, t + 4_000);
    assert!(matches!(l.verification(), Verification::Mismatch { .. }));

    let (world, mut l, t) = after_power_cut();
    world.borrow_mut().powered = true;
    call(&mut l, "set_light", &[("brightness", Int(100))], at(t)).unwrap();
    run(&mut l, t, t + 1_000);
    assert_eq!(l.verification(), Verification::Verified);
}

#[test]
fn a_blinks_outcome_is_not_changed_by_a_later_power_cut() {
    let (world, mut l) = setup();
    call(&mut l, "set_light", &[("brightness", Int(100))], at(0)).unwrap();
    run(&mut l, 0, 1_000);
    let args = [("rate_hz", Int(2)), ("count", Int(1))];
    call(&mut l, "blink", &args, at(1_010)).unwrap();
    run(&mut l, 1_010, 4_000);
    world.borrow_mut().powered = false;
    assert_eq!(run(&mut l, 4_010, 9_000), ["external_change"]);
    let (_, s) = call(&mut l, "read_state", &[], at(9_000)).unwrap();
    assert_eq!(s["outcome"], "applied");
}

#[test]
fn a_light_that_drifts_is_no_longer_verified() {
    let (world, mut l) = setup();
    call(&mut l, "set_light", &[("brightness", Int(100))], at(0)).unwrap();
    run(&mut l, 0, 1_000);
    world.borrow_mut().gain_lux = 180.0; // 45 %
    run(&mut l, 1_010, 4_000);
    assert_eq!(l.verification(), Verification::Unverified);
    // Daylight that makes up for it proves nothing.
    world.borrow_mut().ambient_lux += 180.0;
    run(&mut l, 4_010, 8_000);
    assert_eq!(l.verification(), Verification::Unverified);
}

#[test]
fn repeating_a_command_is_not_evidence() {
    let (world, mut l) = setup();
    call(&mut l, "set_light", &[("brightness", Int(100))], at(0)).unwrap();
    run(&mut l, 0, 1_000);
    world.borrow_mut().stuck = true;
    for i in 1..4 {
        let t = i * 2_000;
        call(&mut l, "set_light", &[("brightness", Int(90))], at(t)).unwrap();
        run(&mut l, t, t + 1_900);
        assert_ne!(l.verification(), Verification::Verified, "attempt {i}");
    }
}

#[test]
fn slow_daylight_does_not_cause_a_false_verdict() {
    let (world, mut l) = setup();
    let set = |l: &mut Light, b, t| {
        call(l, "set_light", &[("brightness", Int(b))], at(t)).unwrap();
        run(l, t, t + 1_900);
        l.verification()
    };
    assert_eq!(set(&mut l, 100, 0), Verification::Verified);
    // The sun comes up while the light is on.
    world.borrow_mut().ambient_lux = 300.0;
    run(&mut l, 2_000, 4_000);
    assert_eq!(set(&mut l, 40, 4_010), Verification::Verified);
    assert_eq!(set(&mut l, 0, 6_000), Verification::Verified);
    // An unplugged lamp doesn't pass because the room is bright.
    world.borrow_mut().fault = Fault::Unplugged;
    assert!(matches!(
        set(&mut l, 100, 8_000),
        Verification::Mismatch { .. }
    ));
    world.borrow_mut().ambient_lux = 700.0;
    run(&mut l, 9_910, 12_000);
    assert!(matches!(
        set(&mut l, 100, 12_010),
        Verification::Mismatch { .. }
    ));
    // Plugged in again, the same command confirms it.
    world.borrow_mut().fault = Fault::None;
    assert_eq!(set(&mut l, 100, 14_000), Verification::Verified);
}

fn set(l: &mut Light, args: &[(&'static str, ArgValue<'static>)], t: u64) {
    call(l, "set_light", args, at(t)).unwrap();
}

#[test]
fn a_stuck_lamp_is_never_verified_off() {
    let (world, mut l) = setup();
    set(&mut l, &[("brightness", Int(100))], 0);
    run(&mut l, 0, 2_000);
    assert_eq!(l.verification(), Verification::Verified);
    world.borrow_mut().stuck = true;
    for t in [2_010, 5_000, 8_000] {
        call(&mut l, "off", &[], at(t)).unwrap();
        run(&mut l, t, t + 2_900);
        assert_ne!(l.verification(), Verification::Verified, "off at {t}");
    }
}

#[test]
fn daylight_during_a_long_action_proves_nothing() {
    // A fade, a slow blink and a driver outage, with the room getting
    // brighter or darker while they last.
    for action in 0..3 {
        for (fault, start, end) in [
            (Fault::Unplugged, 40.0, 370.0),
            (Fault::None, 370.0, 40.0),
            (Fault::None, 40.0, 370.0),
        ] {
            let (world, mut l) = setup();
            world.borrow_mut().ambient_lux = start;
            run(&mut l, 0, 30_000); // get used to the daylight
            world.borrow_mut().fault = fault;
            let mut t = 30_010;
            match action {
                0 => set(
                    &mut l,
                    &[("brightness", Int(100)), ("fade_ms", Int(10_000))],
                    t,
                ),
                1 => {
                    set(&mut l, &[("brightness", Int(100))], t);
                    let args = [("rate_hz", Number(0.2)), ("count", Int(3))];
                    call(&mut l, "blink", &args, at(t + 110)).unwrap();
                }
                _ => {
                    set(
                        &mut l,
                        &[("brightness", Int(100)), ("fade_ms", Int(1_000))],
                        t,
                    );
                    run(&mut l, t, t + 500);
                    world.borrow_mut().fault = Fault::DriverError;
                    run(&mut l, t + 510, t + 4_000);
                    world.borrow_mut().fault = fault;
                    t += 4_010;
                }
            }
            run(&mut l, t, t + 700);
            world.borrow_mut().ambient_lux = end;
            run(&mut l, t + 710, t + 25_000);
            let v = l.verification();
            if fault == Fault::None {
                assert_eq!(v, Verification::Verified, "action {action}");
            } else {
                assert!(
                    matches!(v, Verification::Mismatch { .. }),
                    "{action}: {v:?}"
                );
            }
        }
    }
}

#[test]
fn a_stream_of_commands_does_not_verify_an_unplugged_lamp() {
    let (world, mut l) = setup();
    world.borrow_mut().fault = Fault::Unplugged;
    for i in 0..40_u64 {
        set(&mut l, &[("brightness", Int(100))], i * 150);
        run(&mut l, i * 150, i * 150 + 140);
        world.borrow_mut().ambient_lux += 9.0;
    }
    run(&mut l, 6_000, 8_000);
    assert!(matches!(l.verification(), Verification::Mismatch { .. }));
}

#[test]
fn verified_off_ends_when_the_room_lights_up_again() {
    let (world, mut l) = setup();
    set(&mut l, &[("brightness", Int(100))], 0);
    run(&mut l, 0, 2_000);
    call(&mut l, "off", &[], at(2_010)).unwrap();
    run(&mut l, 2_010, 4_000);
    assert_eq!(l.verification(), Verification::Verified);
    world.borrow_mut().ambient_lux += 400.0;
    run(&mut l, 4_010, 7_000);
    assert_eq!(l.verification(), Verification::Unverified);
}

#[test]
fn a_blink_during_a_check_is_not_mistaken_for_it() {
    for start in (200..600).step_by(20) {
        let (_, mut l) = setup();
        set(&mut l, &[("brightness", Int(100))], 0);
        run(&mut l, 0, start);
        let args = [("rate_hz", Int(3)), ("count", Int(2))];
        call(&mut l, "blink", &args, at(start)).unwrap();
        assert_eq!(run(&mut l, start, 4_000), ["effect_done"], "at {start}");
        assert_eq!(l.verification(), Verification::Verified, "at {start}");
    }
}

#[test]
fn a_driver_that_dies_during_a_check_is_not_verified() {
    for dies in (100..600).step_by(20) {
        let (world, mut l) = setup();
        set(&mut l, &[("brightness", Int(100))], 0);
        run(&mut l, 0, dies);
        world.borrow_mut().fault = Fault::DriverError;
        run(&mut l, dies + 10, 3_000);
        if world.borrow().led == Rgb::OFF {
            assert_ne!(l.verification(), Verification::Verified, "at {dies}");
        }
        world.borrow_mut().fault = Fault::None;
        run(&mut l, 3_010, 9_000);
        assert_eq!(l.verification(), Verification::Verified, "at {dies}");
    }
}

#[test]
fn every_step_of_a_long_run_is_verified() {
    let (_, mut l) = setup();
    let levels = [100, 50, 80, 30, 95, 45];
    for i in 0..600_u64 {
        let args = [("brightness", Int(levels[i as usize % levels.len()]))];
        call(&mut l, "set_light", &args, at(i * 1_000)).unwrap();
        assert!(run(&mut l, i * 1_000, i * 1_000 + 990).is_empty(), "{i}");
        assert_eq!(l.verification(), Verification::Verified, "{i}");
    }
}

#[test]
fn a_slow_sensor_and_late_polls_give_no_false_verdict() {
    let (world, mut l) = setup();
    let mut seen = std::collections::VecDeque::from([Rgb::OFF; 15]); // 150 ms
    let fade = ("fade_ms", Int(1_000));
    set(&mut l, &[("brightness", Int(100)), fade], 0);
    for step in 0..500 {
        let t = step * 10;
        let emitted = world.borrow().emitted();
        seen.push_back(emitted);
        world.borrow_mut().seen = seen.pop_front();
        // The device is busy while the fade should end and be checked.
        if !(200..1_250).contains(&t) {
            let event = l.poll(t, &mut String::new());
            assert_eq!(event, None, "at {t}");
        }
        if t == 2_500 {
            assert_eq!(l.verification(), Verification::Verified);
            call(&mut l, "off", &[], at(t)).unwrap();
        }
    }
    assert_eq!(l.verification(), Verification::Verified);
}

#[test]
fn a_check_that_is_finished_too_late_proves_nothing() {
    let (world, mut l) = setup();
    world.borrow_mut().fault = Fault::Unplugged;
    world.borrow_mut().ambient_lux = 368.0;
    set(&mut l, &[("brightness", Int(100))], 0);
    run(&mut l, 0, 250);
    assert_eq!(l.output(), Rgb::OFF, "measuring");
    // The room gets darker while the device is busy.
    world.borrow_mut().ambient_lux = 40.0;
    l.poll(5_000, &mut String::new());
    assert_eq!(l.verification(), Verification::Unverified);
}

#[test]
fn off_after_a_power_cut_is_no_longer_a_mismatch() {
    let (_, mut l, t) = after_power_cut();
    call(&mut l, "off", &[], at(t)).unwrap();
    run(&mut l, t, t + 2_000);
    assert_eq!(l.verification(), Verification::Unverified);
}

#[test]
fn a_failed_command_stays_failed_after_a_check() {
    let (world, mut l) = setup();
    set(&mut l, &[("brightness", Int(100))], 0);
    world.borrow_mut().fault = Fault::DriverError;
    call(&mut l, "off", &[], at(110)).unwrap_err();
    world.borrow_mut().fault = Fault::None;
    run(&mut l, 110, 2_000);
    assert_eq!(l.verification(), Verification::Verified, "still at 100 %");
    let (_, s) = call(&mut l, "read_state", &[], at(2_000)).unwrap();
    assert_eq!(s["outcome"], "failed");
}

#[test]
fn calibration_needs_a_lamp_that_stands_out() {
    let (world, mut l) = setup();
    set(&mut l, &[("brightness", Int(100))], 0);
    run(&mut l, 0, 3_000);
    assert_eq!(l.verification(), Verification::Verified);
    world.borrow_mut().ambient_lux = 20_000.0; // sunlight
    assert_eq!(l.calibrate(&mut || {}), None);
    assert_eq!(l.verification(), Verification::Unverified);
}

/// Counts a flash when the lamp comes on from dark, or gets at least 10 % of
/// full brightness brighter after getting as much darker.
#[derive(Default)]
struct Flashes {
    rising: bool,
    turn: f64,
    times: Vec<u64>,
}

impl Flashes {
    fn see(&mut self, world: &Room, t: u64) {
        let now = world.borrow().led.luminance();
        if self.rising {
            self.turn = self.turn.max(now);
            if now == 0.0 || self.turn - now >= 0.1 {
                (self.rising, self.turn) = (false, now);
            }
        } else {
            self.turn = self.turn.min(now);
            if now > 0.0 && (self.turn == 0.0 || now - self.turn >= 0.1) {
                (self.rising, self.turn) = (true, now);
                self.times.push(t);
            }
        }
    }
}

/// Most flashes within any one second.
fn most_flashes(times: &[u64]) -> usize {
    times
        .iter()
        .map(|&t| {
            times
                .iter()
                .filter(|&&u| (t..t + 1_000).contains(&u))
                .count()
        })
        .max()
        .unwrap_or(0)
}

#[test]
fn only_a_confirmed_strobe_flashes_more_than_three_times_a_second() {
    let mut seed = 0x2545_f491_4f6c_dd1d_u64;
    let mut rnd = |n: u64| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed % n
    };
    // A steady stream, as from a slider, and then random commands.
    for case in 0..150 {
        let (world, mut l) = setup();
        let (mut t, mut flashes) = (5_000, Flashes::default());
        for _ in 0..60 {
            let level = ("brightness", Int(1 + rnd(100) as i64));
            let _ = match if case < 40 { 0 } else { rnd(5) } {
                0 | 1 => call(&mut l, "set_light", &[level], at(t)),
                2 => call(&mut l, "off", &[], at(t)),
                3 => call(&mut l, "set_light", &[("brightness", Int(0))], at(t)),
                _ => {
                    let args = [("rate_hz", Int(3)), ("count", Int(3))];
                    call(&mut l, "blink", &args, at(t))
                }
            };
            // Sometimes the device is busy and polls late.
            let (step, wait) = if case < 40 {
                (10, 110 + 10 * case)
            } else {
                ([10, 10, 10, 700][rnd(4) as usize], 10 * rnd(60))
            };
            let until = t + wait;
            loop {
                flashes.see(&world, t);
                if t >= until {
                    break;
                }
                t += step;
                l.poll(t, &mut String::new());
            }
        }
        let most = most_flashes(&flashes.times);
        assert!(most <= 3, "case {case}: {most} flashes in a second");
    }
}

/// Poll with the given step and note when the lamp flashes.
fn flashes(world: &Room, l: &mut Light, from: u64, until: u64, step: u64) -> Vec<u64> {
    let mut flashes = Flashes::default();
    for t in (from..until).step_by(step as usize) {
        flashes.see(world, t);
        l.poll(t, &mut String::new());
        flashes.see(world, t);
    }
    flashes.times
}

#[test]
fn switching_between_levels_or_colours_is_flashing_too() {
    let level = |b| vec![("brightness", Int(b))];
    let hue = |h| vec![("brightness", Int(100)), ("hue", Int(h))];
    for pair in [
        [level(100), level(1)],
        [level(60), level(30)],
        [hue(0), hue(240)],  // red and blue
        [hue(0), hue(180)],  // red and cyan
        [hue(60), hue(240)], // yellow and blue
    ] {
        let (world, mut l) = setup();
        let mut flashes = Flashes::default();
        let (mut retry_at, mut next) = (None, 0);
        for t in (5_000..12_000).step_by(10) {
            if t % 110 == 0 {
                let result = call(&mut l, "set_light", &pair[next % 2], at(t));
                match result {
                    Err(CallError::Policy(Decision::Deferred { retry_after_ms })) => {
                        let at = t + u64::from(retry_after_ms);
                        assert!(retry_at.is_none_or(|earlier| earlier == at));
                        retry_at = Some(at);
                    }
                    _ => {
                        assert!(retry_at.is_none_or(|at| t >= at));
                        retry_at = None;
                        next += 1;
                    }
                }
            }
            flashes.see(&world, t);
            l.poll(t, &mut String::new());
            flashes.see(&world, t);
        }
        assert!(next > 10 && next < 50, "{pair:?}: {next} changes");
        let most = most_flashes(&flashes.times);
        assert!(most <= 3, "{pair:?}: {most} flashes in a second");
    }
}

#[test]
fn small_steps_are_not_flashing() {
    let (_, mut l) = setup();
    for i in 0..60 {
        let t = 5_000 + i * 110;
        // `set` fails the test if the light refuses.
        set(&mut l, &[("brightness", Int(50 + (i % 2) as i64 * 5))], t);
        run(&mut l, t, t + 100);
    }
}

#[test]
fn the_retry_time_is_long_enough() {
    let (_, mut l) = setup();
    let on = [("brightness", Int(100))];
    for i in 0..3 {
        set(&mut l, &on, 5_000 + i * 110);
        call(&mut l, "off", &[], at(5_050 + i * 110)).unwrap();
    }
    for t in (5_280..5_900).step_by(10) {
        let Err(CallError::Policy(Decision::Deferred { retry_after_ms })) =
            call(&mut l, "set_light", &on, at(t))
        else {
            panic!("a fourth flash at {t}");
        };
        assert_eq!(t + u64::from(retry_after_ms), 6_000);
        let (_, s) = call(
            &mut l,
            "set_light",
            &on,
            CallMeta {
                dry_run: true,
                ..at(t)
            },
        )
        .unwrap();
        assert_eq!(s["preview"]["retry_after_ms"], retry_after_ms, "{s}");
    }
    set(&mut l, &on, 6_000);
}

#[test]
fn a_strobe_does_not_postpone_the_end_of_a_lease() {
    for (before, during) in [(100, 0), (0, 100), (100, 50)] {
        let (_, mut l) = setup();
        set(&mut l, &[("brightness", Int(before))], 0);
        run(&mut l, 0, 2_000);
        set(
            &mut l,
            &[("brightness", Int(during)), ("for_min", Int(1))],
            2_000,
        );
        run(&mut l, 2_000, 60_990);
        let meta = CallMeta {
            confirmed: true,
            ..at(61_000)
        };
        let args = [("rate_hz", Int(4)), ("count", Int(50))];
        call(&mut l, "strobe", &args, meta).unwrap();
        let events = run(&mut l, 61_000, 62_500);
        assert_eq!(events, ["lease_expired"], "{before} {during}");
        run(&mut l, 62_510, 64_000); // and the check that follows
        assert_eq!(l.state().value.on, before > 0, "{before} {during}");
        assert_eq!(l.output(), l.state().value.rgb(), "{before} {during}");
    }
}

#[test]
fn a_strobe_never_exceeds_the_confirmed_rate() {
    let (world, mut l) = setup();
    let meta = CallMeta {
        confirmed: true,
        ..at(5_000)
    };
    let args = [("rate_hz", Int(4)), ("count", Int(20))];
    call(&mut l, "strobe", &args, meta).unwrap();
    let mut times = flashes(&world, &mut l, 5_000, 6_000, 10);
    times.extend(flashes(&world, &mut l, 8_000, 12_000, 10)); // after a stall
    assert!(times.len() > 10 && most_flashes(&times) <= 4, "{times:?}");
}

#[test]
fn a_lease_that_ends_during_a_blink_adds_no_flash() {
    for start in (58_000..59_990).step_by(50) {
        let (world, mut l) = setup();
        set(&mut l, &[("brightness", Int(100))], 0);
        run(&mut l, 0, 2_000);
        set(
            &mut l,
            &[("brightness", Int(0)), ("for_min", Int(1))],
            2_000,
        );
        let start = start + 2_000;
        run(&mut l, 2_000, start - 10);
        let args = [("rate_hz", Int(3)), ("count", Int(9))];
        call(&mut l, "blink", &args, at(start)).unwrap();
        let times = flashes(&world, &mut l, start, 66_000, 10);
        assert!(most_flashes(&times) <= 3, "{start}: {times:?}");
        assert!(l.state().value.on, "restored");
    }
}

#[test]
fn a_command_during_a_check_starts_a_new_one() {
    for t in (110..700).step_by(20) {
        let (_, mut l) = setup();
        set(&mut l, &[("brightness", Int(100))], 0);
        run(&mut l, 0, t);
        set(&mut l, &[("brightness", Int(60))], t);
        run(&mut l, t, t + 3_000);
        assert_eq!(l.verification(), Verification::Verified, "at {t}");
    }
}

#[test]
fn a_blink_cut_short_by_the_driver_is_checked_soon() {
    let (world, mut l) = setup();
    set(&mut l, &[("brightness", Int(100))], 0);
    run(&mut l, 0, 2_000);
    let args = [("rate_hz", Number(0.2)), ("count", Int(20))];
    call(&mut l, "blink", &args, at(2_010)).unwrap();
    run(&mut l, 2_010, 3_000);
    world.borrow_mut().fault = Fault::DriverError;
    assert_eq!(run(&mut l, 3_010, 5_000), ["write_failed"]);
    world.borrow_mut().fault = Fault::None;
    run(&mut l, 5_010, 15_000);
    assert_eq!(l.verification(), Verification::Verified);
}

#[test]
fn a_stream_of_commands_does_not_flicker() {
    let (world, mut l) = setup();
    let mut dark = 0;
    for t in (0..5_000).step_by(10) {
        if t % 250 == 0 {
            let level = Int(50 + (t / 250) as i64);
            let _ = call(&mut l, "set_light", &[("brightness", level)], at(t));
        }
        let before = world.borrow().led;
        l.poll(t, &mut String::new());
        dark += u32::from(before != Rgb::OFF && world.borrow().led == Rgb::OFF);
    }
    assert!(dark <= 5, "at most one check a second, not {dark}");
}

#[test]
fn a_level_that_rounds_to_dark_is_not_verified() {
    let (_, mut l) = setup();
    set(&mut l, &[("brightness", Int(100))], 0);
    run(&mut l, 0, 3_000);
    set(&mut l, &[("brightness", Number(0.1))], 3_010);
    run(&mut l, 3_010, 6_000);
    assert!(l.state().value.on);
    assert_eq!(l.output(), Rgb::OFF);
    assert_eq!(l.verification(), Verification::Unverified);
}

#[test]
fn a_failed_command_during_a_blink_does_not_leave_the_check_waiting() {
    let (world, mut l) = setup();
    set(&mut l, &[("brightness", Int(100))], 0);
    run(&mut l, 0, 3_000);
    let args = [("rate_hz", Number(0.2)), ("count", Int(20))];
    call(&mut l, "blink", &args, at(3_010)).unwrap();
    run(&mut l, 3_010, 6_500);
    assert_ne!(l.output(), Rgb::OFF);
    world.borrow_mut().fault = Fault::DriverError;
    call(&mut l, "off", &[], at(6_510)).unwrap_err();
    world.borrow_mut().fault = Fault::None;
    run(&mut l, 6_510, 15_000);
    assert_eq!(l.verification(), Verification::Verified);
}

#[test]
fn a_partial_drop_does_not_verify_off() {
    let (world, mut l) = setup();
    set(&mut l, &[("brightness", Int(100))], 0);
    run(&mut l, 0, 3_000);
    world.borrow_mut().fault = Fault::DeadGreen;
    call(&mut l, "off", &[], at(3_010)).unwrap();
    run(&mut l, 3_010, 6_000);
    assert_eq!(l.verification(), Verification::Unverified);
}

#[test]
fn a_power_cut_ends_a_temporary_setting() {
    let (world, mut l) = setup();
    set(&mut l, &[("brightness", Int(40))], 0);
    set(
        &mut l,
        &[("brightness", Int(100)), ("for_min", Int(1))],
        3_000,
    );
    run(&mut l, 3_000, 6_000);
    world.borrow_mut().powered = false;
    assert_eq!(run(&mut l, 6_010, 90_000), ["external_change"]);
    assert!(!l.state().value.on);
}

#[test]
fn a_check_reports_its_age_and_what_it_expected() {
    let (world, mut l) = setup();
    world.borrow_mut().fault = Fault::Unplugged;
    let white = [
        ("brightness", Int(100)),
        ("hue", Int(0)),
        ("saturation", Int(0)),
    ];
    set(&mut l, &white, 0);
    run(&mut l, 0, 10_000);
    let (_, s) = call(&mut l, "read_state", &[], at(10_000)).unwrap();
    assert_eq!(s["verification"], "mismatch");
    assert!(
        (8..=9).contains(&s["checked_age_s"].as_u64().unwrap()),
        "{s}"
    );
    let expected = s["expected_lux"].as_f64().unwrap();
    assert!((expected - 440.0).abs() < 15.0, "{s}");
}

#[test]
fn a_later_write_failure_does_not_change_a_blinks_outcome() {
    for dies in (3_000..9_000).step_by(20) {
        let (world, mut l) = setup();
        set(&mut l, &[("brightness", Int(100))], 0);
        world.borrow_mut().ambient_lux = 800.0;
        let args = [("rate_hz", Int(3)), ("count", Int(1))];
        call(&mut l, "blink", &args, at(1_500)).unwrap();
        run(&mut l, 1_500, 5_000);
        // It gets dark outside, so the light checks whether it is still lit.
        world.borrow_mut().ambient_lux = 0.0;
        run(&mut l, 5_010, 2_010 + dies);
        world.borrow_mut().fault = Fault::DriverError;
        run(&mut l, 2_020 + dies, 13_000);
        let (_, s) = call(&mut l, "read_state", &[], at(13_000)).unwrap();
        assert_eq!(s["outcome"], "applied", "driver died at {}", 2_010 + dies);
    }
}

/// Random commands and faults, at any time except while the LED is off for a
/// measurement. Every new verdict is compared with what the lamp gives off.
#[test]
fn every_verdict_is_true() {
    let mut seed = 0x2545_f491_4f6c_dd1d_u64;
    let mut rnd = |n: u64| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed % n
    };
    let (mut on, mut off, mut mismatched) = (0, 0, 0);
    for case in 0..120 {
        let (world, mut l) = setup();
        let mut t = 0;
        let mut log = vec![];
        for _ in 0..40 {
            let pending = matches!(l.verification(), Verification::Pending { .. });
            let measuring = pending && l.output() == Rgb::OFF;
            let what = rnd(18);
            log.push((t, what));
            let b = ("brightness", Int(rnd(101) as i64));
            let _ = match what {
                0..=8 if measuring => continue_measuring(&mut l, &mut t),
                0 => {
                    let mut w = world.borrow_mut();
                    w.powered = !w.powered;
                    None
                }
                1..=6 => {
                    world.borrow_mut().fault = [
                        Fault::Unplugged,
                        Fault::DeadGreen,
                        Fault::SensorDead,
                        Fault::DriverError,
                        Fault::None,
                        Fault::None,
                    ][what as usize - 1];
                    None
                }
                7 => {
                    let mut w = world.borrow_mut();
                    w.stuck = !w.stuck;
                    if !w.stuck {
                        w.led = l.output();
                    }
                    None
                }
                8 => {
                    world.borrow_mut().ambient_lux = rnd(1_000) as f64;
                    None
                }
                9..=11 => call(&mut l, "set_light", &[b], at(t)).ok(),
                12 => call(&mut l, "set_light", &[b, ("for_min", Int(1))], at(t)).ok(),
                13 => {
                    let fade = ("fade_ms", Int(rnd(4_000) as i64));
                    call(&mut l, "set_light", &[b, fade], at(t)).ok()
                }
                14 => {
                    let args = [("rate_hz", Int(1 + rnd(3) as i64)), ("count", Int(2))];
                    call(&mut l, "blink", &args, at(t)).ok()
                }
                _ => call(&mut l, "off", &[], at(t)).ok(),
            };
            // Sometimes the next thing happens at once, sometimes later.
            let wait = [0, 5, 15, 40, 100, 400, 7_000][rnd(7) as usize];
            for _ in 0..wait {
                let before = l.verification();
                let _ = l.poll(t, &mut String::new());
                t += 10;
                let now = l.verification();
                if now == before {
                    continue;
                }
                let w = world.borrow();
                let real = w.gain_lux * w.emitted().luminance();
                let want = w.gain_lux * l.state().value.rgb().luminance();
                let noise = 0.04 * (w.ambient_lux + real.max(want)) + 5.0;
                let info = format!("case {case} at {t}: want {want}, really {real}: {log:?}");
                match now {
                    Verification::Verified => {
                        *(if want > 0.0 { &mut on } else { &mut off }) += 1;
                        assert!(
                            (real - want).abs() <= (0.25 * want).max(noise) + noise,
                            "{info}"
                        );
                        assert!(want == 0.0 || real > 0.0, "{info}");
                    }
                    Verification::Mismatch { .. } if l.state().source == Source::Commanded => {
                        mismatched += 1;
                        let differs = (real - want).abs() > 0.25 * want - noise;
                        assert!(w.stuck || differs, "{info}");
                    }
                    _ => {}
                }
            }
        }
    }
    assert!(
        on > 100 && off > 30 && mismatched > 100,
        "{on} {off} {mismatched}"
    );
}

fn continue_measuring(l: &mut Light, t: &mut u64) -> Option<(Outcome, Value)> {
    let _ = l.poll(*t, &mut String::new());
    *t += 10;
    None
}

#[test]
fn an_effect_on_a_dead_driver_fails() {
    let (world, mut l) = setup();
    world.borrow_mut().fault = Fault::DriverError;
    let args = [("rate_hz", Int(1)), ("count", Int(1))];
    assert_eq!(
        call(&mut l, "blink", &args, at(0)).unwrap_err(),
        CallError::Transmit
    );
}

#[test]
fn boot_state_is_estimated_until_the_led_was_written() {
    let (world, led, sensor) = room();
    let mut l = RgbLight::new(led, sensor);
    assert_eq!(l.state().source, Source::Estimated);
    // The driver dies while calibration has the LED at full white.
    let mut steps = 0;
    l.calibrate(&mut || {
        steps += 1;
        if steps == 2 {
            world.borrow_mut().fault = Fault::DriverError;
        }
    });
    assert_eq!(world.borrow().led, Rgb::WHITE);
    assert_eq!(l.state().source, Source::Estimated);
    world.borrow_mut().fault = Fault::None;
    run(&mut l, 0, 6_000);
    assert_eq!(world.borrow().led, Rgb::OFF);
    assert_eq!(l.state().source, Source::Commanded);
}

/// Random calls and faults. The light may be late or unsure, never wrong.
#[test]
fn random_faults_never_leave_the_light_in_an_unreported_state() {
    let mut seed = 0x2545_f491_4f6c_dd1d_u64;
    let mut rand = move |n: u64| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed % n) as i64
    };
    for case in 0..200 {
        let (world, mut l) = setup();
        let mut now = 0;
        for _ in 0..12 {
            let meta = CallMeta {
                confirmed: true,
                ..at(now)
            };
            let level = ("brightness", Int(rand(101)));
            let _ = match rand(6) {
                0 => call(&mut l, "set_light", &[level], meta),
                1 => call(&mut l, "set_light", &[level, ("for_min", Int(1))], meta),
                2 => {
                    let fade = ("fade_ms", Int(rand(4_000)));
                    call(&mut l, "set_light", &[level, fade], meta)
                }
                3 => {
                    let args = [("rate_hz", Int(1 + rand(3))), ("count", Int(1 + rand(4)))];
                    call(&mut l, "blink", &args, meta)
                }
                4 => {
                    let args = [("rate_hz", Int(4 + rand(7))), ("count", Int(1 + rand(9)))];
                    call(&mut l, "strobe", &args, meta)
                }
                _ => call(&mut l, "off", &[], meta),
            };
            world.borrow_mut().fault = match rand(4) {
                0 => Fault::DriverError,
                1 => Fault::SensorDead,
                _ => Fault::None,
            };
            world.borrow_mut().powered = rand(5) != 0;
            world.borrow_mut().ambient_lux = 20.0 + rand(100) as f64;
            let until = now + 10 + rand(6_000) as u64;
            while now < until {
                l.poll(now, &mut String::new());
                if l.verification() == Verification::Verified {
                    assert_eq!(l.output(), l.state().value.rgb(), "case {case} at {now}");
                }
                now += 10;
            }
        }
        world.borrow_mut().fault = Fault::None;
        world.borrow_mut().powered = true;
        // Past any effect, lease and retry.
        run(&mut l, now, now + 90_000);
        assert_eq!(
            world.borrow().emitted(),
            l.state().value.rgb(),
            "case {case}"
        );
    }
}

#[test]
fn fade_reaches_target_then_verifies() {
    let (world, mut l) = setup();
    call(
        &mut l,
        "set_light",
        &[
            ("brightness", Int(100)),
            ("hue", Int(0)),
            ("fade_ms", Int(1_000)),
        ],
        at(0),
    )
    .unwrap();
    run(&mut l, 0, 500);
    let mid = world.borrow().led.r;
    assert!(mid > 80 && mid < 180, "halfway: {mid}");
    assert_eq!(
        l.verification(),
        Verification::Pending {
            at_ms: 1_000 + SETTLE_MS
        }
    );
    run(&mut l, 510, 1_400);
    assert_eq!(world.borrow().led, Rgb { r: 255, g: 0, b: 0 });
    assert_eq!(l.verification(), Verification::Verified);
}

#[test]
fn dry_run_predicts_without_touching_the_led() {
    let (world, mut l) = setup();
    let writes = world.borrow().writes;
    let meta = CallMeta {
        now_ms: 0,
        dry_run: true,
        ..Default::default()
    };
    let (_, s) = call(
        &mut l,
        "set_light",
        &[("brightness", Int(50)), ("hue", Int(120))],
        meta,
    )
    .unwrap();
    let p = &s["preview"];
    assert_eq!(p["admitted"], true);
    assert_eq!(p["would_set"]["rgb"], serde_json::json!([0, 128, 0]));
    assert!(p["would_set"]["expected_lux"].as_f64().unwrap() > 40.0);
    assert_eq!(world.borrow().writes, writes);
    assert_eq!(
        call(
            &mut l,
            "blink",
            &[("rate_hz", Int(1)), ("count", Int(1))],
            meta
        )
        .unwrap_err(),
        CallError::DryRunUnsupported
    );
}

#[test]
fn driver_failure_is_reported_and_state_kept() {
    let (world, mut l) = setup();
    world.borrow_mut().fault = Fault::DriverError;
    assert_eq!(
        call(&mut l, "set_light", &[("brightness", Int(70))], at(0)).unwrap_err(),
        CallError::Transmit
    );
    assert!(!l.state().value.on);
}

#[test]
fn off_cancels_effects_and_temporary_settings() {
    let (world, mut l) = setup();
    call(
        &mut l,
        "set_light",
        &[("brightness", Int(100)), ("for_min", Int(5))],
        at(0),
    )
    .unwrap();
    call(
        &mut l,
        "blink",
        &[("rate_hz", Int(1)), ("count", Int(10))],
        at(500),
    )
    .unwrap();
    call(&mut l, "off", &[], at(700)).unwrap();
    let events = run(&mut l, 700, 6 * 60_000);
    assert!(
        !events.contains(&"lease_expired") && !events.contains(&"effect_done"),
        "{events:?}"
    );
    assert_eq!(world.borrow().led, Rgb::OFF);
    let _ = Str("unused");
}

#[test]
fn rate_limit_on_rapid_set_light() {
    let (_, mut l) = setup();
    call(&mut l, "set_light", &[("brightness", Int(10))], at(0)).unwrap();
    assert_eq!(
        call(&mut l, "set_light", &[("brightness", Int(20))], at(50)).unwrap_err(),
        CallError::Policy(Decision::Deferred { retry_after_ms: 50 })
    );
}
