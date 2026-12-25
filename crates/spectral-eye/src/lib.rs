//! An eye for agents, as an MCP device: a spectral sensor (AS7343) with its own
//! white lamp.
//!
//! It always follows the light in the room. When asked, it flashes its lamp and
//! compares: whatever the lamp adds comes back from something in front of it. That
//! gives the colour of an object in any light. It also shows whether the eye works
//! at all, so that a covered or broken eye isn't mistaken for a dark room.
//!
//! The eye never waits. [`Device::poll`] takes one measurement after the other, and
//! `read_state` has the result. When the light in the room changes, it says so itself
//! with an event.
#![cfg_attr(not(feature = "sim"), no_std)]
#![forbid(unsafe_code)]

mod color;
mod sensor;
#[cfg(feature = "sim")]
pub mod sim;

use core::fmt::{self, Write};

use mcp_device::desc::{Event, Field, Param, ParamKind, SafetyClass, Tool, find};
use mcp_device::device::{CallError, CallMeta, Device};
use mcp_device::guard::{Decision, Guard, Request};
use mcp_device::outcome::Outcome;
use mcp_device::units;
use mcp_device::validate::{ArgValue, Args, Reject, validate};

use color::SEEN;
pub use sensor::{FULL_SCALE, Flicker, Frame, Gain, NoAnswer, Sensor, Shot, WAVELENGTHS};

/// Time from one look at the room to the next.
const EVERY_MS: u64 = 1000;
/// A reading older than this says nothing about now.
const FRESH_MS: u64 = 10_000;
/// The sensor needs 150 ms.
const TIMEOUT_MS: u64 = 1000;
/// Below three flashes a second, the usual limit against seizures.
const FLASH_MS: u64 = 400;
/// Usual time for a look, which can take a few tries to find the gain.
const LOOK_MS: u64 = 1500;
const MAX_TRIES: u8 = 8;

/// The light has to stay different for this long, which takes three readings.
/// Anything shorter may be someone who walks past.
const LASTING_MS: u64 = 1500;
/// Shortest time between two events. Each may wake an agent.
const QUIET_MS: u64 = 10_000;
/// So many times brighter or darker is a change. A cloud makes less of a difference
/// than a lamp in the evening.
const CHANGE: f32 = 3.0;
/// The same for the infrared. The kinds of light are further apart than that.
const INFRARED_CHANGE: f32 = 1.5;
/// Below this, the kind of light isn't certain enough to be a change.
const KIND_LUX: f32 = 5.0;

/// Counts of all channels in [`SEEN`] together that noise alone doesn't reach.
const NOISE: f32 = 150.0;
/// Of the light from the housing. Its lamp gets weaker when it's warm.
const HOUSING_VARIES: f32 = 0.15;
/// Of white. Anything darker is taken for nothing.
const DARKEST: f32 = 0.02;
/// Of white. If something that bright could be missed, it isn't called nothing.
const MISSED: f32 = 0.1;

const POINTS: [&str; 2] = ["empty", "white"];

/// The tools, in stable order.
pub const TOOLS: &[Tool] = &[
    Tool {
        output: STATE,
        ..Tool::observe(
            "read_state",
            "See the light in the room",
            "The light that reaches the eye, and the latest `look` at what is in front of it. `flicker_hz` is 0 for steady light. 100 or 120 means a lamp on mains power. In `look`: `status` is none before the first look, and after a calibration. `seen` is object, nothing (or something black or too far away) or unknown, with a hint why. `color` is how it would look in daylight, next to the white paper of the calibration. The hue is reliable, but something closer than that paper looks brighter and something farther away darker. `reflectance` is in percent of the paper, by wavelength in nm. `self_check` is passed if the eye saw its own lamp, so it works. failed means that the lamp or the sensor is broken. With inconclusive, its lamp made no difference that it could see, so an eye that shows a dark room may be broken",
        )
    },
    Tool {
        output: STATE,
        ..Tool::observe(
            "look",
            "Look at what is in front",
            "Find out what is in front of the eye and its colour, whatever the light in the room. The eye flashes its own lamp for a moment. Then read the state until `look.status` isn't looking any more. Sees one spot, not a picture, best within a few centimetres",
        )
    },
    Tool {
        params: &[Param {
            name: "point",
            description: "empty first, with nothing within half a metre in front of the eye. It erases white. Then white, with white paper where objects will be",
            kind: ParamKind::Enum(&POINTS),
            required: true,
        }],
        output: STATE,
        safety: SafetyClass::Hazardous,
        idempotent: false,
        ..Tool::observe(
            "calibrate",
            "Calibrate the eye",
            "Teach the eye what its lamp looks like with nothing in front, and on white paper. Without it, the eye can't tell objects or colours. Afterwards, read the state until `last_calibration.result` isn't running any more",
        )
    },
];

