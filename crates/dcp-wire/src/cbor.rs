//! The CBOR subset DCP puts on the wire (SPEC §4.3).
//!
//! Bodies are always a single CBOR map with text keys. Values are integers,
//! floats, booleans and text strings. The writer emits the smallest encoding
//! for integers and always uses float64 for floats, which matches the
//! reference Bridge and the conformance suite. The reader is more lenient than
//! the SPEC requires: it accepts longer strings, half and single floats,
//! 64-bit integers and `null`, so hosts using a general CBOR library interoperate.
//!
//! Byte strings aren't part of DCP. `mcp-serial` sends pictures with them.

use crate::Error;

const MT_UINT: u8 = 0;
const MT_NINT: u8 = 1;
const MT_BYTES: u8 = 2;
const MT_TEXT: u8 = 3;
const MT_MAP: u8 = 5;
const MT_SIMPLE: u8 = 7;

/// Largest map the DCP subset allows (one-byte map header).
pub const MAX_ENTRIES: usize = 23;

/// A decoded CBOR value from a DCP map.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Value<'a> {
    /// Signed integer (CBOR major types 0 and 1).
    Int(i64),
    /// Floating-point number (half, single or double precision on the wire).
    Float(f64),
    /// Boolean.
    Bool(bool),
    /// UTF-8 text string, borrowed from the frame.
    Str(&'a str),
    /// Byte string, borrowed from the frame.
    Bytes(&'a [u8]),
    /// CBOR `null`.
    Null,
}

impl<'a> Value<'a> {
    /// The value as `f64`; integers are promoted.
    pub fn as_f64(&self) -> Option<f64> {
        match *self {
            Value::Float(f) => Some(f),
            Value::Int(i) => Some(i as f64),
            _ => None,
        }
    }

    /// The value as `i64`. Floats are not converted.
    pub fn as_i64(&self) -> Option<i64> {
        match *self {
            Value::Int(i) => Some(i),
            _ => None,
        }
    }

    /// The value as `bool`.
    pub fn as_bool(&self) -> Option<bool> {
        match *self {
            Value::Bool(b) => Some(b),
            _ => None,
        }
    }

    /// The value as `&str`.
    pub fn as_str(&self) -> Option<&'a str> {
        match *self {
            Value::Str(s) => Some(s),
            _ => None,
        }
    }

    /// The value as `&[u8]`. Text is not converted.
    pub fn as_bytes(&self) -> Option<&'a [u8]> {
        match *self {
            Value::Bytes(b) => Some(b),
            _ => None,
        }
    }
}

// --------------------------------------------------------------------------
// Writer

/// Builds a CBOR map into a caller-provided buffer.
///
/// ```
/// use dcp_wire::cbor::MapWriter;
/// let mut buf = [0u8; 32];
/// let mut m = MapWriter::new(&mut buf).unwrap();
/// m.float("level", 50.0).unwrap();
/// let n = m.finish();
/// assert_eq!(&buf[..n], &[0xa1, 0x65, b'l', b'e', b'v', b'e', b'l',
///                         0xfb, 0x40, 0x49, 0, 0, 0, 0, 0, 0]);
/// ```
pub struct MapWriter<'a> {
    buf: &'a mut [u8],
    len: usize,
    count: u8,
}

impl<'a> MapWriter<'a> {
    /// Start a map. Fails only if `buf` is empty.
    pub fn new(buf: &'a mut [u8]) -> Result<Self, Error> {
        let first = buf.first_mut().ok_or(Error::BufferFull)?;
        *first = MT_MAP << 5;
        Ok(MapWriter {
            buf,
            len: 1,
            count: 0,
        })
    }

    /// Number of entries written so far.
    pub fn len(&self) -> usize {
        self.count as usize
    }

    /// Whether no entries have been written.
    pub fn is_empty(&self) -> bool {
        self.count == 0
    }

    /// Add an integer entry.
    pub fn int(&mut self, key: &str, value: i64) -> Result<&mut Self, Error> {
        self.entry(key, |w| {
            if value >= 0 {
                w.head(MT_UINT, value as u64)
            } else {
                w.head(MT_NINT, (-1 - value) as u64)
            }
        })
    }

