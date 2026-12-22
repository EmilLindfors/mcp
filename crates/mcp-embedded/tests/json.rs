//! Compares the reader with `serde_json` on random and damaged input.

use mcp_device::ArgValue;
use mcp_embedded::json::{Json, MAX_DEPTH, MAX_MEMBERS};
use serde_json::Value;

struct Random(u64);

impl Random {
    fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % n as u64) as usize
    }

    fn pick<'a>(&mut self, from: &[&'a str]) -> &'a str {
        from[self.below(from.len())]
    }

    fn string(&mut self) -> String {
        let parts = [
            "a",
            "b",
            "é",
            "世",
            "😀",
            r#"\""#,
            r"\\",
            r"\/",
            r"\n",
            r"\u0061",
            r"\u00e9",
            r"\ud83d\ude00",
            r"\uFFFF",
            r"\u0000",
            " ",
        ];
        let n = self.below(4);
        let content: String = (0..n).map(|_| self.pick(&parts)).collect();
        format!("\"{content}\"")
    }

    fn value(&mut self, depth: usize) -> String {
        let space = self.pick(&["", "", " ", "\n\t", "\r"]);
        let kinds = if depth > 4 { 4 } else { 6 };
        let value = match self.below(kinds) {
            0 => self.pick(&["true", "false", "null"]).into(),
            1 | 2 => self
                .pick(&[
                    "0",
                    "-0",
                    "1",
                    "-17",
                    "3.25",
                    "1e3",
                    "2E-2",
                    "9223372036854775807",
                    "9223372036854775808",
                    "-9223372036854775809",
                    "0.1",
                    "1.0",
                ])
                .into(),
            3 => self.string(),
            4 => {
                let items: Vec<_> = (0..self.below(4)).map(|_| self.value(depth + 1)).collect();
                format!("[{}]", items.join(","))
            }
            _ => {
                let members: Vec<_> = (0..self.below(4))
                    .map(|_| format!("{}{space}:{}", self.string(), self.value(depth + 1)))
                    .collect();
                format!("{{{}{space}}}", members.join(","))
            }
        };
        format!("{space}{value}{space}")
    }

    /// Change, drop or insert a few characters.
    fn damage(&mut self, text: &str) -> String {
        let mut chars: Vec<char> = text.chars().collect();
        for _ in 0..=self.below(2) {
            let at = self.below(chars.len() + 1);
            let c = self.pick(&[
                "\"", "\\", "{", "}", "[", "]", ",", ":", "0", "-", ".", "e", "u", "d", "\u{1}",
                " ", "+", "é",
            ]);
            match self.below(3) {
                0 if at < chars.len() => {
                    chars.remove(at);
                }
                1 if at < chars.len() => chars[at] = c.chars().next().unwrap(),
                _ => chars.insert(at, c.chars().next().unwrap()),
            }
        }
        chars.into_iter().collect()
    }
}

/// Whether the reader sees the same as `serde_json`. Two members with the same
/// name are the one thing `serde_json` lets through.
fn same(ours: Json, theirs: &Value) -> bool {
    match theirs {
        Value::Null => ours.is_null(),
        Value::Bool(b) => ours.as_bool() == Some(*b),
        Value::Number(n) => match ours.as_number() {
            // `serde_json` reads `-0` as a float.
            Some(ArgValue::Int(i)) => n.as_i64() == Some(i) || i == 0 && n.as_f64() == Some(0.0),
            // `serde_json` rounds the last digit less exactly.
            Some(ArgValue::Number(f)) => {
                n.as_f64().is_some_and(|n| (n - f).abs() <= f.abs() * 1e-15)
            }
            _ => false,
        },
        Value::String(s) => ours.as_text().is_some_and(|t| t == *s.as_str()),
        Value::Array(_) => serde_json::from_str::<Value>(ours.raw()).unwrap() == *theirs,
        Value::Object(o) => {
            ours.is_object()
                && ours.members().count() == o.len()
                && o.iter()
                    .all(|(name, value)| ours.get(name).is_some_and(|member| same(member, value)))
        }
    }
}

#[test]
fn it_reads_the_same_as_serde_json() {
    let mut random = Random(0x9e37_79b9_7f4a_7c15);
    let (mut valid, mut invalid, mut repeated) = (0, 0, 0);
    for i in 0..60_000 {
        let mut text = random.value(0);
        if i % 2 == 0 {
            text = random.damage(&text);
        }
        let theirs = serde_json::from_str::<Value>(&text);
        match (Json::parse(&text), theirs) {
            (Ok(ours), Ok(theirs)) => {
                assert!(same(ours, &theirs), "{text}");
                valid += 1;
            }
            (Err(_), Err(_)) => invalid += 1,
            (Err(_), Ok(theirs)) => {
                // Members were lost, so some name was there twice.
                let written = colons(&text);
                assert!(
                    members(&theirs) < written || written > MAX_MEMBERS,
                    "refused {text}"
                );
                repeated += 1;
            }
            // Valid, but too large for `serde_json`. The device refuses it.
            (Ok(_), Err(e)) => assert!(e.to_string().contains("out of range"), "{text}: {e}"),
        }
    }
    assert!(
        valid > 20_000 && invalid > 10_000 && repeated > 500,
        "{valid} {invalid} {repeated}"
    );
}

fn members(value: &Value) -> usize {
    match value {
        Value::Array(items) => items.iter().map(members).sum(),
        Value::Object(o) => o.len() + o.values().map(members).sum::<usize>(),
        _ => 0,
    }
}

/// Members in the text. The generator never puts a colon in a string, and
/// damaged text that is still valid has one only by accident.
fn colons(text: &str) -> usize {
    let mut inside = false;
    let mut escaped = false;
    let mut count = 0;
    for c in text.chars() {
        match c {
            _ if escaped => escaped = false,
            '\\' if inside => escaped = true,
            '"' => inside = !inside,
            ':' if !inside => count += 1,
            _ => {}
        }
    }
    count
}

#[test]
fn a_repeated_name_is_refused_however_it_is_written() {
    for text in [
        r#"{"a":1,"a":2}"#,
        r#"{"a":1,"b":{},"\u0061":2}"#,
        r#"[{"x":{"dryRun":true,"dry\u0052un":false}}]"#,
        r#"{"😀":1,"\ud83d\ude00":2}"#,
    ] {
        assert!(Json::parse(text).is_err(), "{text}");
    }
    assert!(Json::parse(r#"{"a":{"a":1},"b":{"a":1},"A":1}"#).is_ok());
}

#[test]
fn nesting_is_limited() {
    let nested = |n: usize| format!("{}{}", "[".repeat(n), "]".repeat(n));
    assert!(Json::parse(&nested(MAX_DEPTH + 1)).is_ok());
    assert!(Json::parse(&nested(MAX_DEPTH + 2)).is_err());
    assert!(Json::parse(&"[".repeat(100_000)).is_err());
}

#[test]
fn the_number_of_members_is_limited() {
    let object = |from: usize, n: usize| {
        let members: Vec<_> = (from..from + n).map(|i| format!("\"{i}\":0")).collect();
        format!("{{{}}}", members.join(","))
    };
    assert!(Json::parse(&object(0, MAX_MEMBERS)).is_ok());
    assert!(Json::parse(&object(0, MAX_MEMBERS + 1)).is_err());
    // Spread over several objects, they take as long.
    let two = |n| format!("[{},{}]", object(0, 100), object(0, n));
    assert!(Json::parse(&two(MAX_MEMBERS - 100)).is_ok());
    assert!(Json::parse(&two(MAX_MEMBERS - 99)).is_err());
}
