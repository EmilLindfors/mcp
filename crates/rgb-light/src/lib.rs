//! # rgb-light
//!
//! A dimmable RGB light as an MCP device, with a light sensor beside it for
//! read-back. It's the test device for the parts of the device extension
//! the heat pump couldn't exercise:
//!
//! - **Verification.** After a change settles, the light goes off for a moment
//!   and measures how much darker it gets. The result moves from `pending` to
//!   `verified`, `mismatch` (dead channel, unplugged strip) or `unverified` (too
//!   dim to tell). Switching off is checked by the drop it causes.
//! - **External changes.** While idle the device keeps checking. If the room
//!   goes dark while the light should be on (a wall switch, a power cut), it
//!   goes off for a moment to rule out that only the daylight faded. If the
//!   reading doesn't drop, the reported state switches from *commanded* to
//!   *measured*, and the light stays off when the power returns.
//! - **A hazardous tool.** `strobe` (3.5–10 Hz) can trigger photosensitive
//!   seizures, so every call needs human confirmation. `blink` (≤ 3 Hz) doesn't.
//!   Splitting by tool keeps the safety class static.
//! - **Dry-run**, **leases** (`for_min` restores the previous state on the
//!   device), **conflicting arguments** (hue *or* colour temperature) and
//!   **fades**.
//!
//! Everything is sans-IO: the device owns an [`Led`] and a [`LightSensor`]
//! and is driven by [`mcp_device::Device::call`] and `poll`. With the `sim`
//! feature, [`sim`] provides a simulated LED and sensor sharing one room.
#![cfg_attr(not(feature = "sim"), no_std)]
#![forbid(unsafe_code)]

pub mod color;
mod flash;
#[cfg(feature = "sim")]
pub mod sim;

use core::fmt::{self, Write};

pub use color::Rgb;
use flash::Flashes;
use mcp_device::desc::{Field, LeaseSpec, Param, ParamKind, SafetyClass, Tool, find};
use mcp_device::device::{CallError, CallMeta, Device};
use mcp_device::guard::{Decision, Guard, REVERT_RETRY_MS, Request};
use mcp_device::units::{DEGREE, HERTZ, KELVIN, MILLISECOND, MINUTE, PERCENT, SECOND};
use mcp_device::validate::{ArgValue, Args, Reject, validate};
use mcp_device::{Observed, Outcome, Source, json};

/// The LED driver failed; nothing changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DriverError;

/// An RGB output (PWM channels, a WS2812 pixel, a strip).
pub trait Led {
    /// Drive the given colour.
    fn write(&mut self, rgb: Rgb) -> Result<(), DriverError>;
}

/// A light sensor near the LED (photoresistor, BH1750, …).
pub trait LightSensor {
    /// Current illuminance in lux, or `None` if the sensor didn't answer.
    fn read_lux(&mut self) -> Option<f64>;
}

/// Colour of the light.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Color {
    /// Hue in degrees and saturation `0..=1`.
    Hue {
        /// Hue, 0–360°.
        hue: f64,
        /// Saturation, 0–1.
        saturation: f64,
    },
    /// White at a colour temperature.
    Kelvin(u16),
}

/// What the light is set to.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LightState {
    /// On or off.
    pub on: bool,
    /// Brightness, 0–100 %.
    pub brightness: f64,
    /// Colour.
    pub color: Color,
}

impl LightState {
    /// Off, warm white at full brightness when turned on.
    pub const OFF: LightState = LightState {
        on: false,
        brightness: 100.0,
        color: Color::Kelvin(2700),
    };

    /// The LED output this state corresponds to.
    pub fn rgb(&self) -> Rgb {
        if !self.on {
            return Rgb::OFF;
        }
        let base = match self.color {
            Color::Hue { hue, saturation } => color::hsv(hue, saturation, 1.0),
            Color::Kelvin(k) => color::kelvin(k),
        };
        base.scale(self.brightness / 100.0)
    }
}

/// Result of comparing the sensor with the expected output.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Verification {
    /// Nothing to compare: no sensor, no calibration, or a change too small
    /// to measure.
    Unverified,
    /// Waiting for the output to settle before reading.
    Pending {
        /// When to read.
        at_ms: u64,
    },
    /// The reading matched.
    Verified,
    /// The reading did not match.
    Mismatch {
        /// Expected illuminance.
        expected_lux: f64,
        /// Measured illuminance.
        measured_lux: f64,
    },
}

impl Verification {
    fn as_str(&self) -> &'static str {
        match self {
            Verification::Unverified => "unverified",
            Verification::Pending { .. } => "pending",
            Verification::Verified => "verified",
            Verification::Mismatch { .. } => "mismatch",
        }
    }
}

/// Sensor calibration: ambient light and the sensor's response to full white.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Calibration {
    /// Illuminance with the LED off.
    pub ambient_lux: f64,
    /// Extra illuminance the LED adds at full white.
    pub gain_lux: f64,
}

