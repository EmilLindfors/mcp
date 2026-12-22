use core::fmt::{self, Write};

/// Short text, without an allocator.
#[derive(Debug, Clone, Copy)]
pub struct Line<const N: usize> {
    bytes: [u8; N],
    len: usize,
}

impl<const N: usize> Line<N> {
    /// Nothing yet.
    pub const fn empty() -> Self {
        Self {
            bytes: [0; N],
            len: 0,
        }
    }

    /// The text, or as much as fits.
    pub fn new(text: fmt::Arguments<'_>) -> Self {
        let mut line = Self::empty();
        let _ = line.write_fmt(text);
        line
    }

    /// An answer, up to its closing zero. Anything unreadable becomes `?`.
    pub fn from_answer(answer: &[u8]) -> Self {
        let mut line = Self::empty();
        for (to, from) in line.bytes.iter_mut().zip(answer) {
            if *from == 0 {
                break;
            }
            *to = match from {
                b' '..=b'~' => *from,
                _ => b'?',
            };
            line.len += 1;
        }
        line
    }

    /// The text.
    pub fn as_str(&self) -> &str {
        core::str::from_utf8(&self.bytes[..self.len]).unwrap_or("")
    }
}

impl<const N: usize> Write for Line<N> {
    fn write_str(&mut self, text: &str) -> fmt::Result {
        let to = self.bytes[self.len..].get_mut(..text.len());
        to.ok_or(fmt::Error)?.copy_from_slice(text.as_bytes());
        self.len += text.len();
        Ok(())
    }
}
