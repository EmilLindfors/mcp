//! Framing for byte-stream transports (UART, RS-485, USB-CDC), SPEC §5:
//!
//! ```text
//! COBS( frame || crc16_be(frame) ) || 0x00
//! ```
//!
//! [`wrap`] produces wire bytes without an intermediate buffer, and
//! [`Deframer`] reassembles frames one byte at a time, decoding in place.

use crate::Error;
use crate::crc::crc16_update;

/// Upper bound on the wire size of a frame of `frame_len` bytes, including
/// the CRC trailer, COBS overhead and the `0x00` delimiter.
pub const fn max_wire_len(frame_len: usize) -> usize {
    let stuffed = frame_len + 2;
    stuffed + stuffed / 254 + 1 + 1
}

/// Incremental COBS encoder writing into a fixed buffer.
struct Encoder<'a> {
    out: &'a mut [u8],
    pos: usize,
    code_idx: usize,
    code: u8,
}

impl<'a> Encoder<'a> {
    fn new(out: &'a mut [u8]) -> Result<Self, Error> {
        *out.first_mut().ok_or(Error::BufferFull)? = 0;
        Ok(Encoder {
            out,
            pos: 1,
            code_idx: 0,
            code: 1,
        })
    }

    fn put(&mut self, b: u8) -> Result<(), Error> {
        *self.out.get_mut(self.pos).ok_or(Error::BufferFull)? = b;
        self.pos += 1;
        Ok(())
    }

    fn close_block(&mut self) -> Result<(), Error> {
        self.out[self.code_idx] = self.code;
        self.code_idx = self.pos;
        self.put(0)?;
        self.code = 1;
        Ok(())
    }

    fn push(&mut self, b: u8) -> Result<(), Error> {
        if b == 0 {
            self.close_block()
        } else {
            self.put(b)?;
            self.code += 1;
            if self.code == 0xFF {
                self.close_block()
            } else {
                Ok(())
            }
        }
    }

    fn finish(self) -> usize {
        self.out[self.code_idx] = self.code;
        self.pos
    }
}

/// COBS-encode `input` into `out` (no delimiter). Returns bytes written.
pub fn cobs_encode(input: &[u8], out: &mut [u8]) -> Result<usize, Error> {
    let mut enc = Encoder::new(out)?;
    for &b in input {
        enc.push(b)?;
    }
    Ok(enc.finish())
}

/// COBS-decode `buf` in place (no delimiter). Returns the decoded length.
pub fn cobs_decode_in_place(buf: &mut [u8]) -> Result<usize, Error> {
    let (mut i, mut o) = (0usize, 0usize);
    while i < buf.len() {
        let code = buf[i] as usize;
        if code == 0 || i + code > buf.len() {
            return Err(Error::Cobs);
        }
        buf.copy_within(i + 1..i + code, o);
        o += code - 1;
        i += code;
        if i < buf.len() && code != 0xFF {
            buf[o] = 0;
            o += 1;
        }
    }
    Ok(o)
}

/// Build the on-wire bytes for `frame`: `COBS(frame || crc16_be) || 0x00`.
pub fn wrap(frame: &[u8], out: &mut [u8]) -> Result<usize, Error> {
    let crc = crc16_update(0xFFFF, frame).to_be_bytes();
    let mut enc = Encoder::new(out)?;
    for &b in frame.iter().chain(crc.iter()) {
        enc.push(b)?;
    }
    let n = enc.finish();
    *out.get_mut(n).ok_or(Error::BufferFull)? = 0x00;
    Ok(n + 1)
}

/// Decode one wire-framed packet (delimiter already stripped) in place and
/// check its CRC. Returns the frame length (without CRC).
pub fn unwrap_in_place(buf: &mut [u8]) -> Result<usize, Error> {
    let n = cobs_decode_in_place(buf)?;
    if n < 2 {
        return Err(Error::Truncated);
    }
    let body = n - 2;
    let got = u16::from_be_bytes([buf[body], buf[body + 1]]);
    if crc16_update(0xFFFF, &buf[..body]) != got {
        return Err(Error::Crc);
    }
    Ok(body)
}