    /// Add a float entry (always float64, as the reference implementations do).
    pub fn float(&mut self, key: &str, value: f64) -> Result<&mut Self, Error> {
        self.entry(key, |w| {
            w.byte((MT_SIMPLE << 5) | 27)?;
            w.put(&value.to_bits().to_be_bytes())
        })
    }

    /// Add a boolean entry.
    pub fn bool(&mut self, key: &str, value: bool) -> Result<&mut Self, Error> {
        self.entry(key, |w| {
            w.byte((MT_SIMPLE << 5) | if value { 21 } else { 20 })
        })
    }

    /// Add a text-string entry.
    pub fn str(&mut self, key: &str, value: &str) -> Result<&mut Self, Error> {
        self.entry(key, |w| w.text(value))
    }

    /// Add a byte-string entry.
    pub fn bytes(&mut self, key: &str, value: &[u8]) -> Result<&mut Self, Error> {
        self.entry(key, |w| {
            w.head(MT_BYTES, value.len() as u64)?;
            w.put(value)
        })
    }

    /// Add an entry from a [`Value`].
    pub fn value(&mut self, key: &str, value: Value<'_>) -> Result<&mut Self, Error> {
        match value {
            Value::Int(i) => self.int(key, i),
            Value::Float(f) => self.float(key, f),
            Value::Bool(b) => self.bool(key, b),
            Value::Str(s) => self.str(key, s),
            Value::Bytes(b) => self.bytes(key, b),
            Value::Null => self.entry(key, |w| w.byte((MT_SIMPLE << 5) | 22)),
        }
    }

    /// Patch the map header and return the encoded length.
    pub fn finish(self) -> usize {
        self.buf[0] = (MT_MAP << 5) | self.count;
        self.len
    }

    fn entry(
        &mut self,
        key: &str,
        f: impl FnOnce(&mut Self) -> Result<(), Error>,
    ) -> Result<&mut Self, Error> {
        if self.count as usize >= MAX_ENTRIES {
            return Err(Error::TooManyEntries);
        }
        let rollback = self.len;
        let r = self.text(key).and_then(|()| f(self));
        if let Err(e) = r {
            self.len = rollback;
            return Err(e);
        }
        self.count += 1;
        Ok(self)
    }

    fn byte(&mut self, b: u8) -> Result<(), Error> {
        let slot = self.buf.get_mut(self.len).ok_or(Error::BufferFull)?;
        *slot = b;
        self.len += 1;
        Ok(())
    }

    fn put(&mut self, b: &[u8]) -> Result<(), Error> {
        let end = self.len + b.len();
        self.buf
            .get_mut(self.len..end)
            .ok_or(Error::BufferFull)?
            .copy_from_slice(b);
        self.len = end;
        Ok(())
    }

    fn text(&mut self, s: &str) -> Result<(), Error> {
        self.head(MT_TEXT, s.len() as u64)?;
        self.put(s.as_bytes())
    }

    fn head(&mut self, major: u8, arg: u64) -> Result<(), Error> {
        let m = major << 5;
        if arg < 24 {
            self.byte(m | arg as u8)
        } else if arg <= 0xff {
            self.put(&[m | 24, arg as u8])
        } else if arg <= 0xffff {
            self.byte(m | 25)?;
            self.put(&(arg as u16).to_be_bytes())
        } else if arg <= 0xffff_ffff {
            self.byte(m | 26)?;
            self.put(&(arg as u32).to_be_bytes())
        } else {
            self.byte(m | 27)?;
            self.put(&arg.to_be_bytes())
        }
    }
}

// --------------------------------------------------------------------------
// Reader

/// Zero-copy reader over a DCP map body. Iterates `(key, value)` pairs.
///
/// An empty body is treated as the empty map (SPEC §4, §8.3).
#[derive(Debug, Clone, Copy)]
pub struct MapReader<'a> {
    buf: &'a [u8],
    pos: usize,
    remaining: usize,
}

impl<'a> MapReader<'a> {
    /// Open a body. Returns [`Error::Cbor`] if it is not a definite-length map.
    pub fn new(body: &'a [u8]) -> Result<Self, Error> {
        if body.is_empty() {
            return Ok(MapReader {
                buf: body,
                pos: 0,
                remaining: 0,
            });
        }
        let mut pos = 0;
        let (major, arg) = read_head(body, &mut pos)?;
        if major != MT_MAP {
            return Err(Error::Cbor);
        }
        Ok(MapReader {
            buf: body,
            pos,
            remaining: arg as usize,
        })
    }

