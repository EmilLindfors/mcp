//! Reads JSON in place, without copying or allocating.
//!
//! [`Json::parse`] checks the whole text once. After that, a value is just the
//! part of the text it was written in, and looking something up scans for it.
//! That suits short messages.

use mcp_device::ArgValue;

/// Deepest nesting accepted. Bounds the stack that [`Json::parse`] uses.
pub const MAX_DEPTH: usize = 32;

/// Most members accepted, in all objects together. Bounds the time to compare
/// their names, during which a device does nothing else, and the stack for it:
/// 512 bytes on a 32-bit chip.
pub const MAX_MEMBERS: usize = 64;

/// The text isn't JSON, exceeds [`MAX_DEPTH`] or [`MAX_MEMBERS`], or has an object
/// with two members of the same name. The last one could hide a contradiction,
/// such as `dryRun` given as both `true` and `false`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Invalid;

/// One JSON value.
#[derive(Debug, Clone, Copy)]
pub struct Json<'a>(&'a str);

impl<'a> Json<'a> {
    /// Check `text` and return the value in it.
    pub fn parse(text: &'a str) -> Result<Self, Invalid> {
        let mut scan = Scan::new(text, 0);
        scan.space();
        let start = scan.pos;
        let mut names = Names {
            open: [""; MAX_MEMBERS],
            len: 0,
            seen: 0,
        };
        scan.value(0, Some(&mut names))?;
        let value = &text[start..scan.pos];
        scan.space();
        if scan.pos == text.len() {
            Ok(Json(value))
        } else {
            Err(Invalid)
        }
    }

    /// The value as it was written.
    pub fn raw(self) -> &'a str {
        self.0
    }

    /// Whether this is an object.
    pub fn is_object(self) -> bool {
        self.0.starts_with('{')
    }

    /// Whether this is `null`.
    pub fn is_null(self) -> bool {
        self.0 == "null"
    }

    /// The value of a boolean.
    pub fn as_bool(self) -> Option<bool> {
        match self.0 {
            "true" => Some(true),
            "false" => Some(false),
            _ => None,
        }
    }

    /// The content of a string.
    pub fn as_text(self) -> Option<Text<'a>> {
        let inner = self.0.strip_prefix('"')?;
        Some(Text(inner.strip_suffix('"')?))
    }

    /// The value of a number. One that doesn't fit an `i64` is a float.
    pub fn as_number(self) -> Option<ArgValue<'a>> {
        if !self.0.starts_with(|c: char| c == '-' || c.is_ascii_digit()) {
            return None;
        }
        if let Ok(i) = self.0.parse() {
            return Some(ArgValue::Int(i));
        }
        self.0.parse().ok().map(ArgValue::Number)
    }

    /// The members of an object, in order. Empty for any other value.
    pub fn members(self) -> Members<'a> {
        let pos = if self.is_object() { 1 } else { self.0.len() };
        Members(Scan::new(self.0, pos))
    }

    /// A member of an object.
    pub fn get(self, name: &str) -> Option<Json<'a>> {
        self.members().find(|(n, _)| *n == *name).map(|(_, v)| v)
    }
}

/// The content of a string, still with its escapes.
#[derive(Debug, Clone, Copy)]
pub struct Text<'a>(&'a str);

impl<'a> Text<'a> {
    /// The content as it was written. Between quotes it's valid JSON.
    pub fn raw(self) -> &'a str {
        self.0
    }

    /// The characters it stands for.
    pub fn chars(self) -> impl Iterator<Item = char> + 'a {
        let mut raw = self.0.chars();
        core::iter::from_fn(move || {
            let c = raw.next()?;
            if c != '\\' {
                return Some(c);
            }
            Some(match raw.next()? {
                'n' => '\n',
                'r' => '\r',
                't' => '\t',
                'b' => '\u{8}',
                'f' => '\u{c}',
                'u' => {
                    let mut unit = || (0..4).fold(0, |n, _| n << 4 | hex(raw.next()));
                    let mut code = unit();
                    if (0xd800..0xdc00).contains(&code) {
                        // `parse` has checked that `\u` and the other half follow.
                        raw.next();
                        raw.next();
                        let mut unit = || (0..4).fold(0, |n, _| n << 4 | hex(raw.next()));
                        code = 0x10000 + ((code - 0xd800) << 10) + (unit() & 0x3ff);
                    }
                    char::from_u32(code).unwrap_or(char::REPLACEMENT_CHARACTER)
                }
                c => c,
            })
        })
    }
}

fn hex(c: Option<char>) -> u32 {
    c.and_then(|c| c.to_digit(16)).unwrap_or(0)
}

impl PartialEq<str> for Text<'_> {
    fn eq(&self, other: &str) -> bool {
        self.chars().eq(other.chars())
    }
}

/// Iterator over the members of an object.
#[derive(Debug, Clone)]
pub struct Members<'a>(Scan<'a>);

impl<'a> Iterator for Members<'a> {
    type Item = (Text<'a>, Json<'a>);

    fn next(&mut self) -> Option<Self::Item> {
        let scan = &mut self.0;
        scan.space();
        if scan.eat(b',') {
            scan.space();
        }
        let start = scan.pos;
        scan.string().ok()?;
        let name = Text(&scan.text[start + 1..scan.pos - 1]);
        scan.space();
        scan.expect(b':').ok()?;
        scan.space();
        let start = scan.pos;
        scan.value(0, None).ok()?;
        Some((name, Json(&scan.text[start..scan.pos])))
    }
}

