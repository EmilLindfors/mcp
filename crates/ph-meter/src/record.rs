//! What the meter remembers about the calibration, since the circuit doesn't
//! know when it was done, or with which solutions.

use mcp_device::fnv1a64;

use crate::date::Day;

/// Size of a stored record.
pub const RECORD: usize = 32;
const MAGIC: [u8; 4] = *b"pHc1";
const NONE: u16 = u16::MAX;

/// Somewhere to keep the record without power.
pub trait Memory {
    /// The last record that was saved, or anything else if there is none.
    fn load(&mut self) -> [u8; RECORD];
    /// Remove the record, before the calibration changes. Returns whether it's
    /// surely gone. Called in [`Device::call`](mcp_device::device::Device::call).
    fn forget(&mut self) -> bool;
    /// Keep a new record. It may be written later, or not at all: then the date is
    /// lost, but never wrong. Called in
    /// [`Device::poll`](mcp_device::device::Device::poll), which must be quick.
    fn save(&mut self, record: &[u8; RECORD]);
}

/// One solution.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Calibrated {
    /// Its pH in hundredths.
    pub centi_ph: u16,
    /// When, if the meter knew the date.
    pub day: Option<Day>,
}

/// Low, mid and high.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Record {
    pub points: [Option<Calibrated>; 3],
    /// Digest of the slope that the circuit reported afterwards. If it reports
    /// another one, someone else has calibrated it.
    pub slope: u64,
}

impl Record {
    pub fn slope_of(answer: &str) -> u64 {
        fnv1a64(answer.as_bytes())
    }

    pub fn count(&self) -> usize {
        self.points.iter().flatten().count()
    }

    /// The day of the oldest point, if every day is known.
    pub fn oldest(&self) -> Option<Day> {
        let mut oldest = None;
        for point in self.points.iter().flatten() {
            let day = point.day?;
            oldest = Some(oldest.map_or(day, |other: Day| other.min(day)));
        }
        oldest
    }

    pub fn to_bytes(self) -> [u8; RECORD] {
        let mut bytes = [0; RECORD];
        bytes[..4].copy_from_slice(&MAGIC);
        for (point, to) in self.points.iter().zip(bytes[4..16].chunks_exact_mut(4)) {
            let centi_ph = point.map_or(NONE, |p| p.centi_ph);
            let day = point.and_then(|p| p.day).map_or(NONE, |day| day.0);
            to[..2].copy_from_slice(&centi_ph.to_le_bytes());
            to[2..].copy_from_slice(&day.to_le_bytes());
        }
        bytes[16..24].copy_from_slice(&self.slope.to_le_bytes());
        let check = fnv1a64(&bytes[..24]);
        bytes[24..].copy_from_slice(&check.to_le_bytes());
        bytes
    }

    /// Nothing if it was never saved, or is damaged.
    pub fn from_bytes(bytes: &[u8; RECORD]) -> Option<Self> {
        let number = |at: usize| u16::from_le_bytes([bytes[at], bytes[at + 1]]);
        let long = |at: usize| {
            let mut long = [0; 8];
            long.copy_from_slice(&bytes[at..at + 8]);
            u64::from_le_bytes(long)
        };
        if bytes[..4] != MAGIC || long(24) != fnv1a64(&bytes[..24]) {
            return None;
        }
        let point = |at: usize| {
            let day = Some(number(at + 2)).filter(|day| *day != NONE).map(Day);
            let centi_ph = number(at);
            (centi_ph != NONE).then_some(Calibrated { centi_ph, day })
        };
        Some(Record {
            points: [point(4), point(8), point(12)],
            slope: long(16),
        })
    }
}