    /// Number of entries not yet read.
    pub fn remaining(&self) -> usize {
        self.remaining
    }

    /// Look up a key by scanning a copy of the reader.
    pub fn get(&self, key: &str) -> Result<Option<Value<'a>>, Error> {
        for entry in *self {
            let (k, v) = entry?;
            if k == key {
                return Ok(Some(v));
            }
        }
        Ok(None)
    }

    /// Check the whole map parses and nothing trails it.
    pub fn validate(&self) -> Result<(), Error> {
        let mut r = *self;
        for e in &mut r {
            e?;
        }
        if r.pos != self.buf.len() {
            Err(Error::Cbor)
        } else {
            Ok(())
        }
    }

    fn read_entry(&mut self) -> Result<(&'a str, Value<'a>), Error> {
        let key = match read_value(self.buf, &mut self.pos)? {
            Value::Str(s) => s,
            _ => return Err(Error::Cbor),
        };
        let value = read_value(self.buf, &mut self.pos)?;
        Ok((key, value))
    }
}

impl<'a> Iterator for MapReader<'a> {
    type Item = Result<(&'a str, Value<'a>), Error>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.remaining == 0 {
            return None;
        }
        self.remaining -= 1;
        let r = self.read_entry();
        if r.is_err() {
            self.remaining = 0;
        }
        Some(r)
    }
}

fn take<'a>(buf: &'a [u8], pos: &mut usize, n: usize) -> Result<&'a [u8], Error> {
    let end = pos.checked_add(n).ok_or(Error::Truncated)?;
    let s = buf.get(*pos..end).ok_or(Error::Truncated)?;
    *pos = end;
    Ok(s)
}

fn read_head(buf: &[u8], pos: &mut usize) -> Result<(u8, u64), Error> {
    let b = take(buf, pos, 1)?[0];
    let (major, info) = (b >> 5, b & 0x1f);
    let arg = match info {
        0..=23 => info as u64,
        24 => take(buf, pos, 1)?[0] as u64,
        25 => u16::from_be_bytes(take(buf, pos, 2)?.try_into().unwrap()) as u64,
        26 => u32::from_be_bytes(take(buf, pos, 4)?.try_into().unwrap()) as u64,
        27 => u64::from_be_bytes(take(buf, pos, 8)?.try_into().unwrap()),
        _ => return Err(Error::Cbor), // reserved or indefinite length
    };
    Ok((major, arg))
}

fn read_value<'a>(buf: &'a [u8], pos: &mut usize) -> Result<Value<'a>, Error> {
    let start = *pos;
    let first = *buf.get(start).ok_or(Error::Truncated)?;
    let (major, arg) = read_head(buf, pos)?;
    Ok(match major {
        MT_UINT => Value::Int(i64::try_from(arg).map_err(|_| Error::Cbor)?),
        MT_NINT => Value::Int(-1 - i64::try_from(arg).map_err(|_| Error::Cbor)?),
        MT_BYTES => Value::Bytes(take(
            buf,
            pos,
            usize::try_from(arg).map_err(|_| Error::Cbor)?,
        )?),
        MT_TEXT => {
            let bytes = take(buf, pos, usize::try_from(arg).map_err(|_| Error::Cbor)?)?;
            Value::Str(core::str::from_utf8(bytes).map_err(|_| Error::Utf8)?)
        }
        MT_SIMPLE => match first & 0x1f {
            20 => Value::Bool(false),
            21 => Value::Bool(true),
            22 => Value::Null,
            25 => Value::Float(f16_to_f64(arg as u16)),
            26 => Value::Float(f32::from_bits(arg as u32) as f64),
            27 => Value::Float(f64::from_bits(arg)),
            _ => return Err(Error::Cbor),
        },
        _ => return Err(Error::Cbor),
    })
}