impl Calibration {
    /// Expected reading for an output colour.
    pub fn expected(&self, rgb: Rgb) -> f64 {
        self.ambient_lux + self.led(rgb)
    }

    /// Light that the LED should add for an output colour.
    fn led(&self, rgb: Rgb) -> f64 {
        self.gain_lux * rgb.luminance()
    }
}

/// How closely a reading has to agree with what the LED should add.
#[derive(Debug, Clone, Copy)]
struct Margin {
    /// Largest difference that still counts as a match.
    matching: f64,
    /// Smallest difference that can't be mistaken for a match.
    distinct: f64,
}

impl Margin {
    fn new(target: f64, lux: f64) -> Self {
        let noise = (0.04 * lux).max(5.0);
        let matching = (0.25 * target).max(noise);
        Margin {
            matching,
            distinct: matching + noise,
        }
    }
}

/// The LED was switched off at once, rather than faded. This is the only
/// evidence the light accepts: two readings so close together that the
/// difference comes from the LED and not from daylight.
#[derive(Debug, Clone, Copy)]
struct SwitchedOff {
    from: Rgb,
    lit_lux: f64,
    at_ms: u64,
}

/// Time for the LED and sensor to settle before verifying (a BH1750 in
/// high-resolution mode integrates for about 120 ms).
pub const SETTLE_MS: u64 = 200;
/// Shortest time between two checks that switch the light off for a moment.
const PROBE_INTERVAL_MS: u64 = 1_000;
/// Longest time between the two readings of a check.
const MAX_GAP_MS: u64 = 500;
/// How often the idle light checks for external changes.
pub const MONITOR_MS: u64 = 1_000;

#[derive(Debug, Clone, Copy, PartialEq)]
struct Fade {
    from: Rgb,
    to: Rgb,
    start_ms: u64,
    dur_ms: u64,
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct Effect {
    name: &'static str,
    color: Rgb,
    half_period_ms: u64,
    toggles_left: u32,
    next_ms: u64,
    lit: bool,
}

/// The LED is off for a moment, to measure what it adds.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Probe {
    at_ms: u64,
    /// Checks a command, rather than looking for a power cut.
    commanded: bool,
}

const SET_LIGHT_PARAMS: &[Param] = &[
    Param {
        name: "brightness",
        description: "Brightness; 0 turns the light off",
        kind: ParamKind::Number {
            min: 0.0,
            max: 100.0,
            unit: PERCENT,
        },
        required: true,
    },
    Param {
        name: "hue",
        description: "Colour hue (0 red, 120 green, 240 blue). Don't combine with kelvin",
        kind: ParamKind::Number {
            min: 0.0,
            max: 360.0,
            unit: DEGREE,
        },
        required: false,
    },
    Param {
        name: "saturation",
        description: "Colour saturation (default 100); only with hue",
        kind: ParamKind::Number {
            min: 0.0,
            max: 100.0,
            unit: PERCENT,
        },
        required: false,
    },
    Param {
        name: "kelvin",
        description: "White colour temperature. Don't combine with hue",
        kind: ParamKind::Integer {
            min: 2200,
            max: 6500,
            unit: Some(KELVIN),
        },
        required: false,
    },
    Param {
        name: "fade_ms",
        description: "Transition time (default 0)",
        kind: ParamKind::Integer {
            min: 0,
            max: 10_000,
            unit: Some(MILLISECOND),
        },
        required: false,
    },
    Param {
        name: "for_min",
        description: "Only for this long, then restore the previous setting",
        kind: ParamKind::Integer {
            min: 1,
            max: 240,
            unit: Some(MINUTE),
        },
        required: false,
    },
];

const STATE_FIELDS: &[Field] = &[
    Field {
        name: "on",
        description: "Whether the light is on",
        kind: ParamKind::Bool,
    },
    Field {
        name: "brightness",
        description: "Brightness",
        kind: ParamKind::Number {
            min: 0.0,
            max: 100.0,
            unit: PERCENT,
        },
    },
    Field {
        name: "source",
        description: "Whether on/brightness are what was commanded, what the sensor measured, or only assumed at start",
        kind: ParamKind::Enum(&["commanded", "measured", "estimated"]),
    },
    Field {
        name: "verification",
        description: "Sensor check of the current setting",
        kind: ParamKind::Enum(&["unverified", "pending", "verified", "mismatch"]),
    },
    Field {
        name: "age_s",
        description: "Seconds since the state was set or measured",
        kind: ParamKind::Integer {
            min: 0,
            max: i64::MAX,
            unit: Some(SECOND),
        },
    },
    Field {
        name: "lease_s",
        description: "Seconds until the previous setting is restored, or restoring is tried again after a failure (0 if none)",
        kind: ParamKind::Integer {
            min: 0,
            max: i64::MAX,
            unit: Some(SECOND),
        },
    },
];

