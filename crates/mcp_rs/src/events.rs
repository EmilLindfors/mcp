//! Events of the device, kept until clients ask for them.
//!
//! Clients poll. That needs no open connection, so it works the same over stdio, over
//! HTTP and on a microcontroller. The server doesn't know who is waiting: a cursor
//! says how far a client has read.

use core::fmt::{self, Display, Formatter, Write};

use mcp_device::json::SliceWriter;

use crate::json::{Json, Text};

/// How many events a client can fall behind.
const KEPT: usize = 4;
/// The longest data of one event.
const DATA: usize = 192;

struct Entry {
    name: &'static str,
    at_ms: u64,
    len: usize,
    data: [u8; DATA],
}

impl Entry {
    const EMPTY: Self = Self {
        name: "",
        at_ms: 0,
        len: 0,
        data: [0; DATA],
    };

    fn data(&self) -> &str {
        core::str::from_utf8(&self.data[..self.len]).unwrap_or("{}")
    }
}

/// The latest events.
pub(crate) struct Log {
    entries: [Entry; KEPT],
    /// The number of the next event. Those before it, back to `oldest`, are kept.
    next: u64,
    oldest: u64,
    /// Different after each start, because the numbers begin again.
    run: Option<[u8; 8]>,
}

/// A place between two events.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Cursor {
    run: [u8; 8],
    next: u64,
}

impl Display for Cursor {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        write!(f, "{:016x}-{}", u64::from_be_bytes(self.run), self.next)
    }
}

impl Cursor {
    fn parse(text: &str) -> Option<Self> {
        let (run, next) = text.split_once('-')?;
        Some(Self {
            run: u64::from_str_radix(run, 16).ok()?.to_be_bytes(),
            next: next.parse().ok()?,
        })
    }
}

/// What a client asks for.
pub(crate) struct Wanted<'a> {
    pub name: &'static str,
    /// `None` is now.
    pub cursor: Option<Text<'a>>,
    pub max_events: u64,
    pub max_age_ms: Option<u64>,
}

/// The answer to one poll.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Page<'a> {
    /// Without the brackets of the array.
    pub events: &'a str,
    pub cursor: Cursor,
    /// Some that the client hasn't seen are lost.
    pub truncated: bool,
    pub more: bool,
}

impl Log {
    pub const fn new() -> Self {
        Self {
            entries: [Entry::EMPTY; KEPT],
            next: 0,
            oldest: 0,
            run: None,
        }
    }

    /// Keep an event. Without usable data, clients only learn that they missed
    /// something.
    pub fn add(&mut self, name: &'static str, at_ms: u64, data: Option<&str>) {
        let entry = &mut self.entries[self.next as usize % KEPT];
        self.next += 1;
        let valid = data.filter(|data| Json::parse(data).is_ok_and(Json::is_object));
        let room = valid.and_then(|data| Some((data, entry.data.get_mut(..data.len())?)));
        let Some((data, room)) = room else {
            self.oldest = self.next;
            return;
        };
        room.copy_from_slice(data.as_bytes());
        (entry.name, entry.at_ms, entry.len) = (name, at_ms, data.len());
        self.oldest = self.oldest.max(self.next.saturating_sub(KEPT as u64));
    }

    /// Write the events that `wanted` asks for to `buf`. `unix_time` is the time in
    /// seconds at `now_ms`. Returns `None` if not even one event fits.
    pub fn read<'b>(
        &mut self,
        wanted: &Wanted<'_>,
        now_ms: u64,
        unix_time: u64,
        random: fn(&mut [u8]),
        buf: &'b mut [u8],
    ) -> Option<Page<'b>> {
        let run = *self.run.get_or_insert_with(|| {
            let mut run = [0; 8];
            random(&mut run);
            run
        });
        let (mut at, mut truncated) = match wanted.cursor {
            None => (self.next, false),
            // One from before a restart, or too old. All that is kept came later.
            Some(cursor) => Cursor::parse(cursor.raw())
                .filter(|c| c.run == run && (self.oldest..=self.next).contains(&c.next))
                .map_or((self.oldest, true), |c| (c.next, false)),
        };
        let (mut len, mut count, mut more) = (0, 0, false);
        while at < self.next {
            let entry = &self.entries[at as usize % KEPT];
            let age_ms = now_ms.saturating_sub(entry.at_ms);
            if entry.name == wanted.name {
                if wanted.max_age_ms.is_some_and(|max| age_ms > max) {
                    truncated = true;
                } else {
                    more = count == wanted.max_events;
                    if more {
                        break;
                    }
                    let mut w = SliceWriter::new(&mut buf[len..]);
                    let _ = write!(
                        w,
                        "{}{{\"eventId\":\"{}\",\"name\":\"{}\",\"timestamp\":\"{}\",\"data\":{}}}",
                        if count > 0 { "," } else { "" },
                        Cursor { run, next: at },
                        entry.name,
                        Date(unix_time.saturating_sub(age_ms / 1000)),
                        entry.data(),
                    );
                    match w.finish() {
                        Some(text) => len += text.len(),
                        None if count == 0 => return None,
                        None => {
                            more = true;
                            break;
                        }
                    }
                    count += 1;
                }
            }
            at += 1;
        }
        Some(Page {
            events: core::str::from_utf8(&buf[..len]).unwrap_or(""),
            cursor: Cursor { run, next: at },
            truncated,
            more,
        })
    }
}

/// Seconds since 1970, written as `2026-12-25T07:41:00Z`.
struct Date(u64);

impl Display for Date {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        let (days, second) = (self.0 / 86_400, self.0 % 86_400);
        // Years that start in March have the leap day at the end. 400 of them always
        // have the same number of days.
        let days = days + 719_468;
        let (era, day) = (days / 146_097, days % 146_097);
        let year = (day - day / 1460 + day / 36_524 - day / 146_096) / 365;
        let day = day - (365 * year + year / 4 - year / 100);
        let month = (5 * day + 2) / 153;
        let day = day - (153 * month + 2) / 5 + 1;
        let (month, next) = if month < 10 {
            (month + 3, 0)
        } else {
            (month - 9, 1)
        };
        write!(
            f,
            "{:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
            era * 400 + year + next,
            second / 3600,
            second / 60 % 60,
            second % 60
        )
    }
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::Date;
    use std::string::ToString;

    #[test]
    fn dates() {
        // From `date -u -d @…`.
        for (seconds, date) in [
            (0, "1970-01-01T00:00:00Z"),
            (951_782_399, "2000-02-28T23:59:59Z"),
            (951_782_400, "2000-02-29T00:00:00Z"),
            (951_868_800, "2000-03-01T00:00:00Z"),
            (1_798_184_460, "2026-12-25T07:41:00Z"),
            (4_107_542_400, "2100-03-01T00:00:00Z"),
        ] {
            assert_eq!(Date(seconds).to_string(), date);
        }
    }
}
