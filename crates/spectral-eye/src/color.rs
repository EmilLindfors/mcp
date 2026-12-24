//! From the reflectance of an object to its colour on a screen.

/// Channels that a white LED lights well enough, as places in a
/// [`Frame`](crate::Frame). Without the two broad ones, 450 and 555 nm, which would
/// make colours less exact.
pub(crate) const SEEN: [usize; 7] = [1, 3, 4, 5, 7, 8, 9];

/// How much each channel adds to linear red, green and blue. From the CIE 1931
/// observer in daylight (D65), with a straight line from one channel to the next.
/// White gives 1 for each.
const TO_RGB: [[f32; 3]; 7] = [
    [0.0526, -0.0555, 0.5044],
    [-0.0891, 0.0556, 0.5631],
    [-0.2788, 0.3830, 0.0304],
    [0.0862, 0.5133, -0.0603],
    [0.7653, 0.1372, -0.0323],
    [0.4115, -0.0282, -0.0048],
    [0.0524, -0.0054, -0.0004],
];

/// sRGB of an object with this reflectance. If it's brighter than white, it's shown
/// as bright as possible in the same hue.
pub(crate) fn srgb(reflectance: &[f32; 7]) -> [u8; 3] {
    let mut rgb = [0.0f32; 3];
    for (part, row) in reflectance.iter().zip(&TO_RGB) {
        for (sum, weight) in rgb.iter_mut().zip(row) {
            *sum += part * weight;
        }
    }
    let brightest = rgb.into_iter().fold(1.0, f32::max);
    rgb.map(|linear| encode(linear.max(0.0) / brightest))
}

fn encode(linear: f32) -> u8 {
    let value = if linear <= 0.003_130_8 {
        12.92 * linear
    } else {
        // To the power of 1 / 2.4.
        let r = twelfth_root(linear);
        1.055 * r * r * r * r * r - 0.055
    };
    (value * 255.0 + 0.5) as u8
}

/// Of a number from 0.003 to 1, since `core` has no powers of fractions.
fn twelfth_root(x: f32) -> f32 {
    let mut root = 1.0f32;
    for _ in 0..12 {
        let r2 = root * root;
        let r4 = r2 * r2;
        root -= (root - x / (r4 * r4 * r2 * root)) / 12.0;
    }
    root
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn greys_are_grey() {
        // Linear value and the sRGB value that belongs to it.
        for (linear, value) in [
            (0.0, 0),
            (0.003, 10),
            (0.0319, 50),
            (0.2159, 128),
            (0.5, 188),
            (1.0, 255),
        ] {
            assert_eq!(srgb(&[linear; 7]), [value; 3], "{linear}");
        }
    }

    #[test]
    fn closer_than_the_white_paper_is_still_white() {
        assert_eq!(srgb(&[4.0; 7]), [255; 3]);
    }
}
