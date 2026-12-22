//! Limits how often the light flashes, whatever causes it.
//!
//! A flash is the light coming on from dark, or a colour channel getting
//! clearly brighter after it got clearly darker. So switching between dim and
//! bright counts, and so does switching between two colours.

use crate::Rgb;

/// The light may flash this many times in [`WINDOW_MS`].
const MAX_FLASHES: usize = 3;
const WINDOW_MS: u64 = 1_000;
/// Smallest change of a channel that counts, about 10 %.
const STEP: u8 = 26;

/// Follows the output and remembers the latest flashes.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct Flashes {
    /// For each channel, whether it last got brighter, and its level where it
    /// may turn: the highest since then, or the lowest if it got darker.
    channels: [(bool, u8); 3],
    lit: bool,
    times_ms: [Option<u64>; MAX_FLASHES],
}

impl Flashes {
    /// Whether changing the output to `to` is a flash.
    pub(crate) fn would_flash(&self, to: Rgb) -> bool {
        let from_dark = !self.lit && to != Rgb::OFF;
        let turns = |(&(rising, low), level): (&(bool, u8), u8)| {
            !rising && level.saturating_sub(low) >= STEP
        };
        from_dark || self.channels.iter().zip([to.r, to.g, to.b]).any(turns)
    }

    /// The output changed to `to`.
    pub(crate) fn record(&mut self, to: Rgb, now: u64) {
        if self.would_flash(to) {
            self.times_ms.rotate_left(1);
            self.times_ms[MAX_FLASHES - 1] = Some(now);
        }
        self.lit = to != Rgb::OFF;
        for ((rising, turn), level) in self.channels.iter_mut().zip([to.r, to.g, to.b]) {
            let (further, back) = if *rising {
                (level > *turn, turn.saturating_sub(level))
            } else {
                (level < *turn, level.saturating_sub(*turn))
            };
            if back >= STEP {
                *rising = !*rising;
            }
            if further || back >= STEP {
                *turn = level;
            }
        }
    }

    /// How long until the light may flash again.
    pub(crate) fn wait_ms(&self, now: u64) -> u64 {
        self.times_ms[0].map_or(0, |t| (t + WINDOW_MS).saturating_sub(now))
    }

    /// Forget earlier flashes, but not the output.
    pub(crate) fn forget(&mut self) {
        self.times_ms = [None; MAX_FLASHES];
    }
}
