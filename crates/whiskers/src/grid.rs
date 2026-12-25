//! Areas in the grid of directions.

use crate::{Near, PLACES, SIDE, ZONES};

/// A set of directions, with one bit for each.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Area(u64);

const LEFT: u64 = 0x0101_0101_0101_0101;
const RIGHT: u64 = LEFT << (SIDE - 1);

impl Area {
    /// All directions with this property.
    pub fn all(has: impl Fn(usize) -> bool) -> Self {
        let bits = (0..ZONES).filter(|i| has(*i));
        Self(bits.fold(0, |area, i| area | 1 << i))
    }

    pub fn zones(self) -> u32 {
        self.0.count_ones()
    }

    /// The part of it that is connected with this direction.
    pub fn around(self, zone: usize) -> Self {
        let mut part = self.0 & 1 << zone;
        loop {
            let beside = (part & !LEFT) >> 1 | (part & !RIGHT) << 1;
            let above_and_below = part >> SIDE | part << SIDE;
            let more = (part | beside | above_and_below) & self.0;
            if more == part {
                return Self(part);
            }
            part = more;
        }
    }

    /// Its largest connected part.
    pub fn largest(self) -> Self {
        let mut rest = self;
        let mut largest = Self(0);
        while rest.0 != 0 {
            let part = self.around(rest.0.trailing_zeros() as usize);
            rest.0 &= !part.0;
            if part.zones() > largest.zones() {
                largest = part;
            }
        }
        largest
    }

    fn sum(self, value: impl Fn(usize) -> u32) -> u32 {
        (0..ZONES).filter(|i| self.0 & 1 << i != 0).map(value).sum()
    }

    /// The average distance there.
    pub fn average(self, near: &Near) -> u16 {
        (self.sum(|i| u32::from(near[i])) / self.zones().max(1)) as u16
    }

    /// The name of the place where its middle is.
    pub fn place(self) -> &'static str {
        let zones = self.zones().max(1);
        let third = |sum: u32| ((2 * sum + zones) * 3 / (2 * SIDE as u32 * zones)) as usize;
        let row = third(self.sum(|i| (i / SIDE) as u32));
        let column = third(self.sum(|i| (i % SIDE) as u32));
        PLACES[row * 3 + column]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn area(rows: [&str; SIDE]) -> Area {
        Area::all(|i| rows[i / SIDE].as_bytes()[i % SIDE] == b'#')
    }

    #[test]
    fn parts_dont_reach_around_the_edge() {
        let both = area([
            ".......#", "#......#", "#.......", "#.......", "........", "..##....", "..##....",
            "........",
        ]);
        assert_eq!(both.zones(), 9);
        assert_eq!(both.around(7).zones(), 2);
        assert_eq!(both.around(8).zones(), 3);
        assert_eq!(both.around(0).zones(), 0);
        assert_eq!(both.largest().zones(), 4);
        assert_eq!(both.largest().place(), "bottom");
    }

    #[test]
    fn places() {
        for (i, expected) in [
            (0, "top_left"),
            (2, "top_left"),
            (3, "top"),
            (4, "top"),
            (5, "top_right"),
            (7, "top_right"),
            (24, "left"),
            (27, "middle"),
            (39, "right"),
            (56, "bottom_left"),
            (60, "bottom"),
            (63, "bottom_right"),
        ] {
            assert_eq!(Area(1 << i).place(), expected, "{i}");
        }
        let all = Area(u64::MAX);
        assert_eq!((all.zones(), all.place()), (64, "middle"));
        assert_eq!(all.largest(), all);
        assert_eq!(Area(0).largest(), Area(0));
    }
}