/// `set_light`.
pub const SET_LIGHT: Tool = Tool {
    name: "set_light",
    title: "Set the light",
    description: "Set brightness and colour, either as a hue or as a white colour temperature. \
                  The device checks the result with a light sensor shortly after; read_state \
                  shows whether it was verified. Use for_min for a temporary change.",
    params: SET_LIGHT_PARAMS,
    output: STATE_FIELDS,
    safety: SafetyClass::Adjust,
    idempotent: true,
    dry_run: true,
    lease: Some(LeaseSpec {
        max_ms: 240 * 60_000,
        default_ms: None,
        required: false,
    }),
    min_interval_ms: 100,
};

/// `blink`: up to 3 flashes per second.
pub const BLINK: Tool = Tool {
    name: "blink",
    title: "Blink the light",
    description: "Blink the current colour (white if off) a number of times, at up to 3 Hz, then return to the current setting.",
    params: &[
        Param {
            name: "rate_hz",
            description: "Flashes per second",
            kind: ParamKind::Number {
                min: 0.2,
                max: 3.0,
                unit: HERTZ,
            },
            required: true,
        },
        Param {
            name: "count",
            description: "Number of flashes",
            kind: ParamKind::Integer {
                min: 1,
                max: 20,
                unit: None,
            },
            required: true,
        },
    ],
    output: STATE_FIELDS,
    safety: SafetyClass::Adjust,
    idempotent: false,
    dry_run: false,
    lease: None,
    min_interval_ms: 0,
};

/// `strobe`: more than 3 flashes per second. Hazardous.
pub const STROBE: Tool = Tool {
    name: "strobe",
    title: "Strobe the light",
    description: "Flash faster than 3 Hz. Fast flashing can trigger seizures in people with \
                  photosensitive epilepsy, so a person must confirm every call.",
    params: &[
        Param {
            name: "rate_hz",
            description: "Flashes per second",
            kind: ParamKind::Number {
                min: 3.5,
                max: 10.0,
                unit: HERTZ,
            },
            required: true,
        },
        Param {
            name: "count",
            description: "Number of flashes",
            kind: ParamKind::Integer {
                min: 1,
                max: 50,
                unit: None,
            },
            required: true,
        },
    ],
    output: STATE_FIELDS,
    safety: SafetyClass::Hazardous,
    idempotent: false,
    dry_run: false,
    lease: None,
    min_interval_ms: 10_000,
};

/// `off`: always allowed.
pub const OFF: Tool = Tool {
    name: "off",
    title: "Turn the light off",
    description: "Turn the light off and stop any effect or temporary setting.",
    params: &[],
    output: STATE_FIELDS,
    safety: SafetyClass::Adjust,
    idempotent: true,
    dry_run: false,
    lease: None,
    min_interval_ms: 0,
};

/// `read_state`.
pub const READ_STATE: Tool = Tool {
    output: STATE_FIELDS,
    ..Tool::observe(
        "read_state",
        "Read the light",
        "Current setting, whether the light sensor confirmed it, the latest sensor reading, \
         and whether the state was commanded or measured (e.g. after a wall switch).",
    )
};

/// All tools, in stable order.
pub const TOOLS: &[Tool] = &[SET_LIGHT, BLINK, STROBE, OFF, READ_STATE];

/// The light device.
pub struct RgbLight<L, S> {
    led: L,
    sensor: S,
    guard: Guard<8, 2>,
    state: Observed<LightState>,
    output: Rgb,
    last_outcome: Outcome,
    verification: Verification,
    measured: Option<Observed<f64>>,
    /// Time of the reading behind `verified` or `mismatch`.
    checked_ms: u64,
    /// That reading, to notice when the light no longer agrees with it.
    checked_lux: f64,
    /// When the output last changed.
    changed_ms: u64,
    switched_off: Option<SwitchedOff>,
    flashes: Flashes,
    last_probe_ms: Option<u64>,
    /// Light the LED was last measured to add. It only decides when to look
    /// again, and is never evidence.
    shining_lux: Option<f64>,
    /// The last command was a setting, so a reading can still decide
    /// `last_outcome`. A reading says nothing about an effect or a refusal.
    outcome_open: bool,
    cal: Option<Calibration>,
    fade: Option<Fade>,
    effect: Option<Effect>,
    restore: Option<LightState>,
    dark_reads: u8,
    probe: Option<Probe>,
    next_check_ms: u64,
    /// When to retry if the LED doesn't show `state` (see `settle`).
    next_write_ms: u64,
}

impl<L: Led, S: LightSensor> RgbLight<L, S> {
    /// A light assumed off, uncalibrated.
    pub fn new(led: L, sensor: S) -> Self {
        RgbLight {
            led,
            sensor,
            guard: Guard::new(),
            state: Observed {
                value: LightState::OFF,
                at_ms: 0,
                source: Source::Estimated,
            },
            output: Rgb::OFF,
            last_outcome: Outcome::Applied,
            verification: Verification::Unverified,
            measured: None,
            checked_ms: 0,
            checked_lux: 0.0,
            changed_ms: 0,
            switched_off: None,
            flashes: Flashes::default(),
            last_probe_ms: None,
            shining_lux: None,
            outcome_open: false,
            cal: None,
            fade: None,
            effect: None,
            restore: None,
            dark_reads: 0,
            probe: None,
            next_check_ms: 0,
            next_write_ms: 0,
        }
    }

