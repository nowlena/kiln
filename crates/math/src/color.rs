//! Colour: [`Color`] (8-bit sRGB with alpha, for storing and drawing) and
//! [`LinearRgba`] (linear `f32`, for doing maths on colour). See
//! docs/DECISIONS.md D14 and D38.

use crate::color_tables::{LINEAR_THRESHOLD_BITS, SRGB_TO_LINEAR_BITS};

/// An 8-bit sRGB colour with alpha, packed as `0xAARRGGBB`: compact, for
/// storing, naming and drawing colours. The 2D drawing calls take this.
///
/// The channels are sRGB-encoded (the way image files and colour pickers
/// store them), so blending or lighting maths on them directly gives wrong
/// results: convert to [`LinearRgba`] for that. Alpha is linear (0 is fully
/// transparent, 255 opaque) and not premultiplied.
///
/// In memory (little-endian) the bytes are blue, green, red, alpha: the
/// order of the common `Bgra8` texture formats.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, Hash)]
#[repr(transparent)]
pub struct Color(pub u32);

impl Color {
    /// Fully transparent black.
    pub const TRANSPARENT: Color = Color::rgba(0, 0, 0, 0);
    /// Black.
    pub const BLACK: Color = Color::rgb(0, 0, 0);
    /// White.
    pub const WHITE: Color = Color::rgb(255, 255, 255);
    /// Red.
    pub const RED: Color = Color::rgb(255, 0, 0);
    /// Green.
    pub const GREEN: Color = Color::rgb(0, 255, 0);
    /// Blue.
    pub const BLUE: Color = Color::rgb(0, 0, 255);
    /// Yellow.
    pub const YELLOW: Color = Color::rgb(255, 255, 0);
    /// Cyan.
    pub const CYAN: Color = Color::rgb(0, 255, 255);
    /// Magenta.
    pub const MAGENTA: Color = Color::rgb(255, 0, 255);
    /// Mid grey.
    pub const GRAY: Color = Color::rgb(128, 128, 128);

    /// An opaque colour from red, green and blue (0–255 each, sRGB).
    #[inline]
    #[must_use]
    pub const fn rgb(r: u8, g: u8, b: u8) -> Color {
        Color::rgba(r, g, b, 255)
    }

    /// A colour from red, green, blue (sRGB) and alpha, 0–255 each.
    #[inline]
    #[must_use]
    pub const fn rgba(r: u8, g: u8, b: u8, a: u8) -> Color {
        Color(((a as u32) << 24) | ((r as u32) << 16) | ((g as u32) << 8) | b as u32)
    }

    /// The red channel.
    #[inline]
    #[must_use]
    pub const fn r(self) -> u8 {
        (self.0 >> 16) as u8
    }

    /// The green channel.
    #[inline]
    #[must_use]
    pub const fn g(self) -> u8 {
        (self.0 >> 8) as u8
    }

    /// The blue channel.
    #[inline]
    #[must_use]
    pub const fn b(self) -> u8 {
        self.0 as u8
    }

    /// The alpha channel: 0 transparent, 255 opaque.
    #[inline]
    #[must_use]
    pub const fn a(self) -> u8 {
        (self.0 >> 24) as u8
    }

    /// The same colour with alpha `a`.
    #[inline]
    #[must_use]
    pub const fn with_alpha(self, a: u8) -> Color {
        Color((self.0 & 0x00FF_FFFF) | ((a as u32) << 24))
    }

    /// The colour in linear `f32`, exactly (a table lookup per channel).
    #[inline]
    #[must_use]
    pub fn to_linear(self) -> LinearRgba {
        LinearRgba::from(self)
    }
}

/// `SRGB_TO_LINEAR[i]`: sRGB byte `i` as a linear value (D38).
const SRGB_TO_LINEAR: [f32; 256] = {
    let mut t = [0.0; 256];
    let mut i = 0;
    while i < 256 {
        t[i] = f32::from_bits(SRGB_TO_LINEAR_BITS[i]);
        i += 1;
    }
    t
};

/// `LINEAR_THRESHOLDS[k]`: the smallest linear value that encodes as sRGB
/// byte `k + 1` (D38).
const LINEAR_THRESHOLDS: [f32; 255] = {
    let mut t = [0.0; 255];
    let mut i = 0;
    while i < 255 {
        t[i] = f32::from_bits(LINEAR_THRESHOLD_BITS[i]);
        i += 1;
    }
    t
};

/// sRGB byte `c` as a linear value, exactly. The inverse of
/// [`linear_to_srgb8`] for every byte.
#[inline]
#[must_use]
pub fn srgb8_to_linear(c: u8) -> f32 {
    SRGB_TO_LINEAR[usize::from(c)]
}

