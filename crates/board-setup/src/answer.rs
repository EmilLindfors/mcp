//! What the board answers.

use mcp_device::fnv1a64;

/// Longest answer.
pub const ANSWER: usize = 1600;

/// The JSON of an answer. An error if some of it was lost on the way, since the
/// board can't tell whether the computer reads everything.
///
/// Nothing if the line has no answer. It may follow half a line that the board
/// printed before.
pub fn checked(line: &str) -> Option<Result<&str, ()>> {
    let line = &line[line.find("{\"made\":")?..];
    let (json, sum) = line.trim_end().rsplit_once(' ').unwrap_or((line, ""));
    let fits = sum.len() == 16 && u64::from_str_radix(sum, 16) == Ok(fnv1a64(json.as_bytes()));
    Some(if fits { Ok(json) } else { Err(()) })
}
