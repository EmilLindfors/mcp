//! What the agent needs to know about a JPEG file, without decoding it.

/// A picture that arrived whole.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Whole {
    /// Without what follows the picture.
    pub len: usize,
    pub width: u16,
    pub height: u16,
}

/// Returns `None` if anything is missing. Then part of the picture would be grey or
/// wrong, and an agent could mistake that for what it sees.
pub(crate) fn check(data: &[u8]) -> Option<Whole> {
    let mut at = 2;
    if data.get(..at)? != [0xFF, 0xD8] {
        return None;
    }
    let (width, height) = loop {
        let [0xFF, marker, a, b] = *data.get(at..at + 4)? else {
            return None;
        };
        let len = usize::from(u16::from_be_bytes([a, b]));
        let segment = data.get(at + 4..at + 2 + len)?;
        match marker {
            // These three have other things in them.
            0xC4 | 0xC8 | 0xCC => {}
            0xC0..=0xCF => {
                let [_, h1, h2, w1, w2] = *segment.first_chunk()?;
                break (u16::from_be_bytes([w1, w2]), u16::from_be_bytes([h1, h2]));
            }
            // The picture starts, but nothing has said how large it is.
            0xDA => return None,
            _ => {}
        }
        at += 2 + len;
    };
    // The end. Within the picture, 0 follows each 0xFF. Cameras add some bytes.
    let end = data[at..].windows(2).rposition(|w| w == [0xFF, 0xD9])?;
    Some(Whole {
        len: at + end + 2,
        width,
        height,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const SMALL: [u8; 27] = [
        0xFF, 0xD8, 0xFF, 0xC4, 0, 4, 1, 2, // a table
        0xFF, 0xC0, 0, 7, 8, 1, 0xE0, 2, 0x80, // 640 x 480
        0xFF, 0xDA, 0, 2, 7, 0xFF, 0, 9, 0xFF, 0xD9,
    ];

    #[test]
    fn a_whole_picture() {
        let whole = Some(Whole {
            len: SMALL.len(),
            width: 640,
            height: 480,
        });
        assert_eq!(check(&SMALL), whole);
        assert_eq!(check(&[&SMALL[..], &[0; 9]].concat()), whole);
    }

    #[test]
    fn anything_else() {
        for len in 0..SMALL.len() {
            assert_eq!(check(&SMALL[..len]), None, "{len}");
            assert_eq!(check(&SMALL[len + 1..]), None, "{len}");
        }
        let mut long = SMALL;
        long[4] = 0xFF;
        assert_eq!(check(&long), None);
        // Without its size.
        assert_eq!(check(&[&SMALL[..8], &SMALL[17..]].concat()), None);
    }
}