/// A linear value as the nearest sRGB byte: exactly what the sRGB formula
/// rounded to the nearest byte gives, on every platform, without `powf`
/// (D38). Values below 0 (and NaN) give 0; above 1, 255.
///
/// A binary search over the 255 points where the byte changes: 8
/// comparisons, about 1.7 ns, faster than `powf`.
#[inline]
#[must_use]
pub fn linear_to_srgb8(l: f32) -> u8 {
    // NaN fails `l > 0.0`, so it becomes 0.
    let l = if l > 0.0 { l.min(1.0) } else { 0.0 };
    let mut base = 0usize;
    let mut size = LINEAR_THRESHOLDS.len();
    while size > 1 {
        let half = size / 2;
        if LINEAR_THRESHOLDS[base + half] <= l {
            base += half;
        }
        size -= half;
    }
    #[allow(
        clippy::cast_possible_truncation,
        reason = "base < 255, so this is at most 255"
    )]
    let byte = (base + usize::from(LINEAR_THRESHOLDS[base] <= l)) as u8;
    byte
}

/// A colour in linear `f32` RGBA, for maths on colour: blending, fading,
/// lighting. Alpha is straight (not premultiplied), 0 to 1.
///
/// Channels are usually 0 to 1, but may go above 1 (bright light) while
/// doing maths; [`to_color`](LinearRgba::to_color) clamps.
#[derive(Clone, Copy, Debug, PartialEq, Default)]
#[repr(C)]
pub struct LinearRgba {
    /// Red, linear.
    pub r: f32,
    /// Green, linear.
    pub g: f32,
    /// Blue, linear.
    pub b: f32,
    /// Alpha: 0 transparent, 1 opaque.
    pub a: f32,
}

const _: () = assert!(size_of::<LinearRgba>() == 16);

impl LinearRgba {
    /// Fully transparent black.
    pub const TRANSPARENT: LinearRgba = LinearRgba::new(0.0, 0.0, 0.0, 0.0);
    /// Black.
    pub const BLACK: LinearRgba = LinearRgba::rgb(0.0, 0.0, 0.0);
    /// White.
    pub const WHITE: LinearRgba = LinearRgba::rgb(1.0, 1.0, 1.0);

    /// A colour from linear red, green, blue and alpha.
    #[inline]
    #[must_use]
    pub const fn new(r: f32, g: f32, b: f32, a: f32) -> LinearRgba {
        LinearRgba { r, g, b, a }
    }

    /// An opaque colour from linear red, green and blue.
    #[inline]
    #[must_use]
    pub const fn rgb(r: f32, g: f32, b: f32) -> LinearRgba {
        LinearRgba::new(r, g, b, 1.0)
    }

    /// The same colour with alpha `a`.
    #[inline]
    #[must_use]
    pub const fn with_alpha(self, a: f32) -> LinearRgba {
        LinearRgba::new(self.r, self.g, self.b, a)
    }

    /// `self` at `t = 0`, `other` at `t = 1`, mixed in linear space (the
    /// physically right way to blend colours).
    #[inline]
    #[must_use]
    pub fn lerp(self, other: LinearRgba, t: f32) -> LinearRgba {
        LinearRgba::new(
            self.r + (other.r - self.r) * t,
            self.g + (other.g - self.g) * t,
            self.b + (other.b - self.b) * t,
            self.a + (other.a - self.a) * t,
        )
    }

    /// `[r, g, b, a]`.
    #[inline]
    #[must_use]
    pub const fn to_array(self) -> [f32; 4] {
        [self.r, self.g, self.b, self.a]
    }

    /// The nearest 8-bit sRGB [`Color`], exactly rounded per channel and the
    /// same on every platform (D38). Channels are clamped to 0..1.
    #[inline]
    #[must_use]
    pub fn to_color(self) -> Color {
        Color::rgba(
            linear_to_srgb8(self.r),
            linear_to_srgb8(self.g),
            linear_to_srgb8(self.b),
            unorm8(self.a),
        )
    }
}

/// 0..1 to 0..255, rounded to nearest (no sRGB curve: alpha is linear).
#[inline]
fn unorm8(v: f32) -> u8 {
    let v = if v > 0.0 { v.min(1.0) } else { 0.0 };
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "v is clamped to 0..1, so the result is 0..=255"
    )]
    let byte = (v * 255.0 + 0.5) as u8;
    byte
}

impl From<Color> for LinearRgba {
    /// Exact: a table lookup per colour channel, alpha divided by 255.
    #[inline]
    fn from(c: Color) -> LinearRgba {
        LinearRgba::new(
            srgb8_to_linear(c.r()),
            srgb8_to_linear(c.g()),
            srgb8_to_linear(c.b()),
            f32::from(c.a()) / 255.0,
        )
    }
}

