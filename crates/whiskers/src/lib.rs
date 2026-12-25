//! Whiskers for agents, as an MCP device: a depth sensor (VL53L5CX) that feels how
//! far things are in 8×8 directions, without touching them.
//!
//! It feels all the time, and `read_state` has the result. When something comes,
//! goes or moves, it says so itself with an event. It has nothing to set up: an event
//! compares with what was there before.
//!
//! It also tells what it can't know. A direction in which light comes back, but too
//! little of it, isn't taken for an empty one. Whiskers that have never felt anything
//! say that they may be broken.
#![cfg_attr(not(feature = "sim"), no_std)]
#![forbid(unsafe_code)]

mod grid;
#[cfg(feature = "sim")]
pub mod sim;

use core::fmt::{self, Write};

use mcp_device::desc::{Event, Field, ParamKind, Tool, find};
use mcp_device::device::{CallError, CallMeta, Device};
use mcp_device::outcome::Outcome;
use mcp_device::units;
use mcp_device::validate::{ArgValue, validate};

use grid::Area;

/// Directions in a row, and rows.
pub const SIDE: usize = 8;
/// All directions.
pub const ZONES: usize = SIDE * SIDE;

/// A reading older than this says nothing about now.
const FRESH_MS: u64 = 3000;
/// Things have to stay for this long. Anything shorter may be someone who walks past.
const LASTING_MS: u64 = 1500;
/// Something that doesn't stop moving is reported after this time.
const RESTLESS_MS: u64 = 5000;
/// Shortest time between two events. Each may wake an agent.
const QUIET_MS: u64 = 10_000;
/// Neighbouring directions that have to change. One or two may be noise, or the edge
/// of something that sways.
const LEAST_ZONES: u32 = 3;
/// Changes farther away than this in mm don't count. There, sunlight can make a wall
/// disappear.
const FAR: u16 = 1500;
/// Frames without doubt that a direction needs before it counts again after many with.
/// At the end of the sensor's reach, a wall comes and goes.
const SURE: u8 = 15;
/// So many of them are lost with a single doubtful one.
const DOUBT: u8 = 5;
/// Closer than this in mm, the sensor isn't made for measuring.
const TOO_CLOSE: u16 = 20;

/// What the sensor felt in one direction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Zone {
    /// Something at this distance in mm, measured straight ahead. So a flat wall has
    /// the same distance in all directions.
    Mm(u16),
    /// No light came back.
    Nothing,
    /// Some light came back, but not enough for a distance that can be trusted.
    Unsure,
}

/// All directions, row by row from the top left, as seen by someone who looks the same
/// way as the sensor.
pub type Frame = [Zone; ZONES];

/// A sensor that measures all the time.
pub trait Sensor {
    /// The latest frame, if there is one that hasn't been taken yet. Must not wait.
    fn take(&mut self) -> Option<Frame>;
}

/// The tools, in stable order.
pub const TOOLS: &[Tool] = &[
    Tool {
        output: STATE,
        ..Tool::observe(
            "read_state",
            "Feel what is near",
            "What the whiskers feel in front of them. `nearest_cm` is the distance to the nearest thing, give or take 1.5 cm, or 11 % if that is more. `where` is its direction as the whiskers look, and `zones` how many of the 64 directions it fills: all 64 are a wall or a table, for example. `last_felt_s` is there instead if they feel nothing now. `unsure_zones` counts directions where something may be, but too little light came back to tell",
        )
    },
    Tool {
        output: STATE,
        ..Tool::observe(
            "read_map",
            "Feel the shape of what is near",
            "The same, and `map_cm` with the distance in all 8×8 directions, top row first, as the whiskers look. `.` is nothing and `?` is unsure. Each direction is about a tenth as wide as the distance: 5 cm at 50 cm. A flat wall straight ahead has the same distance everywhere",
        )
    },
];

const PLACES: [&str; 9] = [
    "top_left",
    "top",
    "top_right",
    "left",
    "middle",
    "right",
    "bottom_left",
    "bottom",
    "bottom_right",
];