const LUX: Field = Field {
    name: "lux",
    description: "How bright it is at the eye, give or take a quarter. A living room in the evening has about 100, an office 500, shade outdoors 10000",
    kind: ParamKind::Number {
        min: 0.0,
        max: 200_000.0,
        unit: units::LUX,
    },
};

const LIGHT: Field = Field {
    name: "light",
    description: "What the light resembles. dark is too dark to tell. led_or_fluorescent has no infrared, but daylight through some coated windows hasn't either. incandescent has a lot, like a light bulb, a halogen lamp or a fire. mixed is something in between",
    kind: ParamKind::Enum(&[
        "dark",
        "daylight",
        "led_or_fluorescent",
        "incandescent",
        "mixed",
    ]),
};

/// The events that clients can wait for.
pub const EVENTS: &[Event] = &[Event {
    name: "light_changed",
    title: "The light in the room changed",
    description: "Fires when the light that reaches the eye becomes three times brighter or darker, or gets a different kind of source, and stays like that for about two seconds. The next one compares with this one and comes at least 10 seconds later. So a lamp that goes on or off counts, and dusk now and then, but not someone who walks past. Darker can also mean that something is in front of the eye or covers it: `look` tells",
    data: &[
        LUX,
        LIGHT,
        Field {
            name: "previous_lux",
            ..LUX
        },
        Field {
            name: "previous_light",
            ..LIGHT
        },
    ],
}];

const STATE: &[Field] = &[
    LUX,
    LIGHT,
    Field {
        name: "source",
        description: "Always measured",
        kind: ParamKind::Enum(&["measured"]),
    },
    Field {
        name: "age_s",
        description: "Seconds since the light in the room was measured. `look` has its own",
        kind: ParamKind::Number {
            min: 0.0,
            max: 10.0,
            unit: units::SECOND,
        },
    },
    Field {
        name: "verification",
        description: "Always unverified: the eye has no setting to check. See `look.self_check`",
        kind: ParamKind::Enum(&["unverified"]),
    },
];

/// The light in the room.
#[derive(Debug, Clone, Copy)]
struct Room {
    lux: f32,
    /// Compared with green, for light with the same power at each wavelength.
    infrared: f32,
    flicker: Flicker,
    /// Even the lowest gain was too much, so there is more light than this.
    too_bright: bool,
    at_ms: u64,
}

impl Room {
    fn new(frame: &Frame, gain: Gain, now: u64) -> Self {
        let level = |channel: usize| f32::from(frame.counts[channel]);
        Self {
            lux: level(sensor::LUX) / gain.ratio() / sensor::PER_LUX,
            infrared: level(sensor::INFRARED)
                / sensor::INFRARED_RESPONSE
                / level(sensor::GREEN).max(1.0),
            flicker: frame.flicker,
            too_bright: frame.is_saturated(),
            at_ms: now,
        }
    }

    /// Daylight has about 0.6, LEDs and fluorescent lamps at most 0.1, and a light
    /// bulb over 2.4.
    fn light(&self) -> &'static str {
        match self.infrared {
            _ if self.lux < 1.0 => "dark",
            i if i < 0.15 => "led_or_fluorescent",
            i if (0.4..1.4).contains(&i) => "daylight",
            i if i > 1.8 => "incandescent",
            _ => "mixed",
        }
    }

    /// Whether a person would say that the light has changed. Small steps around a
    /// limit don't count, or the eye would report them again and again.
    fn differs(&self, old: &Room) -> bool {
        let times = |a: f32, b: f32| (a / b).max(b / a);
        // Below 1 lux, everything is about as dark.
        times(self.lux + 1.0, old.lux + 1.0) >= CHANGE
            || self.lux.min(old.lux) >= KIND_LUX
                && self.light() != old.light()
                && times(self.infrared + 0.1, old.infrared + 0.1) >= INFRARED_CHANGE
    }
}