/// Widen an IEEE-754 half to double with integer operations only, so MCUs
/// without an FPU don't link soft-float routines just to read a map.
fn f16_to_f64(h: u16) -> f64 {
    let sign = ((h as u64) & 0x8000) << 48;
    let exp = ((h >> 10) & 0x1f) as i64;
    let mut frac = (h & 0x3ff) as u64;
    let bits = match exp {
        0 if frac == 0 => sign,
        0 => {
            // Subnormal half: normalise into a double exponent.
            let mut e = -14i64;
            while frac & 0x400 == 0 {
                frac <<= 1;
                e -= 1;
            }
            sign | (((e + 1023) as u64) << 52) | ((frac & 0x3ff) << 42)
        }
        31 => sign | (0x7ff << 52) | (frac << 42),
        e => sign | (((e - 15 + 1023) as u64) << 52) | (frac << 42),
    };
    f64::from_bits(bits)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_body_is_empty_map() {
        assert_eq!(MapReader::new(&[]).unwrap().count(), 0);
        assert_eq!(MapReader::new(&[0xa0]).unwrap().count(), 0);
    }

    #[test]
    fn roundtrip_all_types() {
        let mut buf = [0u8; 64];
        let mut w = MapWriter::new(&mut buf).unwrap();
        w.int("a", -500)
            .unwrap()
            .float("b", 1.5)
            .unwrap()
            .bool("c", true)
            .unwrap();
        w.str("d", "hi").unwrap().bytes("e", &[0xff, 0]).unwrap();
        let n = w.finish();
        let r = MapReader::new(&buf[..n]).unwrap();
        r.validate().unwrap();
        assert_eq!(r.get("a").unwrap(), Some(Value::Int(-500)));
        assert_eq!(r.get("b").unwrap(), Some(Value::Float(1.5)));
        assert_eq!(r.get("c").unwrap(), Some(Value::Bool(true)));
        assert_eq!(r.get("d").unwrap(), Some(Value::Str("hi")));
        assert_eq!(r.get("e").unwrap(), Some(Value::Bytes(&[0xff, 0])));
        assert_eq!(r.get("zz").unwrap(), None);
    }

    #[test]
    fn writer_rolls_back_on_overflow() {
        let mut buf = [0u8; 8];
        let mut w = MapWriter::new(&mut buf).unwrap();
        w.int("ab", 1).unwrap();
        assert_eq!(w.str("long", "string").err(), Some(Error::BufferFull));
        let n = w.finish();
        let r = MapReader::new(&buf[..n]).unwrap();
        r.validate().unwrap();
        assert_eq!(r.count(), 1);
    }

    #[test]
    fn caps_entries_at_23() {
        let mut buf = [0u8; 256];
        let mut w = MapWriter::new(&mut buf).unwrap();
        for _ in 0..MAX_ENTRIES {
            w.int("k", 0).unwrap();
        }
        assert_eq!(w.int("k", 0).err(), Some(Error::TooManyEntries));
    }

    #[test]
    fn reads_half_and_single_floats() {
        // {"x": 1.5 as f16, "y": 0.25 as f32}
        let body = [
            0xa2, 0x61, b'x', 0xf9, 0x3e, 0x00, 0x61, b'y', 0xfa, 0x3e, 0x80, 0, 0,
        ];
        let r = MapReader::new(&body).unwrap();
        assert_eq!(r.get("x").unwrap(), Some(Value::Float(1.5)));
        assert_eq!(r.get("y").unwrap(), Some(Value::Float(0.25)));
    }

    #[test]
    fn half_float_edge_cases() {
        assert_eq!(f16_to_f64(0x0000), 0.0);
        assert!(f16_to_f64(0x8000).is_sign_negative());
        assert_eq!(f16_to_f64(0x0001), 5.960464477539063e-8); // smallest subnormal
        assert_eq!(f16_to_f64(0x03ff), 6.097555160522461e-5); // largest subnormal
        assert_eq!(f16_to_f64(0x0400), 6.103515625e-5); // smallest normal
        assert_eq!(f16_to_f64(0x7bff), 65504.0);
        assert_eq!(f16_to_f64(0xc400), -4.0);
        assert_eq!(f16_to_f64(0x7c00), f64::INFINITY);
        assert_eq!(f16_to_f64(0xfc00), f64::NEG_INFINITY);
        assert!(f16_to_f64(0x7e00).is_nan());
    }

    #[test]
    fn rejects_non_map_and_garbage() {
        assert_eq!(MapReader::new(&[0x01]).err(), Some(Error::Cbor));
        let r = MapReader::new(&[0xa1, 0x61]).unwrap();
        assert!(r.validate().is_err());
        // indefinite-length map
        assert_eq!(MapReader::new(&[0xbf]).err(), Some(Error::Cbor));
    }
}