const DISTANCE: Field = Field {
    name: "distance_cm",
    description: "How far it is there now, on average. 150 also stands for anything farther away, and for nothing",
    kind: ParamKind::Integer {
        min: 0,
        max: 150,
        unit: Some(units::CENTIMETRE),
    },
};

/// The events that clients can wait for.
pub const EVENTS: &[Event] = &[Event {
    name: "something_moved",
    title: "Something came, went or moved",
    description: "Fires when something within 1.5 m comes, goes or moves by at least a fifth of its distance, and then stays for about two seconds, or keeps moving for five. The next one compares with this one and comes at least 10 seconds later. So a person who sits down or a cup that is taken away counts, but not someone who walks past. It feels only shapes, not what or who it is",
    data: &[
        Field {
            name: "change",
            description: "closer: something came, or came closer. farther: it went, or went away a bit. moved: it is closer in some directions and farther in others, so it went from one place to another",
            kind: ParamKind::Enum(&["closer", "farther", "moved"]),
        },
        Field {
            name: "where",
            description: "Direction of the change, as the whiskers look. For moved, where it is now",
            kind: ParamKind::Enum(&PLACES),
        },
        Field {
            name: "zones",
            description: "How many of the 64 directions changed there",
            kind: ParamKind::Integer {
                min: LEAST_ZONES as i64,
                max: ZONES as i64,
                unit: None,
            },
        },
        DISTANCE,
        Field {
            name: "previous_cm",
            description: "The same before the change",
            ..DISTANCE
        },
    ],
}];

const STATE: &[Field] = &[
    Field {
        name: "feels",
        description: "something, nothing, or unknown if too little light came back everywhere. nothing doesn't mean empty: it reaches at least 60 cm for something grey and 1.7 m for something white, but only 40 and 80 cm in bright daylight indoors, and less in the sun. Glass, mirrors and black things can be missed closer than that",
        kind: ParamKind::Enum(&["something", "nothing", "unknown"]),
    },
    Field {
        name: "still_s",
        description: "Seconds since anything within 1.5 m last came, went or moved",
        kind: ParamKind::Number {
            min: 0.0,
            max: 4e9,
            unit: units::SECOND,
        },
    },
    Field {
        name: "source",
        description: "Always measured",
        kind: ParamKind::Enum(&["measured"]),
    },
    Field {
        name: "age_s",
        description: "Seconds since it was measured",
        kind: ParamKind::Number {
            min: 0.0,
            max: 3.0,
            unit: units::SECOND,
        },
    },
    Field {
        name: "verification",
        description: "Always unverified: the whiskers have no setting to check",
        kind: ParamKind::Enum(&["unverified"]),
    },
];

/// Distances in mm for telling changes, at most [`FAR`].
type Near = [u16; ZONES];

/// Whether two distances in mm are of different things, and not just noise.
fn apart(a: u16, b: u16) -> bool {
    a.abs_diff(b) >= (a.min(b) / 5).max(50)
}

/// What changed most between two scenes.
struct Change {
    name: &'static str,
    area: Area,
}

impl Change {
    fn new(now: &Near, before: &Near) -> Option<Self> {
        let largest = |changed: &dyn Fn(u16, u16) -> bool| {
            Area::all(|i| apart(now[i], before[i]) && changed(now[i], before[i])).largest()
        };
        let closer = largest(&|now, before| now < before);
        let farther = largest(&|now, before| now > before);
        let counts = |area: Area| area.zones() >= LEAST_ZONES;
        let (name, area) = match (counts(closer), counts(farther)) {
            (true, true) => ("moved", closer),
            (true, false) => ("closer", closer),
            (false, true) => ("farther", farther),
            (false, false) => return None,
        };
        Some(Self { name, area })
    }
}

/// What the whiskers feel now.
#[derive(Debug, Clone, Copy)]
struct Felt {
    frame: Frame,
    at_ms: u64,
    /// In directions that aren't sure, what was there before.
    near: Near,
    /// How sure each direction is, up to [`SURE`].
    sure: [u8; ZONES],
    /// Since when nothing has moved, and how it was then.
    still: (Near, u64),
}