/// What clients know about the light.
#[derive(Debug, Clone, Copy)]
struct Told {
    room: Room,
    /// The one before. There is none until the first event.
    previous: Option<Room>,
    /// Since when it has been different.
    different_ms: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Job {
    Look,
    /// Place in [`POINTS`].
    Calibrate(usize),
}

/// Why there is no result.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Problem {
    TooBright,
    Unsteady,
    NoAnswer,
    TooWeak,
}

impl Problem {
    fn name(self) -> &'static str {
        match self {
            Problem::TooBright => "too_bright",
            Problem::Unsteady => "unsteady",
            Problem::NoAnswer => "no_answer",
            Problem::TooWeak => "too_weak",
        }
    }

    fn hint(self) -> &'static str {
        match self {
            Problem::TooBright => "The room is too bright. Shade the eye",
            Problem::Unsteady => "The light in the room changed during the flash. Try again",
            Problem::NoAnswer => "The sensor didn't answer. Check its wires",
            Problem::TooWeak => {
                "Too little of the lamp's light came back. Hold the paper closer, or shade the eye"
            }
        }
    }
}

/// A job under way: without the lamp, with it, and without it again, all at the
/// same gain.
#[derive(Debug, Clone, Copy)]
struct Flashing {
    job: Job,
    gain: Gain,
    before: Option<Frame>,
    lit: Option<Frame>,
    tries: u8,
    since_ms: u64,
}

/// What the lamp adds to each channel in [`SEEN`], for a gain of 64x.
#[derive(Debug, Clone, Copy)]
struct Echo {
    levels: [f32; 7],
    /// A total below this may be noise.
    limit: f32,
    /// One count.
    count: f32,
}

impl Echo {
    fn new(before: &Frame, lit: &Frame, after: &Frame, gain: Gain) -> Result<Self, Problem> {
        let count = 1.0 / gain.ratio();
        let of = |frame: &Frame| SEEN.map(|channel| f32::from(frame.counts[channel]));
        let (before, lit, after) = (of(before), of(lit), of(after));
        let drift = (total(&after) - total(&before)).abs();
        let limit = NOISE + 2.0 * drift;
        let mut levels = [0.0; 7];
        for (i, level) in levels.iter_mut().enumerate() {
            *level = lit[i] - (before[i] + after[i]) / 2.0;
        }
        if total(&levels) <= limit && drift > NOISE {
            return Err(Problem::Unsteady);
        }
        Ok(Self {
            levels: levels.map(|level| level * count),
            limit: limit * count,
            count,
        })
    }

    fn total(&self) -> f32 {
        total(&self.levels)
    }

    fn without(&self, other: &Echo) -> [f32; 7] {
        core::array::from_fn(|i| self.levels[i] - other.levels[i])
    }
}

fn total(levels: &[f32; 7]) -> f32 {
    levels.iter().sum()
}

/// What a look found.
#[derive(Debug, Clone, Copy)]
struct Sight {
    self_check: &'static str,
    seen: &'static str,
    /// The room is so bright that an object may not show.
    drowned: bool,
    /// Compared with the white paper.
    reflectance: Option<[f32; 7]>,
}

#[derive(Debug, Clone, Copy)]
struct Look {
    result: Result<Sight, Problem>,
    at_ms: u64,
}

/// The latest calibration since the start.
#[derive(Debug, Clone, Copy)]
struct Attempt {
    point: usize,
    /// `None` while it's running.
    result: Option<Result<(), Problem>>,
}

/// An eye. It forgets its calibration when it restarts.
pub struct Eye<S> {
    sensor: S,
    /// When the measurement under way was started.
    measuring: Option<u64>,
    flashing: Option<Flashing>,
    flashed_ms: Option<u64>,

