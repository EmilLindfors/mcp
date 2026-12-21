//! Colour maths without `libm`: everything here is plain arithmetic so it
//! builds for MCUs without an FPU library.

/// An 8-bit RGB output value, already scaled by brightness.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Rgb {
    /// Red.
    pub r: u8,
    /// Green.
    pub g: u8,
    /// Blue.
    pub b: u8,
}

impl Rgb {
    /// All channels off.
    pub const OFF: Rgb = Rgb { r: 0, g: 0, b: 0 };
    /// Full white.
    pub const WHITE: Rgb = Rgb {
        r: 255,
        g: 255,
        b: 255,
    };

    /// Relative luminance in `0.0..=1.0` (Rec. 709 weights, linear channels).
    pub fn luminance(&self) -> f64 {
        (0.2126 * self.r as f64 + 0.7152 * self.g as f64 + 0.0722 * self.b as f64) / 255.0
    }

    /// Linear interpolation, `t` in `0.0..=1.0`.
    pub fn lerp(self, to: Rgb, t: f64) -> Rgb {
        let t = t.clamp(0.0, 1.0);
        let mix = |a: u8, b: u8| to_u8(a as f64 + (b as f64 - a as f64) * t);
        Rgb {
            r: mix(self.r, to.r),
            g: mix(self.g, to.g),
            b: mix(self.b, to.b),
        }
    }

    /// Scale every channel by `f` in `0.0..=1.0`.
    pub fn scale(self, f: f64) -> Rgb {
        Rgb {
            r: to_u8(self.r as f64 * f),
            g: to_u8(self.g as f64 * f),
            b: to_u8(self.b as f64 * f),
        }
    }
}

fn to_u8(x: f64) -> u8 {
    // Round half up without f64::round (not in core).
    (x.clamp(0.0, 255.0) + 0.5) as u8
}

/// Hue (degrees), saturation and value (both `0..=1`) to RGB.
pub fn hsv(hue: f64, sat: f64, val: f64) -> Rgb {
    let h = if hue >= 360.0 { 0.0 } else { hue.max(0.0) } / 60.0;
    let sector = h as u32; // truncation = floor for h >= 0
    let frac = h - sector as f64;
    let c = val * sat;
    // x = c * (1 - |h mod 2 - 1|)
    let hm2 = (sector % 2) as f64 + frac;
    let x = c * (1.0 - (hm2 - 1.0).abs());
    let m = val - c;
    let (r, g, b) = match sector {
        0 => (c, x, 0.0),
        1 => (x, c, 0.0),
        2 => (0.0, c, x),
        3 => (0.0, x, c),
        4 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    Rgb {
        r: to_u8((r + m) * 255.0),
        g: to_u8((g + m) * 255.0),
        b: to_u8((b + m) * 255.0),
    }
}

/// Approximate white point for a colour temperature, interpolated from a
/// small table (no `ln`/`pow` needed). Range 2200–6500 K.
pub fn kelvin(k: u16) -> Rgb {
    const TABLE: [(u16, Rgb); 6] = [
        (
            2200,
            Rgb {
                r: 255,
                g: 147,
                b: 44,
            },
        ),
        (
            2700,
            Rgb {
                r: 255,
                g: 169,
                b: 87,
            },
        ),
        (
            3000,
            Rgb {
                r: 255,
                g: 180,
                b: 107,
            },
        ),
        (
            4000,
            Rgb {
                r: 255,
                g: 209,
                b: 163,
            },
        ),
        (
            5000,
            Rgb {
                r: 255,
                g: 228,
                b: 206,
            },
        ),
        (
            6500,
            Rgb {
                r: 255,
                g: 249,
                b: 253,
            },
        ),
    ];
    if k <= TABLE[0].0 {
        return TABLE[0].1;
    }
    for w in TABLE.windows(2) {
        let ((k0, c0), (k1, c1)) = (w[0], w[1]);
        if k <= k1 {
            return c0.lerp(c1, (k - k0) as f64 / (k1 - k0) as f64);
        }
    }
    TABLE[TABLE.len() - 1].1
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn primaries() {
        assert_eq!(hsv(0.0, 1.0, 1.0), Rgb { r: 255, g: 0, b: 0 });
        assert_eq!(hsv(120.0, 1.0, 1.0), Rgb { r: 0, g: 255, b: 0 });
        assert_eq!(hsv(240.0, 1.0, 1.0), Rgb { r: 0, g: 0, b: 255 });
        assert_eq!(
            hsv(60.0, 1.0, 1.0),
            Rgb {
                r: 255,
                g: 255,
                b: 0
            }
        );
        assert_eq!(hsv(300.0, 0.0, 1.0), Rgb::WHITE);
        assert_eq!(hsv(359.9, 1.0, 0.5).r, 128);
    }

    #[test]
    fn kelvin_endpoints_and_midpoint() {
        assert_eq!(
            kelvin(2200),
            Rgb {
                r: 255,
                g: 147,
                b: 44
            }
        );
        assert_eq!(
            kelvin(6500),
            Rgb {
                r: 255,
                g: 249,
                b: 253
            }
        );
        assert_eq!(
            kelvin(4500),
            Rgb {
                r: 255,
                g: 219,
                b: 185
            }
        );
        assert!(kelvin(2700).luminance() < kelvin(6500).luminance());
    }
}