/// What clients know.
#[derive(Debug, Clone, Copy)]
struct Told {
    near: Near,
    /// Since when it has been different.
    different_ms: Option<u64>,
    /// When the latest event was.
    event_ms: Option<u64>,
}

/// The whiskers.
pub struct Whiskers<S> {
    sensor: S,
    felt: Option<Felt>,
    told: Option<Told>,
    /// When there last was something, at any distance.
    something_ms: Option<u64>,
}

impl<S: Sensor> Whiskers<S> {
    /// Starts with the first [`poll`](Device::poll).
    pub const fn new(sensor: S) -> Self {
        Self {
            sensor,
            felt: None,
            told: None,
            something_ms: None,
        }
    }

    fn fresh(&self, now: u64) -> Option<&Felt> {
        self.felt
            .as_ref()
            .filter(|felt| now.saturating_sub(felt.at_ms) < FRESH_MS)
    }

    fn feel(&mut self, mut frame: Frame, now: u64) {
        let old = self.felt;
        let (mut near, mut sure) =
            old.map_or(([FAR; ZONES], [SURE; ZONES]), |old| (old.near, old.sure));
        for (i, zone) in frame.iter_mut().enumerate() {
            // The average is steadier, as long as it's of the same thing.
            if let (Zone::Mm(mm), Some(Zone::Mm(before))) = (&mut *zone, old.map(|o| o.frame[i]))
                && !apart(*mm, before)
            {
                *mm = ((u32::from(before) * 3 + u32::from(*mm) + 2) / 4) as u16;
            }
            let distance = match zone {
                Zone::Mm(mm) => (*mm).min(FAR),
                Zone::Nothing => FAR,
                Zone::Unsure => {
                    sure[i] = sure[i].saturating_sub(DOUBT);
                    continue;
                }
            };
            sure[i] = (sure[i] + 1).min(SURE);
            if sure[i] == SURE {
                near[i] = distance;
            }
        }
        if frame.iter().any(|zone| matches!(zone, Zone::Mm(_))) {
            self.something_ms = Some(now);
        }
        let still = old
            .map(|old| old.still)
            .filter(|(before, _)| Change::new(&near, before).is_none())
            .unwrap_or((near, now));
        self.felt = Some(Felt {
            frame,
            at_ms: now,
            near,
            sure,
            still,
        });
    }

    /// Compare with what clients know.
    fn notice(&mut self) -> Option<(Change, Near)> {
        let felt = self.felt.as_ref()?;
        let now = felt.at_ms;
        let told = self.told.get_or_insert(Told {
            near: felt.near,
            different_ms: None,
            event_ms: None,
        });
        let Some(change) = Change::new(&felt.near, &told.near) else {
            told.different_ms = None;
            return None;
        };
        let since = *told.different_ms.get_or_insert(now);
        let settled = now >= since.max(felt.still.1) + LASTING_MS;
        let quiet = told.event_ms.is_some_and(|t| now < t + QUIET_MS);
        if quiet || !settled && now < since + RESTLESS_MS {
            return None;
        }
        let before = told.near;
        *told = Told {
            near: felt.near,
            different_ms: None,
            event_ms: Some(now),
        };
        Some((change, before))
    }

    fn write_event(&self, change: &Change, before: &Near, w: &mut dyn Write) -> fmt::Result {
        let now = self.felt.as_ref().map_or(before, |felt| &felt.near);
        write!(
            w,
            "{{\"change\":\"{}\",\"where\":\"{}\",\"zones\":{},\"distance_cm\":{},\"previous_cm\":{}}}",
            change.name,
            change.area.place(),
            change.area.zones(),
            cm(change.area.average(now)),
            cm(change.area.average(before)),
        )
    }