    room: Option<Room>,
    room_gain: Gain,
    next_ms: u64,
    told: Option<Told>,

    look: Option<Look>,
    empty: Option<Echo>,
    white: Option<Echo>,
    attempt: Option<Attempt>,
    guard: Guard<4, 0>,
}

impl<S: Sensor> Eye<S> {
    /// Starts with the first [`poll`](Device::poll).
    pub const fn new(sensor: S) -> Self {
        Self {
            sensor,
            measuring: None,
            flashing: None,
            flashed_ms: None,
            room: None,
            room_gain: Gain::MIDDLE,
            next_ms: 0,
            told: None,
            look: None,
            empty: None,
            white: None,
            attempt: None,
            guard: Guard::new(),
        }
    }

    fn begin(&mut self, job: Job, now: u64) {
        // A measurement of the room that is under way isn't part of it.
        self.measuring = None;
        self.flashing = Some(Flashing {
            job,
            gain: self.room_gain,
            before: None,
            lit: None,
            tries: 0,
            since_ms: now,
        });
    }

    /// Start the measurement that comes next.
    fn measure(&mut self, now: u64) -> Option<&'static str> {
        let shot = match &self.flashing {
            Some(f) => Shot {
                lamp: f.before.is_some() && f.lit.is_none(),
                gain: f.gain,
            },
            None if now < self.next_ms => return None,
            None => {
                self.next_ms = now + EVERY_MS;
                Shot {
                    lamp: false,
                    gain: self.room_gain,
                }
            }
        };
        if shot.lamp {
            if self.flashed_ms.is_some_and(|t| now < t + FLASH_MS) {
                return None;
            }
            self.flashed_ms = Some(now);
        }
        match self.sensor.start(shot) {
            Ok(()) => self.measuring = Some(now),
            Err(NoAnswer) => return self.finish(Err(Problem::NoAnswer), now),
        }
        None
    }

    /// Use a measurement.
    fn measured(&mut self, frame: Frame, now: u64) -> Option<&'static str> {
        let Some(f) = &mut self.flashing else {
            let gain = self.room_gain;
            let better = gain.better(&frame);
            if let Some(better) = better {
                (self.room_gain, self.next_ms) = (better, now);
            }
            if frame.is_saturated() && better.is_some() {
                return None;
            }
            let room = Room::new(&frame, gain, now);
            self.room = Some(room);
            return self.notice(room);
        };
        let lit = f.before.is_some() && f.lit.is_none();
        if frame.is_saturated() || lit {
            match f.gain.better(&frame) {
                Some(better) if f.tries < MAX_TRIES => {
                    f.tries += 1;
                    (f.gain, f.before, f.lit) = (better, None, None);
                    return None;
                }
                _ if frame.is_saturated() => return self.finish(Err(Problem::TooBright), now),
                _ => {}
            }
        }
        let (before, lit) = match (f.before, f.lit) {
            (None, _) => {
                f.before = Some(frame);
                return None;
            }
            (_, None) => {
                f.lit = Some(frame);
                return None;
            }
            (Some(before), Some(lit)) => (before, lit),
        };
        let echo = Echo::new(&before, &lit, &frame, f.gain);
        self.finish(echo, now)
    }

    /// Compare a new reading with what clients know.
    fn notice(&mut self, room: Room) -> Option<&'static str> {
        let told = self.told.get_or_insert(Told {
            room,
            previous: None,
            different_ms: None,
        });
        if !room.differs(&told.room) {
            told.different_ms = None;
            return None;
        }
        let since = *told.different_ms.get_or_insert(room.at_ms);
        let quiet = told.previous.is_some() && room.at_ms < told.room.at_ms + QUIET_MS;
        if quiet || room.at_ms < since + LASTING_MS {
            return None;
        }
        self.told = Some(Told {
            room,
            previous: Some(told.room),
            different_ms: None,
        });
        Some("light_changed")
    }

    /// End the job, if there is one.
    fn finish(&mut self, echo: Result<Echo, Problem>, now: u64) -> Option<&'static str> {
        let job = self.flashing.take()?.job;
        self.next_ms = now;
        match job {
            Job::Look => {
                let result = echo.map(|echo| self.judge(&echo));
                self.look = Some(Look { result, at_ms: now });
                Some("look")
            }
            Job::Calibrate(point) => {
                let result = echo.and_then(|echo| self.learn(point, echo));
                self.attempt = Some(Attempt {
                    point,
                    result: Some(result),
                });
                Some("calibration")
            }
        }
    }

    fn learn(&mut self, point: usize, echo: Echo) -> Result<(), Problem> {
        if POINTS[point] == "empty" {
            self.empty = Some(Echo {
                levels: echo.levels.map(|level| level.max(0.0)),
                ..echo
            });
            // An earlier look was compared with the old calibration.
            (self.white, self.look) = (None, None);
            return Ok(());
        }
        let empty = self.empty.as_ref().ok_or(Problem::TooWeak)?;
        let paper = echo.without(empty);
        let enough = total(&paper) > 20.0 * echo.limit.max(empty.limit)
            && total(&paper) > empty.total() / 2.0
            && paper.iter().all(|level| *level > 50.0 * echo.count);
        if !enough {
            return Err(Problem::TooWeak);
        }
        (self.white, self.look) = (Some(echo), None);
        Ok(())
    }

    fn judge(&self, echo: &Echo) -> Sight {
        // The least that its own housing sends back.
        let least = self.empty.map_or(0.0, |empty| empty.total() / 2.0);
        let self_check = if echo.total() > echo.limit.max(least) {
            "passed"
        } else if least > echo.limit {
            "failed"
        } else {
            "inconclusive"
        };
        let paper = self
            .empty
            .zip(self.white)
            .map(|(e, white)| white.without(&e));
        let limit = echo.limit.max(self.empty.map_or(0.0, |empty| empty.limit));
        let mut sight = Sight {
            self_check,
            seen: "unknown",
            drowned: paper.is_some_and(|paper| limit > total(&paper) * MISSED),
            reflectance: None,
        };
        let Some(empty) = self.empty.filter(|_| self_check == "passed") else {
            return sight;
        };
        let object = echo.without(&empty);
        let least = limit
            .max(empty.total() * HOUSING_VARIES)
            .max(paper.map_or(0.0, |paper| total(&paper) * DARKEST));
        if total(&object) <= least {
            if paper.is_some() && !sight.drowned {
                sight.seen = "nothing";
            }
            return sight;
        }
        sight.seen = "object";
        // Less than that would be a guess.
        let clear = total(&object) > 3.0 * limit;
        sight.reflectance = paper
            .filter(|_| clear)
            .map(|paper| core::array::from_fn(|i| object[i].max(0.0) / paper[i]));
        sight
    }

    fn calibrate(
        &mut self,
        tool: &Tool,
        args: &Args<'_>,
        meta: &CallMeta,
        answers: bool,
    ) -> Result<(), CallError> {
        let request = Request {
            tool,
            now_ms: meta.now_ms,
            idempotency_key: meta.idempotency_key,
            args_digest: args.digest(),
            lease_ms: None,
            // Asked for last, below.
            confirmed: true,
        };
        let decision = self.guard.admit(&request);
        match decision {
            Decision::Proceed { .. } if answers => {}
            Decision::Proceed { .. } => return Err(CallError::Transmit),
            // It did something, but there is no state to show.
            Decision::Replay(_) if !answers => return Err(CallError::UnknownDelivery),
            Decision::Replay(_) => return Ok(()),
            other => return Err(CallError::Policy(other)),
        }
        let point = args.variant("point").unwrap_or("");
        let Some(point) = POINTS.iter().position(|name| *name == point) else {
            return Err(CallError::Invalid(Reject::Missing("point")));
        };
        self.busy(meta.now_ms)?;
        if POINTS[point] == "white" && self.empty.is_none() {
            return Err(CallError::Invalid(Reject::Conflict("point")));
        }
        if !meta.confirmed {
            return Err(CallError::Policy(Decision::NeedsConfirmation));
        }
        self.guard.record(&request, decision, Outcome::Applied);
        self.begin(Job::Calibrate(point), meta.now_ms);
        self.attempt = Some(Attempt {
            point,
            result: None,
        });
        Ok(())
    }

    fn busy(&self, now: u64) -> Result<(), CallError> {
        self.flashing.map_or(Ok(()), |f| {
            let retry_after_ms = ready_in_ms(&f, now) as u32;
            Err(CallError::Policy(Decision::Deferred { retry_after_ms }))
        })
    }

    fn write_look(&self, now: u64, w: &mut dyn Write) -> fmt::Result {
        if let Some(f) = self.flashing.filter(|f| f.job == Job::Look) {
            let ready = ready_in_ms(&f, now);
            return write!(
                w,
                ",\"look\":{{\"status\":\"looking\",\"ready_in_ms\":{ready}}}"
            );
        }
        // Always there, since `calibration` is about it.
        let Some(look) = self.look else {
            return w.write_str(",\"look\":{\"status\":\"none\"}");
        };
        let age = now.saturating_sub(look.at_ms) / 1000;
        let sight = match look.result {
            Ok(sight) => sight,
            Err(problem) => {
                return write!(
                    w,
                    ",\"look\":{{\"status\":\"failed\",\"problem\":\"{}\",\"hint\":\"{}\",\"age_s\":{age}}}",
                    problem.name(),
                    problem.hint()
                );
            }
        };
        write!(
            w,
            ",\"look\":{{\"status\":\"done\",\"seen\":\"{}\"",
            sight.seen
        )?;
        if let Some(reflectance) = &sight.reflectance {
            let [r, g, b] = color::srgb(reflectance);
            write!(
                w,
                ",\"color\":\"#{r:02x}{g:02x}{b:02x}\",\"reflectance\":{{"
            )?;
            for (i, (channel, part)) in SEEN.iter().zip(reflectance).enumerate() {
                let comma = if i > 0 { "," } else { "" };
                let percent = (part * 100.0 + 0.5) as u32;
                write!(w, "{comma}\"{}\":{percent}", WAVELENGTHS[*channel])?;
            }
            w.write_char('}')?;
        }
        write!(w, ",\"self_check\":\"{}\"", sight.self_check)?;
        let dark = self.room.is_some_and(|room| room.lux < 1.0);
        let hint = match sight {
            Sight {
                seen: "unknown",
                drowned: true,
                ..
            } => "The room is too bright to be sure. Shade the eye",
            Sight {
                self_check: "inconclusive",
                ..
            } => {
                "The flash made no difference. In a bright room, shade the eye and look again. Otherwise hold something white in front to check that the eye works"
            }
            _ if self.empty.is_none() => "Calibrate empty and then white to tell objects",
            Sight {
                self_check: "failed",
                ..
            } => "The eye doesn't see its own lamp, so don't trust it",
            Sight { seen: "object", .. } if dark => {
                "Something is right in front of the eye and may cover it. So the room may not be dark"
            }
            _ if self.white.is_none() => "Calibrate white to see colours",
            Sight {
                seen: "object",
                reflectance: None,
                ..
            } => "Too little light came back to tell the colour. Go closer, or shade the eye",
            _ => "",
        };
        if !hint.is_empty() {
            write!(w, ",\"hint\":\"{hint}\"")?;
        }
        write!(w, ",\"age_s\":{age}}}")
    }

    fn write_calibration(&self, w: &mut dyn Write) -> fmt::Result {
        let running = self.attempt.is_some_and(|attempt| attempt.result.is_none());
        let status = match (&self.empty, &self.white) {
            _ if running => "unknown",
            (Some(_), Some(_)) => "calibrated",
            _ => "uncalibrated",
        };
        write!(
            w,
            ",\"calibration\":{{\"look\":{{\"status\":\"{status}\"{}}}}}",
            if status == "calibrated" {
                ",\"points\":[0,100]"
            } else {
                ""
            }
        )?;
        let Some(attempt) = self.attempt else {
            return Ok(());
        };
        write!(
            w,
            ",\"last_calibration\":{{\"point\":\"{}\",\"result\":\"",
            POINTS[attempt.point]
        )?;
        match attempt.result {
            None => w.write_str("running\"}"),
            Some(Ok(())) => w.write_str("done\"}"),
            Some(Err(problem)) => write!(
                w,
                "failed\",\"problem\":\"{}\",\"hint\":\"{}\"}}",
                problem.name(),
                problem.hint()
            ),
        }
    }

    fn write_event(&self, name: &str, w: &mut dyn Write) -> fmt::Result {
        let Some((room, previous)) = self
            .told
            .and_then(|told| Some((told.room, told.previous?)))
            .filter(|_| name == EVENTS[0].name)
        else {
            return write!(w, "{{\"event\":\"{name}\"}}");
        };
        w.write_str("{\"lux\":")?;
        write_rounded(room.lux, w)?;
        write!(w, ",\"light\":\"{}\",\"previous_lux\":", room.light())?;
        write_rounded(previous.lux, w)?;
        write!(w, ",\"previous_light\":\"{}\"}}", previous.light())
    }

    fn write_state(&self, room: &Room, now: u64, w: &mut dyn Write) -> fmt::Result {
        w.write_str("{\"lux\":")?;
        write_rounded(room.lux, w)?;
        write!(w, ",\"light\":\"{}\"", room.light())?;
        if room.too_bright {
            w.write_str(",\"brighter_than_that\":true")?;
        }
        let flicker = match room.flicker {
            Flicker::Unknown => None,
            Flicker::Steady => Some(0),
            Flicker::Hz100 => Some(100),
            Flicker::Hz120 => Some(120),
        };
        if let Some(hz) = flicker {
            write!(w, ",\"flicker_hz\":{hz}")?;
        }
        let age = now.saturating_sub(room.at_ms) / 1000;
        write!(
            w,
            ",\"source\":\"measured\",\"age_s\":{age},\"verification\":\"unverified\""
        )?;
        self.write_look(now, w)?;
        self.write_calibration(w)?;
        w.write_char('}')
    }
}

