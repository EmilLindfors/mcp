//! What the computer sends.

use core::fmt::{self, Write};
use core::net::Ipv4Addr;

use mcp_device::json::Escaper;
use mcp_embedded::json::Json;

/// Short text.
#[derive(Clone, Copy)]
struct Text<const N: usize> {
    bytes: [u8; N],
    length: usize,
}

impl<const N: usize> Text<N> {
    /// Nothing if it doesn't fit.
    fn new(text: impl Iterator<Item = char>) -> Option<Self> {
        let mut to = Self {
            bytes: [0; N],
            length: 0,
        };
        for c in text {
            let end = to.length + c.len_utf8();
            c.encode_utf8(to.bytes.get_mut(to.length..end)?);
            to.length = end;
        }
        Some(to)
    }

    fn as_str(&self) -> &str {
        core::str::from_utf8(&self.bytes[..self.length]).unwrap_or("")
    }
}

/// A name or address that clients use for the board.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Name<'a> {
    /// A DNS name.
    Dns(&'a str),
    /// An IPv4 address.
    Address(Ipv4Addr),
}

/// The names in a list with commas. An error is the one that isn't valid.
pub fn names(list: &str) -> impl Iterator<Item = Result<Name<'_>, &str>> {
    list.split(',').map(|name| {
        let is_part = |part: &str| {
            let valid = |c: char| c.is_ascii_alphanumeric() || c == '-';
            (1..=63).contains(&part.len()) && part.chars().all(valid) && !part.starts_with('-')
        };
        if name.chars().all(|c| c.is_ascii_digit() || c == '.') {
            return name.parse().map(Name::Address).map_err(|_| name);
        }
        let valid = name.split('.').all(is_part);
        if valid {
            Ok(Name::Dns(name))
        } else {
            Err(name)
        }
    })
}

/// A checked request.
#[derive(Clone, Copy)]
pub struct Request {
    ssid: Text<32>,
    password: Text<64>,
    names: Text<200>,
}

impl Request {
    /// Check what a person has entered.
    pub fn new(ssid: &str, password: &str, names: &str) -> Result<Self, &'static str> {
        Self::from_chars([ssid, password, names].map(str::chars))
    }

    fn from_chars(
        [ssid, password, names]: [impl Iterator<Item = char>; 3],
    ) -> Result<Self, &'static str> {
        let request = Self {
            ssid: Text::new(ssid).ok_or("the network's name is longer than 32 bytes")?,
            password: Text::new(password).ok_or("the password is longer than 63 bytes")?,
            names: Text::new(names).ok_or("the names are longer than 200 bytes in all")?,
        };
        if request.ssid().is_empty() {
            return Err("the network has no name");
        }
        if request.password().len() < 8 {
            return Err("the password is shorter than 8 bytes");
        }
        let is_key = request.password().bytes().all(|b| b.is_ascii_hexdigit());
        if request.password().len() > 63 && !is_key {
            return Err("the password is longer than 63 bytes");
        }
        if self::names(request.names()).any(|name| name.is_err()) {
            return Err("a name or address isn't valid");
        }
        if self::names(request.names()).count() > 4 {
            return Err("there are more than 4 names and addresses");
        }
        Ok(request)
    }

    /// Read a line. Nothing if it isn't meant as a request.
    pub fn parse(line: &str) -> Option<Result<Self, &'static str>> {
        let line = Json::parse(line.trim()).ok()?;
        let setup = line.get("setup")?;
        let text = |name| setup.get(name).and_then(Json::as_text);
        let fields = ["ssid", "password", "names"].map(text);
        let [Some(ssid), Some(password), Some(names)] = fields else {
            return Some(Err("something is missing"));
        };
        Some(Self::from_chars(
            [ssid, password, names].map(|text| text.chars()),
        ))
    }

    /// Name of the WiFi network.
    pub fn ssid(&self) -> &str {
        self.ssid.as_str()
    }

    /// Its password.
    pub fn password(&self) -> &str {
        self.password.as_str()
    }

    /// What the certificate is for.
    pub fn names(&self) -> &str {
        self.names.as_str()
    }
}

/// The line to send, without its ending.
impl fmt::Display for Request {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("{\"setup\":{")?;
        for (i, (name, value)) in [
            ("ssid", self.ssid()),
            ("password", self.password()),
            ("names", self.names()),
        ]
        .into_iter()
        .enumerate()
        {
            write!(f, "{}\"{name}\":\"", if i > 0 { "," } else { "" })?;
            Escaper(&mut *f).write_str(value)?;
            f.write_char('"')?;
        }
        f.write_str("}}")
    }
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use std::string::{String, ToString};

    #[test]
    fn a_request_arrives_as_it_was_sent() {
        // Every byte of the password becomes six.
        let password = "\u{1}".repeat(63);
        let key = "0123456789abcdef".repeat(4);
        for (ssid, password) in [
            ("Bjørk \"2.4\" \\ {}", "pass, word\t\u{1}ø"),
            ("0123456789abcdef0123456789abcdef", &password),
            ("net", &key),
        ] {
            let sent = Request::new(ssid, password, "192.168.1.50,ph-meter");
            let line = sent.unwrap().to_string();
            assert!(line.len() <= crate::LINE && !line.contains('\n'));
            let got = Request::parse(&line).unwrap().unwrap();
            assert_eq!((got.ssid(), got.password()), (ssid, password));
            assert_eq!(got.names(), "192.168.1.50,ph-meter");
        }
    }

    #[test]
    fn mistakes_are_found() {
        let check =
            |ssid: &str, password: &str, names: &str| Request::new(ssid, password, names).err();
        assert_eq!(check("net", "password", "a,b.local,10.0.0.1"), None);
        let long = "x".repeat(65);
        for (ssid, password, names) in [
            ("", "password", "a"),
            (&long[..33], "password", "a"),
            ("net", "passwor", "a"),
            ("net", &long, "a"),
            ("net", &long[..64], "a"),
            ("net", "password", ""),
            ("net", "password", "a,"),
            ("net", "password", "a b"),
            ("net", "password", "-a"),
            ("net", "password", "a..b"),
            ("net", "password", "10.0.0"),
            ("net", "password", "10.0.0.256"),
            ("net", "password", &long),
            ("net", "password", "a,b,c,d,e"),
        ] {
            assert!(check(ssid, password, names).is_some(), "{ssid} {names}");
        }
    }

    #[test]
    fn other_lines_are_not_requests() {
        for line in ["", "hello", "{}", "{\"setup\"", "https://10.0.0.1/mcp"] {
            assert!(Request::parse(line).is_none(), "{line}");
        }
        for line in ["{\"setup\":1}", "{\"setup\":{\"ssid\":\"net\"}}"] {
            assert!(Request::parse(line).unwrap().is_err(), "{line}");
        }
        let names: Result<String, _> = names("a,10.0.0.1")
            .map(|n| n.map(|n| std::format!("{n:?}")))
            .collect();
        assert_eq!(names.unwrap(), "Dns(\"a\")Address(10.0.0.1)");
    }
}