    fn write_state(&self, felt: &Felt, map: bool, now: u64, w: &mut dyn Write) -> fmt::Result {
        let distance = |i: usize| match felt.frame[i] {
            Zone::Mm(mm) => Some(mm),
            _ => None,
        };
        let count = |wanted: fn(&Zone) -> bool| felt.frame.iter().filter(|z| wanted(z)).count();
        let unsure = count(|zone| *zone == Zone::Unsure);
        let too_close = count(|zone| matches!(zone, Zone::Mm(mm) if *mm < TOO_CLOSE));
        let seconds = |since: u64| now.saturating_sub(since) / 1000;

        let nearest = (0..ZONES).filter_map(|i| Some((distance(i)?, i))).min();
        let feels = match nearest {
            Some(_) => "something",
            None if unsure > 0 => "unknown",
            None => "nothing",
        };
        write!(w, "{{\"feels\":\"{feels}\"")?;
        if let Some((mm, i)) = nearest {
            let thing = Area::all(|i| distance(i).is_some_and(|other| !apart(mm, other))).around(i);
            write!(
                w,
                ",\"nearest_cm\":{},\"where\":\"{}\",\"zones\":{}",
                cm(mm),
                thing.place(),
                thing.zones()
            )?;
        } else if let Some(since) = self.something_ms {
            write!(w, ",\"last_felt_s\":{}", seconds(since))?;
        }
        if unsure > 0 {
            write!(w, ",\"unsure_zones\":{unsure}")?;
        }
        if map {
            w.write_str(",\"map_cm\":[")?;
            for (i, zone) in felt.frame.iter().enumerate() {
                w.write_str(match (i / SIDE, i % SIDE) {
                    (0, 0) => "\"",
                    (_, 0) => "\",\"",
                    _ => " ",
                })?;
                match zone {
                    Zone::Mm(mm) => write!(w, "{}", cm(*mm))?,
                    Zone::Nothing => w.write_char('.')?,
                    Zone::Unsure => w.write_char('?')?,
                }
            }
            w.write_str("\"]")?;
        }
        let hint = match nearest {
            _ if too_close > ZONES / 2 => {
                "Something is right on the sensor and covers it, so the rest can't be felt"
            }
            None if unsure > 0 => {
                "Something may be there, but it is too far away, too dark or too shiny to tell"
            }
            None if self.something_ms.is_none() => {
                "They have felt nothing since they started, so they may be broken. Hold a hand in front to check"
            }
            _ => "",
        };
        if !hint.is_empty() {
            write!(w, ",\"hint\":\"{hint}\"")?;
        }
        write!(
            w,
            ",\"still_s\":{},\"source\":\"measured\",\"age_s\":{},\"verification\":\"unverified\"}}",
            seconds(felt.still.1),
            seconds(felt.at_ms)
        )
    }
}

fn cm(mm: u16) -> u16 {
    mm.saturating_add(5) / 10
}

impl<S: Sensor> Device for Whiskers<S> {
    fn tools(&self) -> &'static [Tool] {
        TOOLS
    }

    fn events(&self) -> &'static [Event] {
        EVENTS
    }

    fn info(&self) -> (&'static str, &'static str) {
        ("whiskers", env!("CARGO_PKG_VERSION"))
    }

    fn call<'a>(
        &mut self,
        tool: &str,
        args: &mut dyn Iterator<Item = (&'a str, ArgValue<'a>)>,
        meta: CallMeta,
        out: &mut dyn Write,
    ) -> Result<Outcome, CallError> {
        let tool = find(TOOLS, tool).ok_or(CallError::UnknownTool)?;
        validate(tool, args).map_err(CallError::Invalid)?;
        if meta.dry_run {
            return Err(CallError::DryRunUnsupported);
        }
        let felt = self.fresh(meta.now_ms).ok_or(CallError::Transmit)?;
        let _ = self.write_state(felt, tool.name == "read_map", meta.now_ms, out);
        Ok(Outcome::Applied)
    }

    fn poll(&mut self, now_ms: u64, out: &mut dyn Write) -> Option<&'static str> {
        let frame = self.sensor.take()?;
        self.feel(frame, now_ms);
        let (change, before) = self.notice()?;
        let _ = self.write_event(&change, &before, out);
        Some(EVENTS[0].name)
    }
}
