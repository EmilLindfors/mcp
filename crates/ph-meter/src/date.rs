//! Calendar dates, without a library.

use core::fmt;

/// Days since 1970-01-01.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Day(pub u16);

impl Day {
    /// The day in UTC.
    pub fn from_unix(seconds: u64) -> Option<Self> {
        u16::try_from(seconds / 86_400).ok().map(Day)
    }

    /// A later day.
    pub fn plus(self, days: u16) -> Self {
        Day(self.0.saturating_add(days))
    }
}

impl fmt::Display for Day {
    /// As `2026-12-22`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Years start on 1 March here, so that a leap day comes last.
        // From Howard Hinnant's "chrono-compatible low-level date algorithms".
        let days = u32::from(self.0) + 719_468;
        let era = days / 146_097;
        let of_era = days % 146_097;
        let year_of_era = (of_era - of_era / 1460 + of_era / 36_524 - of_era / 146_096) / 365;
        let of_year = of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
        let shifted = (5 * of_year + 2) / 153;
        let day = of_year - (153 * shifted + 2) / 5 + 1;
        let month = if shifted < 10 {
            shifted + 3
        } else {
            shifted - 9
        };
        let year = year_of_era + era * 400 + u32::from(month <= 2);
        write!(f, "{year:04}-{month:02}-{day:02}")
    }
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::Day;
    use std::string::ToString;

    #[test]
    fn dates_are_right() {
        for (seconds, date) in [
            (0, "1970-01-01"),
            (951_782_400, "2000-02-29"),
            (951_868_800, "2000-03-01"),
            (1_798_675_199, "2026-12-30"),
            (1_798_675_200, "2026-12-31"),
            (1_798_761_600, "2027-01-01"),
            (4_107_542_400, "2100-03-01"),
        ] {
            assert_eq!(Day::from_unix(seconds).unwrap().to_string(), date);
        }
    }
}