    /// Measure ambient light (LED off) and the sensor's response to full
    /// white. `settle` is called after each LED change to wait for the
    /// sensor (no-op in simulation). Returns `None` if the sensor doesn't
    /// answer or barely sees the LED; verification then stays `unverified`.
    pub fn calibrate(&mut self, settle: &mut dyn FnMut()) -> Option<Calibration> {
        if self.verification == Verification::Verified {
            // It was judged with the old calibration.
            self.verification = Verification::Unverified;
        }
        self.probe = None;
        self.switched_off = None;
        self.shining_lux = None;
        self.cal = None;
        let _ = self.drive(Rgb::OFF, 0);
        settle();
        let ambient = self.read_lux();
        let _ = self.drive(Rgb::WHITE, 0);
        settle();
        let white = self.read_lux();
        // If this fails, `poll` finishes the job.
        let _ = self.settle(0);
        settle();
        self.flashes.forget();
        let (ambient, white) = (ambient?, white?);
        let gain = white - ambient;
        self.cal = (gain >= Margin::new(0.0, white).distinct).then_some(Calibration {
            ambient_lux: ambient,
            gain_lux: gain,
        });
        self.cal
    }

    /// The current state.
    pub fn state(&self) -> Observed<LightState> {
        self.state
    }

    /// The current verification status.
    pub fn verification(&self) -> Verification {
        self.verification
    }

    /// The colour currently being driven.
    pub fn output(&self) -> Rgb {
        self.output
    }

    fn drive(&mut self, rgb: Rgb, now: u64) -> Result<(), DriverError> {
        let going_dark = rgb == Rgb::OFF && self.output != Rgb::OFF;
        let lit_lux = if going_dark && self.cal.is_some() {
            self.read_sensor(now)
        } else {
            None
        };
        self.led.write(rgb)?;
        if rgb != self.output {
            self.switched_off = lit_lux.map(|lit_lux| SwitchedOff {
                from: self.output,
                lit_lux,
                at_ms: now,
            });
            self.flashes.record(rgb, now);
            self.changed_ms = now;
            self.output = rgb;
        }
        Ok(())
    }

    /// How long to wait before showing `rgb`, so as not to flash too often.
    fn flash_wait_ms(&self, rgb: Rgb, now: u64) -> u64 {
        if self.flashes.would_flash(rgb) {
            self.flashes.wait_ms(now)
        } else {
            0
        }
    }

    fn probe_wait_ms(&self, now: u64) -> u64 {
        self.last_probe_ms
            .map_or(0, |t| (t + PROBE_INTERVAL_MS).saturating_sub(now))
            .max(self.flashes.wait_ms(now)) // it comes back on afterwards
    }

    /// The guard's decision, unless the light has already flashed too much.
    fn admit(&self, req: &Request<'_>, next: Option<&LightState>) -> Decision {
        let decision = self.guard.admit(req);
        let wait = next.map_or(0, |n| self.flash_wait_ms(n.rgb(), req.now_ms)) as u32;
        match decision {
            Decision::Proceed { .. } if wait > 0 => Decision::Deferred {
                retry_after_ms: wait,
            },
            Decision::Deferred { retry_after_ms } => Decision::Deferred {
                retry_after_ms: retry_after_ms.max(wait),
            },
            other => other,
        }
    }

    fn apply(&mut self, next: LightState, fade_ms: u64, now: u64) -> Outcome {
        let to = next.rgb();
        // Stop whatever is running even if the write fails. `poll` then
        // brings the LED back to the state still being reported.
        self.effect = None;
        self.fade = None;
        self.probe = None;
        let from = self.output;
        // Start a fade by writing its first step, so a dead driver fails the call.
        if self
            .drive(if fade_ms > 0 { from } else { to }, now)
            .is_err()
        {
            self.next_write_ms = now + REVERT_RETRY_MS;
            self.last_outcome = Outcome::Failed;
            self.outcome_open = false;
            if matches!(self.verification, Verification::Pending { .. }) {
                // What it was waiting for has been stopped.
                self.schedule_check(now + SETTLE_MS);
            }
            return Outcome::Failed;
        }
        self.outcome_open = true;
        if fade_ms > 0 {
            self.fade = Some(Fade {
                from,
                to,
                start_ms: now,
                dur_ms: fade_ms,
            });
        }
        self.state = Observed {
            value: next,
            at_ms: now,
            source: Source::Commanded,
        };
        self.schedule_check(now + fade_ms + SETTLE_MS);
        // The device drove its own output; the sensor may upgrade this later.
        self.last_outcome = Outcome::Applied;
        Outcome::Applied
    }