/// An estimate, but never 0.
fn ready_in_ms(f: &Flashing, now: u64) -> u64 {
    LOOK_MS
        .saturating_sub(now.saturating_sub(f.since_ms))
        .max(150)
}

/// With two digits, since the sensor isn't more exact.
fn write_rounded(value: f32, w: &mut dyn Write) -> fmt::Result {
    if value < 10.0 {
        let tenths = (value * 10.0 + 0.5) as u32;
        return write!(w, "{}.{}", tenths / 10, tenths % 10);
    }
    let mut unit = 1;
    while value / unit as f32 >= 99.5 {
        unit *= 10;
    }
    write!(w, "{}", (value / unit as f32 + 0.5) as u32 * unit)
}

impl<S: Sensor> Device for Eye<S> {
    fn tools(&self) -> &'static [Tool] {
        TOOLS
    }

    fn events(&self) -> &'static [Event] {
        EVENTS
    }

    fn info(&self) -> (&'static str, &'static str) {
        ("spectral-eye", env!("CARGO_PKG_VERSION"))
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
        if meta.dry_run {
            return Err(CallError::DryRunUnsupported);
        }
        let now = meta.now_ms;
        // An old value says nothing about now.
        let room = self
            .room
            .filter(|room| now.saturating_sub(room.at_ms) < FRESH_MS);
        if tool.name == "calibrate" {
            self.calibrate(tool, &args, &meta, room.is_some())?;
        }
        let room = room.ok_or(CallError::Transmit)?;
        match tool.name {
            "look" if self.flashing.is_some_and(|f| f.job == Job::Look) => {}
            "look" => {
                self.busy(now)?;
                self.begin(Job::Look, now);
            }
            _ => {}
        }
        let _ = self.write_state(&room, now, out);
        Ok(Outcome::Applied)
    }

    fn poll(&mut self, now_ms: u64, out: &mut dyn Write) -> Option<&'static str> {
        let event = match self.measuring {
            None => self.measure(now_ms),
            Some(since) => match self.sensor.take() {
                Ok(None) if now_ms < since + TIMEOUT_MS => None,
                Ok(Some(frame)) => {
                    self.measuring = None;
                    self.measured(frame, now_ms)
                }
                _ => {
                    self.measuring = None;
                    self.finish(Err(Problem::NoAnswer), now_ms)
                }
            },
        }?;
        let _ = self.write_event(event, out);
        Some(event)
    }
}