impl From<[f32; 4]> for LinearRgba {
    #[inline]
    fn from([r, g, b, a]: [f32; 4]) -> LinearRgba {
        LinearRgba::new(r, g, b, a)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Rng;

    // The reference formulas, in f64. Tests only: `powf` isn't
    // bit-identical across platforms, which is why the code uses tables.
    #[allow(clippy::disallowed_methods, reason = "reference values for the tables")]
    fn srgb_to_linear_f64(c: f64) -> f64 {
        if c <= 0.04045 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        }
    }

    /// The smallest f32 at or above `t`.
    #[allow(clippy::cast_possible_truncation, reason = "rounded, then corrected")]
    fn f32_at_or_above(t: f64) -> f32 {
        let mut f = t as f32;
        if f64::from(f) < t {
            f = f32::from_bits(f.to_bits() + 1);
        }
        while f > 0.0 && f64::from(f32::from_bits(f.to_bits() - 1)) >= t {
            f = f32::from_bits(f.to_bits() - 1);
        }
        f
    }

    #[test]
    fn packing() {
        let c = Color::rgb(0x12, 0x34, 0x56);
        assert_eq!(c.0, 0xFF12_3456);
        assert_eq!((c.r(), c.g(), c.b(), c.a()), (0x12, 0x34, 0x56, 0xFF));
        assert_eq!(Color::WHITE.0, 0xFFFF_FFFF);
        assert_eq!(Color::TRANSPARENT.0, 0);
        let half = c.with_alpha(0x80);
        assert_eq!(half.0, 0x8012_3456);
        assert_eq!(Color::rgba(1, 2, 3, 4).0.to_le_bytes(), [3, 2, 1, 4]);
    }

    #[test]
    #[allow(clippy::cast_possible_truncation, reason = "nearest f32, as generated")]
    fn tables_match_the_formula() {
        for (i, &v) in SRGB_TO_LINEAR.iter().enumerate() {
            let want = srgb_to_linear_f64(i as f64 / 255.0) as f32;
            assert_eq!(v, want, "sRGB {i}");
        }
        for (k, &t) in LINEAR_THRESHOLDS.iter().enumerate() {
            let want = f32_at_or_above(srgb_to_linear_f64((k as f64 + 0.5) / 255.0));
            assert_eq!(t, want, "threshold {k}");
        }
        assert!(LINEAR_THRESHOLDS.windows(2).all(|w| w[0] < w[1]));
    }

    #[test]
    fn thresholds_are_where_the_byte_changes() {
        // Together with the thresholds being right (above) and increasing,
        // this proves the search exact for every input.
        for (k, &t) in LINEAR_THRESHOLDS.iter().enumerate() {
            let below = f32::from_bits(t.to_bits() - 1);
            assert_eq!(usize::from(linear_to_srgb8(below)), k, "just below {k}");
            assert_eq!(usize::from(linear_to_srgb8(t)), k + 1, "at {k}");
        }
    }

    #[test]
    fn round_trips_every_byte() {
        for i in 0..=255u8 {
            assert_eq!(linear_to_srgb8(srgb8_to_linear(i)), i);
            let c = Color::rgba(i, 255 - i, i / 2, i);
            assert_eq!(c.to_linear().to_color(), c);
        }
    }

    #[test]
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "a rounded 0..=255 value"
    )]
    fn random_values_match_the_formula() {
        #[allow(clippy::disallowed_methods, reason = "the reference")]
        fn reference(l: f32) -> u8 {
            let l = f64::from(l).clamp(0.0, 1.0);
            let s = if l <= 0.003_130_8 {
                l * 12.92
            } else {
                1.055 * l.powf(1.0 / 2.4) - 0.055
            };
            (s * 255.0).round() as u8
        }
        let mut rng = Rng::new(38);
        for _ in 0..100_000 {
            let l = rng.next_f32();
            assert_eq!(linear_to_srgb8(l), reference(l), "{l}");
        }
    }

    #[test]
    fn out_of_range() {
        assert_eq!(linear_to_srgb8(-1.0), 0);
        assert_eq!(linear_to_srgb8(f32::NAN), 0);
        assert_eq!(linear_to_srgb8(2.0), 255);
        assert_eq!(linear_to_srgb8(f32::INFINITY), 255);
        let c = LinearRgba::new(4.0, -1.0, 0.5, 1.5).to_color();
        assert_eq!((c.r(), c.g(), c.a()), (255, 0, 255));
    }

    #[test]
    fn lerp_and_alpha() {
        let mid = LinearRgba::BLACK.lerp(LinearRgba::WHITE, 0.5);
        assert_eq!(mid, LinearRgba::new(0.5, 0.5, 0.5, 1.0));
        // Linear 0.5 is sRGB 188, not 128: the reason colour maths is linear.
        assert_eq!(mid.to_color(), Color::rgb(188, 188, 188));
        assert_eq!(Color::RED.with_alpha(51).to_linear().a, 0.2);
    }
}