    /// A reading that isn't a number is no answer, and has no form in JSON.
    fn read_lux(&mut self) -> Option<f64> {
        self.sensor.read_lux().filter(|lux| lux.is_finite())
    }

    fn read_sensor(&mut self, now: u64) -> Option<f64> {
        let lux = self.read_lux()?;
        self.measured = Some(Observed {
            value: lux,
            at_ms: now,
            source: Source::Measured,
        });
        Some(lux)
    }

    fn schedule_check(&mut self, at_ms: u64) {
        self.dark_reads = 0;
        if self.state.source == Source::Measured {
            // Someone else changed the light. An effect doesn't undo that.
            return;
        }
        self.shining_lux = None;
        self.verification = match self.cal {
            Some(_) => Verification::Pending { at_ms },
            None => Verification::Unverified,
        };
    }

    /// Finish a check that compared a reading of `lux` with the setting.
    fn conclude(&mut self, verdict: Verification, lux: f64, now: u64) {
        self.verification = verdict;
        self.checked_ms = now;
        self.checked_lux = lux;
        if self.outcome_open {
            self.last_outcome = match verdict {
                Verification::Verified => Outcome::Verified,
                _ => Outcome::Mismatch,
            };
        }
    }

    /// How much darker it got when the LED was switched off just now.
    fn measure_drop(&mut self, now: u64) -> Option<(SwitchedOff, f64)> {
        let before = self.switched_off.take()?;
        let dark_lux = self.read_sensor(now)?;
        if now > before.at_ms + MAX_GAP_MS {
            return None;
        }
        self.set_ambient(dark_lux);
        Some((before, dark_lux))
    }

    fn requested_state(&self, args: &Args<'_>) -> Result<LightState, Reject> {
        let has_hue = args.has("hue");
        if has_hue && args.has("kelvin") {
            return Err(Reject::Conflict("kelvin"));
        }
        if args.has("saturation") && !has_hue {
            return Err(Reject::Conflict("saturation"));
        }
        let brightness = args.number("brightness").unwrap_or(100.0);
        let color = if has_hue {
            Color::Hue {
                hue: args.number("hue").unwrap_or(0.0),
                saturation: args.number("saturation").unwrap_or(100.0) / 100.0,
            }
        } else if let Some(k) = args.int("kelvin") {
            Color::Kelvin(k as u16)
        } else {
            self.state.value.color
        };
        Ok(LightState {
            on: brightness > 0.0,
            brightness: if brightness > 0.0 {
                brightness
            } else {
                self.state.value.brightness
            },
            color,
        })
    }

    fn start_effect(&mut self, name: &'static str, args: &Args<'_>, now: u64) -> Outcome {
        let rate = args.number("rate_hz").unwrap_or(1.0);
        let count = args.int("count").unwrap_or(1) as u32;
        let color = if self.state.value.on {
            self.state.value.rgb()
        } else {
            Rgb::WHITE
        };
        self.fade = None;
        self.probe = None;
        self.outcome_open = false;
        if self.drive(self.output, now).is_err() {
            self.next_write_ms = now + REVERT_RETRY_MS;
            self.last_outcome = Outcome::Failed;
            return Outcome::Failed;
        }
        let half_period_ms = ((500.0 / rate) as u64).max(1);
        self.effect = Some(Effect {
            name,
            color,
            half_period_ms,
            toggles_left: count * 2,
            next_ms: now,
            lit: self.output != Rgb::OFF,
        });
        // The sensor can check the setting again once the effect is done.
        self.schedule_check(now + half_period_ms * u64::from(count) * 2 + SETTLE_MS);
        self.last_outcome = Outcome::Applied;
        Outcome::Applied
    }

    // Required fields of STATE_FIELDS always describe the current state,
    // including when the rest of the response is a prediction.
    fn begin_state(&self, now_ms: u64, w: &mut dyn Write) -> fmt::Result {
        write!(
            w,
            "{{\"on\":{},\"brightness\":{},\"source\":\"{}\",\"verification\":\"{}\",\"age_s\":{},\"lease_s\":{}",
            self.state.value.on,
            self.state.value.brightness,
            self.state.source.as_str(),
            self.verification.as_str(),
            self.state.age_ms(now_ms) / 1000,
            self.guard.lease_remaining(&SET_LIGHT, now_ms).unwrap_or(0) / 1000
        )?;
        if matches!(
            self.verification,
            Verification::Verified | Verification::Mismatch { .. }
        ) {
            let age = now_ms.saturating_sub(self.checked_ms) / 1000;
            write!(w, ",\"checked_age_s\":{age}")?;
        }
        Ok(())
    }