#[derive(Debug, Clone)]
struct Scan<'a> {
    text: &'a str,
    pos: usize,
}

/// The names in the objects that are being read.
struct Names<'a> {
    open: [&'a str; MAX_MEMBERS],
    len: usize,
    /// Including those in objects that have ended.
    seen: usize,
}

impl<'a> Names<'a> {
    /// Add a name to the object whose names start at `first`.
    fn add(&mut self, name: &'a str, first: usize) -> Result<(), Invalid> {
        let repeated = self.open[first..self.len]
            .iter()
            .any(|earlier| Text(earlier).chars().eq(Text(name).chars()));
        if repeated || self.seen == MAX_MEMBERS {
            return Err(Invalid);
        }
        self.open[self.len] = name;
        self.len += 1;
        self.seen += 1;
        Ok(())
    }
}

impl<'a> Scan<'a> {
    fn new(text: &'a str, pos: usize) -> Self {
        Self { text, pos }
    }

    fn peek(&self) -> Option<u8> {
        self.text.as_bytes().get(self.pos).copied()
    }

    fn eat(&mut self, byte: u8) -> bool {
        let found = self.peek() == Some(byte);
        self.pos += usize::from(found);
        found
    }

    fn expect(&mut self, byte: u8) -> Result<(), Invalid> {
        if self.eat(byte) { Ok(()) } else { Err(Invalid) }
    }

    fn space(&mut self) {
        while let Some(b' ' | b'\t' | b'\n' | b'\r') = self.peek() {
            self.pos += 1;
        }
    }

    /// Step over one value. With `names`, also check that none is repeated.
    fn value(&mut self, depth: usize, mut names: Option<&mut Names<'a>>) -> Result<(), Invalid> {
        if depth > MAX_DEPTH {
            return Err(Invalid);
        }
        match self.peek().ok_or(Invalid)? {
            b'{' => self.object(depth, names),
            b'[' => {
                self.pos += 1;
                self.space();
                if self.eat(b']') {
                    return Ok(());
                }
                loop {
                    self.space();
                    self.value(depth + 1, names.as_deref_mut())?;
                    self.space();
                    if !self.eat(b',') {
                        return self.expect(b']');
                    }
                }
            }
            b'"' => self.string(),
            b't' => self.word("true"),
            b'f' => self.word("false"),
            b'n' => self.word("null"),
            _ => self.number(),
        }
    }

    fn object(&mut self, depth: usize, mut names: Option<&mut Names<'a>>) -> Result<(), Invalid> {
        self.pos += 1;
        self.space();
        if self.eat(b'}') {
            return Ok(());
        }
        let first = names.as_ref().map_or(0, |names| names.len);
        loop {
            self.space();
            let start = self.pos;
            self.string()?;
            if let Some(names) = names.as_deref_mut() {
                names.add(&self.text[start + 1..self.pos - 1], first)?;
            }
            self.space();
            self.expect(b':')?;
            self.space();
            self.value(depth + 1, names.as_deref_mut())?;
            self.space();
            if !self.eat(b',') {
                break;
            }
        }
        if let Some(names) = names {
            names.len = first;
        }
        self.expect(b'}')
    }

    fn word(&mut self, word: &str) -> Result<(), Invalid> {
        if !self.text.as_bytes()[self.pos..].starts_with(word.as_bytes()) {
            return Err(Invalid);
        }
        self.pos += word.len();
        Ok(())
    }

    fn string(&mut self) -> Result<(), Invalid> {
        self.expect(b'"')?;
        loop {
            let byte = self.peek().ok_or(Invalid)?;
            self.pos += 1;
            match byte {
                b'"' => return Ok(()),
                b'\\' => self.escape()?,
                0..0x20 => return Err(Invalid),
                _ => {}
            }
        }
    }

    fn escape(&mut self) -> Result<(), Invalid> {
        let byte = self.peek().ok_or(Invalid)?;
        self.pos += 1;
        match byte {
            b'"' | b'\\' | b'/' | b'b' | b'f' | b'n' | b'r' | b't' => Ok(()),
            b'u' => match self.unit()? {
                // Half a character needs the other half.
                0xd800..0xdc00 => {
                    self.expect(b'\\')?;
                    self.expect(b'u')?;
                    match self.unit()? {
                        0xdc00..0xe000 => Ok(()),
                        _ => Err(Invalid),
                    }
                }
                0xdc00..0xe000 => Err(Invalid),
                _ => Ok(()),
            },
            _ => Err(Invalid),
        }
    }

    fn unit(&mut self) -> Result<u32, Invalid> {
        let mut unit = 0;
        for _ in 0..4 {
            let digit = self.peek().and_then(|b| char::from(b).to_digit(16));
            unit = unit << 4 | digit.ok_or(Invalid)?;
            self.pos += 1;
        }
        Ok(unit)
    }

    fn digits(&mut self) -> Result<(), Invalid> {
        let start = self.pos;
        while let Some(b'0'..=b'9') = self.peek() {
            self.pos += 1;
        }
        if self.pos == start {
            return Err(Invalid);
        }
        Ok(())
    }

    fn number(&mut self) -> Result<(), Invalid> {
        self.eat(b'-');
        if !self.eat(b'0') {
            self.digits()?;
        }
        if self.eat(b'.') {
            self.digits()?;
        }
        if self.eat(b'e') || self.eat(b'E') {
            let _ = self.eat(b'+') || self.eat(b'-');
            self.digits()?;
        }
        Ok(())
    }
}