/// Reassembles frames from a byte stream.
///
/// `N` bounds the encoded packet size; longer packets are dropped and
/// reported once their delimiter arrives.
///
/// ```
/// use dcp_wire::cobs::{wrap, Deframer};
/// let mut wire = [0u8; 32];
/// let n = wrap(&[1, 2, 0, 3], &mut wire).unwrap();
/// let mut d = Deframer::<64>::new();
/// let mut got = None;
/// for &b in &wire[..n] {
///     if let Some(r) = d.push(b) { got = Some(r.unwrap().to_vec()); }
/// }
/// assert_eq!(got.unwrap(), [1, 2, 0, 3]);
/// ```
pub struct Deframer<const N: usize> {
    buf: [u8; N],
    len: usize,
    overflow: bool,
}

impl<const N: usize> Default for Deframer<N> {
    fn default() -> Self {
        Self::new()
    }
}

impl<const N: usize> Deframer<N> {
    /// An empty deframer.
    pub const fn new() -> Self {
        Deframer {
            buf: [0; N],
            len: 0,
            overflow: false,
        }
    }

    /// Feed one byte. Returns `Some` when a delimiter completes a packet:
    /// the decoded frame (CRC stripped) or why it was dropped.
    pub fn push(&mut self, byte: u8) -> Option<Result<&mut [u8], Error>> {
        if byte != 0 {
            if self.len < N {
                self.buf[self.len] = byte;
                self.len += 1;
            } else {
                self.overflow = true;
            }
            return None;
        }
        let (len, overflow) = (self.len, self.overflow);
        self.len = 0;
        self.overflow = false;
        if overflow {
            return Some(Err(Error::BufferFull));
        }
        if len == 0 {
            return None; // idle delimiters are allowed
        }
        Some(unwrap_in_place(&mut self.buf[..len]).map(|n| &mut self.buf[..n]))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn roundtrip(data: &[u8]) {
        let mut wire = [0u8; 1024];
        let n = wrap(data, &mut wire).unwrap();
        assert!(n <= max_wire_len(data.len()));
        assert!(!wire[..n - 1].contains(&0));
        let mut d = Deframer::<1024>::new();
        let mut out = None;
        for &b in &wire[..n] {
            if let Some(r) = d.push(b) {
                out = Some(r.unwrap().len());
            }
        }
        assert_eq!(out, Some(data.len()));
    }

    #[test]
    fn roundtrips_edge_lengths() {
        roundtrip(&[]);
        roundtrip(&[0]);
        roundtrip(&[0, 0, 0]);
        let ones = [1u8; 600];
        for n in [1, 252, 253, 254, 255, 256, 507, 508, 600] {
            roundtrip(&ones[..n]);
        }
    }

    #[test]
    fn crc_error_is_reported() {
        let mut wire = [0u8; 32];
        let n = wrap(&[1, 2, 3], &mut wire).unwrap();
        wire[2] ^= 0x40;
        let mut d = Deframer::<32>::new();
        let r: Option<Error> = wire[..n]
            .iter()
            .find_map(|&b| d.push(b).map(|r| r.err().unwrap()));
        assert_eq!(r, Some(Error::Crc));
    }

    #[test]
    fn overflow_resyncs() {
        let mut d = Deframer::<4>::new();
        for b in [1, 2, 3, 4, 5, 6] {
            assert!(d.push(b).is_none());
        }
        assert_eq!(d.push(0).map(|r| r.err()), Some(Some(Error::BufferFull)));
        let mut wire = [0u8; 8];
        let n = wrap(&[7], &mut wire).unwrap();
        let mut ok = false;
        for &b in &wire[..n] {
            if let Some(r) = d.push(b) {
                ok = r.unwrap() == [7];
            }
        }
        assert!(ok);
    }
}