    /// Write the `structuredContent` for the current state.
    pub fn write_state(&self, now_ms: u64, w: &mut dyn Write) -> fmt::Result {
        self.begin_state(now_ms, w)?;
        let s = self.state.value;
        match s.color {
            Color::Hue { hue, saturation } => write!(
                w,
                ",\"color\":{{\"hue\":{},\"saturation\":{}}}",
                hue,
                saturation * 100.0
            )?,
            Color::Kelvin(k) => write!(w, ",\"color\":{{\"kelvin\":{k}}}")?,
        }
        let o = self.output;
        write!(
            w,
            ",\"rgb\":[{},{},{}],\"outcome\":\"{}\"",
            o.r,
            o.g,
            o.b,
            self.last_outcome.as_str()
        )?;
        if let Verification::Mismatch {
            expected_lux,
            measured_lux,
        } = self.verification
        {
            write!(
                w,
                ",\"expected_lux\":{expected_lux:.1},\"mismatch_lux\":{measured_lux:.1}"
            )?;
        }
        match self.measured {
            Some(m) => write!(
                w,
                ",\"measured_lux\":{:.1},\"measured_age_s\":{}",
                m.value,
                m.age_ms(now_ms) / 1000
            )?,
            None => w.write_str(",\"measured_lux\":null")?,
        }
        match self.effect {
            Some(e) => write!(w, ",\"effect\":\"{}\"", e.name)?,
            None => w.write_str(",\"effect\":null")?,
        }
        w.write_char('}')
    }

    fn dry_run(
        &self,
        tool: &Tool,
        args: &Args<'_>,
        meta: &CallMeta,
        w: &mut dyn Write,
    ) -> Result<Outcome, CallError> {
        if !tool.dry_run {
            return Err(CallError::DryRunUnsupported);
        }
        let next = self.requested_state(args).map_err(CallError::Invalid)?;
        let lease_ms = args.int("for_min").map(|m| m as u32 * 60_000);
        let req = Request {
            tool,
            now_ms: meta.now_ms,
            idempotency_key: None,
            args_digest: args.digest(),
            lease_ms,
            confirmed: meta.confirmed,
        };
        let decision = self.admit(&req, Some(&next));
        let _ = self.write_preview(&next, decision, meta.now_ms, w);
        Ok(Outcome::Applied)
    }

    fn write_preview(
        &self,
        next: &LightState,
        decision: Decision,
        now_ms: u64,
        mut w: &mut dyn Write,
    ) -> fmt::Result {
        let rgb = next.rgb();
        self.begin_state(now_ms, w)?;
        json::begin_preview(&mut w, decision)?;
        write!(
            w,
            "\"on\":{},\"brightness\":{},\"rgb\":[{},{},{}]",
            next.on, next.brightness, rgb.r, rgb.g, rgb.b
        )?;
        if let Some(c) = self.cal {
            write!(w, ",\"expected_lux\":{:.1}", c.expected(rgb))?;
        }
        w.write_str("}}}")
    }

    /// Check a command. Switching off is checked by the drop it caused, and
    /// anything else by switching off for a moment.
    fn verify(&mut self, now: u64) {
        let settled_ms = self.changed_ms + SETTLE_MS;
        if now < settled_ms {
            self.verification = Verification::Pending { at_ms: settled_ms };
            return;
        }
        self.verification = Verification::Unverified;
        let Some(cal) = self.cal else { return };
        if self.output == Rgb::OFF {
            if self.state.value.on {
                return; // too dim for the LED to show at all
            }
            let Some((before, dark_lux)) = self.measure_drop(now) else {
                return;
            };
            let expected = cal.led(before.from);
            let margin = Margin::new(expected, before.lit_lux.max(dark_lux));
            let drop = before.lit_lux - dark_lux;
            // Without a full drop, the LED may have been dark before, or may
            // still be lit.
            if expected > margin.distinct && (drop - expected).abs() <= margin.matching {
                self.conclude(Verification::Verified, dark_lux, now);
            }
            return;
        }
        let Some(lux) = self.read_sensor(now) else {
            return;
        };
        let target = cal.led(self.output);
        if target <= Margin::new(target, lux).distinct {
            return;
        }
        let wait = self.probe_wait_ms(now);
        if wait > 0 {
            self.verification = Verification::Pending { at_ms: now + wait };
        } else if !self.start_probe(true, now) {
            self.verification = Verification::Pending {
                at_ms: now + REVERT_RETRY_MS,
            };
        }
    }

    fn set_ambient(&mut self, lux: f64) {
        if let Some(cal) = &mut self.cal {
            cal.ambient_lux = lux.max(0.0);
        }
    }

    /// Watch the idle light. A reading here can end `verified` but never cause
    /// it, because daylight can make up for a dead lamp. Only a probe can.
    fn monitor(&mut self, now: u64) {
        let Some(cal) = self.cal else { return };
        let target = cal.led(self.output);
        let lux = self.read_sensor(now);
        let agrees = lux
            .is_some_and(|lux| (lux - self.checked_lux).abs() <= Margin::new(target, lux).matching);
        if self.verification == Verification::Verified && !agrees {
            self.verification = Verification::Unverified;
        }
        let Some(lux) = lux else { return };
        if !self.state.value.on {
            // Track daylight drift while the LED is dark.
            self.set_ambient(0.8 * cal.ambient_lux + 0.2 * lux);
            return;
        }
        let led = self.shining_lux.unwrap_or(target);
        if led <= Margin::new(led, lux).distinct || lux - cal.ambient_lux >= 0.3 * led {
            self.dark_reads = 0;
            return;
        }
        self.dark_reads = self.dark_reads.saturating_add(1);
        if self.dark_reads >= 2 && self.probe_wait_ms(now) == 0 {
            self.dark_reads = 0;
            // Either the light lost power or only the daylight faded. If the
            // driver fails, this tries again later.
            self.start_probe(false, now);
        }
    }

    /// Switch the LED off for a moment. False if the driver failed.
    fn start_probe(&mut self, commanded: bool, now: u64) -> bool {
        if self.drive(Rgb::OFF, now).is_err() {
            return false;
        }
        let at_ms = now + SETTLE_MS;
        self.probe = Some(Probe { at_ms, commanded });
        self.last_probe_ms = Some(now);
        self.verification = Verification::Pending { at_ms };
        true
    }

    fn finish_probe(
        &mut self,
        commanded: bool,
        now: u64,
        w: &mut dyn Write,
    ) -> Option<&'static str> {
        self.probe = None;
        self.verification = Verification::Unverified;
        let mut event = None;
        if let (Some(cal), Some((before, dark_lux))) = (self.cal, self.measure_drop(now)) {
            let lit_lux = before.lit_lux;
            let target = cal.led(before.from);
            let drop = lit_lux - dark_lux;
            let margin = Margin::new(target, lit_lux.max(dark_lux));
            let mismatch = Verification::Mismatch {
                expected_lux: dark_lux + target,
                measured_lux: lit_lux,
            };
            self.shining_lux = Some(drop.max(0.0));
            // The dark reading doesn't describe the light as it is now.
            let dark_reading = self.measured.replace(Observed {
                value: lit_lux,
                at_ms: before.at_ms,
                source: Source::Measured,
            });
            if (drop - target).abs() <= margin.matching {
                self.conclude(Verification::Verified, lit_lux, now);
            } else if !commanded && drop < (margin.distinct - margin.matching).max(0.1 * target) {
                // Someone else turned it off. Report what we measure, not what
                // we sent. The LED stays off when the power returns.
                self.state = Observed {
                    value: LightState {
                        on: false,
                        ..self.state.value
                    },
                    at_ms: now,
                    source: Source::Measured,
                };
                self.measured = dark_reading;
                self.conclude(mismatch, dark_lux, now);
                self.guard.cancel_lease(&SET_LIGHT);
                self.restore = None;
                return self.event("external_change", now, w);
            } else if (drop - target).abs() > margin.distinct {
                self.conclude(mismatch, lit_lux, now);
                event = Some("mismatch");
            }
        }
        if self.settle(now).is_err() {
            // Still off. `poll` tries again, and then checks again.
            self.schedule_check(self.next_write_ms + SETTLE_MS);
            event = Some("write_failed");
        }
        self.event(event?, now, w)
    }

    /// Make the LED show `state` once nothing is animating. A failed write is
    /// owed, and retried until it succeeds or a newer command replaces it.
    fn settle(&mut self, now: u64) -> Result<(), DriverError> {
        if self.drive(self.state.value.rgb(), now).is_err() {
            self.next_write_ms = now + REVERT_RETRY_MS;
            if self.outcome_open {
                self.last_outcome = Outcome::Failed;
            }
            return Err(DriverError);
        }
        if self.state.source == Source::Estimated {
            self.state.source = Source::Commanded;
        }
        Ok(())
    }

    fn event(&self, name: &'static str, now: u64, w: &mut dyn Write) -> Option<&'static str> {
        let _ = write!(w, "{{\"event\":\"{name}\",\"state\":");
        let _ = self.write_state(now, w);
        let _ = w.write_char('}');
        Some(name)
    }
}

impl<L: Led, S: LightSensor> Device for RgbLight<L, S> {
    fn tools(&self) -> &'static [Tool] {
        TOOLS
    }

    fn info(&self) -> (&'static str, &'static str) {
        ("rgb-light", env!("CARGO_PKG_VERSION"))
    }

    fn call<'a>(
        &mut self,
        tool: &str,
        args: &mut dyn Iterator<Item = (&'a str, ArgValue<'a>)>,
        meta: CallMeta,
        out: &mut dyn Write,
    ) -> Result<Outcome, CallError> {
        let tool = find(TOOLS, tool).ok_or(CallError::UnknownTool)?;
        let args = validate(tool, args).map_err(CallError::Invalid)?;
        let now = meta.now_ms;

        if meta.dry_run {
            return self.dry_run(tool, &args, &meta, out);
        }
        if tool.safety.read_only() {
            let _ = self.write_state(now, out);
            return Ok(Outcome::Applied);
        }

        let requested = if tool.name == SET_LIGHT.name {
            Some(self.requested_state(&args).map_err(CallError::Invalid)?)
        } else {
            None
        };
        let lease_ms = args.int("for_min").map(|m| m as u32 * 60_000);
        let req = Request {
            tool,
            now_ms: now,
            idempotency_key: meta.idempotency_key,
            args_digest: args.digest(),
            lease_ms,
            confirmed: meta.confirmed,
        };
        let decision = self.admit(&req, requested.as_ref());
        match decision {
            Decision::Proceed { .. } => {}
            Decision::Replay(o) => {
                let _ = self.write_state(now, out);
                return Ok(o);
            }
            other => return Err(CallError::Policy(other)),
        }

        let previous = self.state.value;
        let outcome = match tool.name {
            "set_light" => {
                let next = requested.unwrap_or(previous);
                let fade = args.int("fade_ms").unwrap_or(0) as u64;
                let o = self.apply(next, fade, now);
                if o != Outcome::Failed {
                    if lease_ms.is_some() {
                        self.restore.get_or_insert(previous);
                    } else {
                        self.guard.cancel_lease(&SET_LIGHT);
                        self.restore = None;
                    }
                }
                o
            }
            "off" => {
                let o = self.apply(
                    LightState {
                        on: false,
                        ..previous
                    },
                    0,
                    now,
                );
                // If the light is still on, a temporary setting must still end.
                if o != Outcome::Failed {
                    self.guard.cancel_lease(&SET_LIGHT);
                    self.restore = None;
                }
                o
            }
            name => self.start_effect(
                if name == STROBE.name {
                    "strobe"
                } else {
                    "blink"
                },
                &args,
                now,
            ),
        };
        self.guard.record(&req, decision, outcome);
        if outcome == Outcome::Failed {
            return Err(CallError::Transmit);
        }
        let _ = self.write_state(now, out);
        Ok(outcome)
    }

    fn poll(&mut self, now: u64, w: &mut dyn Write) -> Option<&'static str> {
        let back = self.restore.unwrap_or(LightState::OFF);
        if self.flash_wait_ms(back.rgb(), now) == 0
            && self.guard.take_expired(now) == Some(SET_LIGHT.id())
        {
            if self.apply(back, 0, now) == Outcome::Failed {
                self.guard.retry_expired(&SET_LIGHT, now);
                return self.event("restore_failed", now, w);
            }
            self.restore = None;
            return self.event("lease_expired", now, w);
        }
        if let Some(mut e) = self.effect {
            let next = if e.lit { Rgb::OFF } else { e.color };
            let too_fast = e.name != STROBE.name && self.flash_wait_ms(next, now) > 0;
            if now >= e.next_ms && !too_fast {
                e.lit = !e.lit;
                let lost = self
                    .drive(if e.lit { e.color } else { Rgb::OFF }, now)
                    .is_err();
                e.toggles_left -= 1;
                // From now, so that a late poll isn't followed by a burst.
                e.next_ms = now + e.half_period_ms;
                if lost || e.toggles_left == 0 {
                    self.effect = None;
                    let settled = self.settle(now).is_ok();
                    if lost || !settled {
                        self.last_outcome = Outcome::Failed;
                    }
                    self.schedule_check(now + SETTLE_MS);
                    let name = if settled && !lost {
                        "effect_done"
                    } else {
                        "write_failed"
                    };
                    return self.event(name, now, w);
                }
                self.effect = Some(e);
            }
            return None;
        }
        if let Some(f) = self.fade {
            let t = (now.saturating_sub(f.start_ms)) as f64 / f.dur_ms as f64;
            if t < 1.0 {
                let _ = self.drive(f.from.lerp(f.to, t), now);
                return None;
            }
            self.fade = None;
            return match self.settle(now) {
                Ok(()) => None,
                Err(DriverError) => self.event("write_failed", now, w),
            };
        }
        if let Some(p) = self.probe {
            if now < p.at_ms {
                return None;
            }
            return self.finish_probe(p.commanded, now, w);
        }
        let owed = self.output != self.state.value.rgb();
        if owed && now >= self.next_write_ms {
            if self.settle(now).is_err() {
                return self.event("write_failed", now, w);
            }
            if self.outcome_open {
                self.last_outcome = Outcome::Applied;
            }
            return self.event("write_recovered", now, w);
        }
        if owed {
            // The LED doesn't show the reported state, so there is nothing to check.
            return None;
        }
        if let Verification::Pending { at_ms } = self.verification {
            if now >= at_ms {
                self.next_check_ms = now + MONITOR_MS;
                self.verify(now);
            }
            return None;
        }
        if now >= self.next_check_ms {
            self.next_check_ms = now + MONITOR_MS;
            self.monitor(now);
        }
        None
    }
}
