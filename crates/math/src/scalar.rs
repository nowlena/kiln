//! Scalar functions: deterministic trigonometry and interpolation helpers.
//!
//! # Why kiln has its own `sin` and `cos`
//! `+ - * /` and `sqrt` give bit-identical results on every platform (IEEE
//! 754 requires it). `f32::sin` and friends do not: they call the operating
//! system's math library, which differs in the last bit between Linux, macOS,
//! Windows and the web. A replay or a networked game that uses them can drift
//! apart across machines.
//!
//! These versions use only `+ - *` and rounding, so they give the same bits
//! everywhere. Measured on a Ryzen 9800X3D (see docs/DECISIONS.md): about
//! 3x faster than `std` in loops (the compiler vectorizes them), about 15%
//! slower for a single call, and at most ~1.7 ulp (units in the last place)
//! from the exact answer, against ~0.6 for `std`. That is far below anything
//! visible.
//!
//! The workspace's `clippy.toml` bans the `std` versions so they can't creep
//! back in.

/// Sine and cosine of `x` (radians), computed together.
///
/// Bit-identical on every platform, and accurate for every finite `x`:
/// within 2 ulp up to 12,288 rad, and with an exact range reduction
/// beyond it, so even `sin_cos(1e30)` is within 2.5e-7 of the true value
/// (D90). Infinity and NaN give NaN.
///
/// The check for a large angle is a branch, so a loop of `sin_cos` calls
/// doesn't vectorize (2.8 ns an angle against 0.58 on the 9800X3D,
/// D90). A hot loop over angles the game keeps small (wrapped into
/// ±12,288) can call [`sin_cos_fast`]: the same bits, vectorized.
///
/// ```
/// let (s, c) = kiln_math::sin_cos(std::f32::consts::FRAC_PI_2);
/// assert!((s - 1.0).abs() < 1e-6 && c.abs() < 1e-6);
/// ```
#[inline]
#[must_use]
pub fn sin_cos(x: f32) -> (f32, f32) {
    // Beyond the limit the fast reduction lost accuracy fast (R6: 0.8%
    // off at 131,072 rad, results above 1 from ~3.3e7): those go to the
    // exact, slower reduction. Below it, the result is unchanged since
    // D6, bit for bit.
    if x.abs() > FAST_LIMIT {
        return sin_cos_large(x);
    }
    sin_cos_fast_unchecked(x)
}

/// [`sin_cos`] for `|x|` up to 12,288 rad, with no check for larger
/// angles: the same bits as `sin_cos` there, and a loop of calls
/// vectorizes (0.58 ns an angle against 2.8, D90). Keep the angles
/// wrapped (`angle % TAU` each tick, say).
///
/// Debug builds panic beyond the limit; release builds give results that
/// grow wrong beyond it (0.8% off at 131,072 rad, past 1 from ~3.3e7).
///
/// ```
/// let (s, c) = kiln_math::sin_cos_fast(1.0);
/// assert_eq!((s, c), kiln_math::sin_cos(1.0));
/// ```
#[inline]
#[must_use]
pub fn sin_cos_fast(x: f32) -> (f32, f32) {
    debug_assert!(
        x.is_nan() || x.abs() <= FAST_LIMIT,
        "sin_cos_fast({x}): beyond 12,288 rad, use sin_cos (or wrap the angle)"
    );
    sin_cos_fast_unchecked(x)
}

/// The fast path: exact reduction while k < 2^13.
#[inline(always)]
fn sin_cos_fast_unchecked(x: f32) -> (f32, f32) {
    // 1. Range reduction: write x = k * (pi/2) + r with |r| <= pi/4.
    //    pi/2 is split into three parts (Cody-Waite) so `k * part` is exact
    //    and r keeps its precision.
    const PIO2_HI: f32 = 1.570_312_5;
    const PIO2_MID: f32 = 4.837_513e-4;
    const PIO2_LO: f32 = 7.549_79e-8;
    let k = (x * core::f32::consts::FRAC_2_PI).round();
    let r = ((x - k * PIO2_HI) - k * PIO2_MID) - k * PIO2_LO;
    let (s, c) = polynomials(r);
    quadrant(s, c, k as i32 as u32)
}

/// Where [`sin_cos`]'s fast path ends: `|x|` above it is reduced exactly.
/// Below it `k * PIO2_MID` is exact (k < 2^13), so the reduction is as
/// good as the polynomials (the review measured > 2 ulp from 12,288).
const FAST_LIMIT: f32 = 12_288.0;

/// Sine and cosine of `r` in [-pi/4, pi/4].
#[inline(always)]
fn polynomials(r: f32) -> (f32, f32) {
    // Coefficients from the Cephes library's sinf/cosf.
    let z = r * r;
    let s = r + r * z * (-1.666_665_5e-1 + z * (8.332_161e-3 + z * -1.951_529_6e-4));
    let c = 1.0 - 0.5 * z + z * z * (4.166_664_6e-2 + z * (-1.388_731_6e-3 + z * 2.443_315_7e-5));
    (s, c)
}

/// The quadrant fix-up, branch-free so loops vectorize: for
/// `x = q * pi/2 + r`, odd q swaps sin and cos; q = 2, 3 negates sin;
/// q = 1, 2 negates cos (q mod 4).
#[inline(always)]
fn quadrant(s: f32, c: f32, q: u32) -> (f32, f32) {
    let swap = 0u32.wrapping_sub(q & 1);
    let (sb, cb) = (s.to_bits(), c.to_bits());
    let sin_bits = (sb & !swap) | (cb & swap);
    let cos_bits = (cb & !swap) | (sb & swap);
    let sin_sign = (q & 2) << 30;
    let cos_sign = (q.wrapping_add(1) & 2) << 30;
    (
        f32::from_bits(sin_bits ^ sin_sign),
        f32::from_bits(cos_bits ^ cos_sign),
    )
}

/// The bits of 2/pi after the binary point, 32 at a time (Payne-Hanek's
/// table, as published with fdlibm and recomputed from pi with big
/// integers for D90; the sweep test against `f64` up to `f32::MAX` uses
/// every bit of it).
const TWO_OVER_PI: [u32; 10] = [
    0xA2F9_836E,
    0x4E44_1529,
    0xFC27_57D1,
    0xF534_DDC0,
    0xDB62_9599,
    0x3C43_9041,
    0xFE51_63AB,
    0xDEBB_C561,
    0xB724_6E3A,
    0x424D_D2E0,
];

/// 128 bits of 2/pi starting at bit `start` after the binary point
/// (counted from 1); bits before the point are 0.
fn two_over_pi_bits(start: i32) -> u128 {
    let at = |offset: usize| {
        let w = |i: usize| u128::from(TWO_OVER_PI[i]);
        let (i, bit) = (offset / 32, offset % 32);
        let head = (w(i) << 96) | (w(i + 1) << 64) | (w(i + 2) << 32) | w(i + 3);
        if bit == 0 {
            head
        } else {
            (head << bit) | (w(i + 4) >> (32 - bit))
        }
    };
    if start >= 1 {
        #[allow(clippy::cast_sign_loss, reason = "start is at least 1")]
        at((start - 1) as usize)
    } else {
        at(0) >> (1 - start)
    }
}

/// [`sin_cos`] for `|x|` beyond the fast path's limit: Payne-Hanek range
/// reduction in integers, exact for every finite `f32`. Integer
/// arithmetic and one `f64` multiply: bit-identical everywhere.
#[cold]
#[inline(never)]
fn sin_cos_large(x: f32) -> (f32, f32) {
    if !x.is_finite() {
        return (f32::NAN, f32::NAN);
    }
    // |x| = m * 2^e, m a 24-bit whole number (|x| > 12,288 is normal).
    let bits = x.to_bits();
    let m = u128::from((bits & 0x007F_FFFF) | 0x0080_0000);
    #[allow(clippy::cast_possible_wrap, reason = "an 8-bit exponent")]
    let e = ((bits >> 23) & 0xFF) as i32 - 150;
    // |x| * 2/pi, mod 4: the bits of 2/pi worth 4 or more times m * 2^e
    // add whole multiples of 4 and are left out; the window starts at bit
    // e - 1, so the product's top two bits are the quadrant and the other
    // 126 the fraction (the bits after the window change it by under
    // 2^-100).
    let product = m.wrapping_mul(two_over_pi_bits(e - 1));
    #[allow(clippy::cast_possible_truncation, reason = "the top two bits")]
    let mut q = (product >> 126) as u32;
    // The fraction as a signed number in [-1/2, 1/2): over a half rounds
    // up to the next quadrant.
    #[allow(clippy::cast_possible_wrap, reason = "read as signed on purpose")]
    let f = (product << 2) as i128;
    if f < 0 {
        q = q.wrapping_add(1);
    }
    #[allow(clippy::cast_precision_loss, reason = "rounded to 53 bits: plenty")]
    let r = f as f64
        * (core::f64::consts::FRAC_PI_2 / 340_282_366_920_938_463_463_374_607_431_768_211_456.0);
    #[allow(clippy::cast_possible_truncation, reason = "|r| <= pi/4")]
    let (s, c) = polynomials(r as f32);
    let (s, c) = quadrant(s, c, q);
    // sin is odd, cos even.
    if x < 0.0 { (-s, c) } else { (s, c) }
}

/// Sine of `x` (radians). Bit-identical on every platform; see [`sin_cos`].
#[inline]
#[must_use]
pub fn sin(x: f32) -> f32 {
    sin_cos(x).0
}

/// Cosine of `x` (radians). Bit-identical on every platform; see [`sin_cos`].
#[inline]
#[must_use]
pub fn cos(x: f32) -> f32 {
    sin_cos(x).1
}

/// Tangent of `x` (radians). Bit-identical on every platform; see [`sin_cos`].
#[inline]
#[must_use]
pub fn tan(x: f32) -> f32 {
    let (s, c) = sin_cos(x);
    s / c
}

/// Linear interpolation between two numbers: `a` at `t = 0`, `b` at `t = 1`.
#[inline]
#[must_use]
pub fn lerp(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

/// Whether this thread's floats handle denormals (numbers smaller than
/// `f32::MIN_POSITIVE`) the IEEE 754 way.
///
/// Some libraries (audio plugins, DLLs injected by overlays) switch on the
/// CPU's flush-to-zero or denormals-are-zero modes for speed. Those change
/// float results, so a replay would play out differently (D61). The
/// runtime calls this once a frame (2.4 ns) and says so if it ever turns
/// false. kiln never switches those modes on.
#[inline(never)]
#[must_use]
pub fn denormals_work() -> bool {
    use core::hint::black_box;
    // A result too small to be normal (flush-to-zero makes it 0) and a
    // denormal input (denormals-are-zero reads it as 0).
    let half = black_box(f32::MIN_POSITIVE) * black_box(0.5);
    let tiny = black_box(f32::from_bits(1)) + black_box(0.0);
    half != 0.0 && tiny != 0.0
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Error of `got` against the exact `f64` answer, in units of the last
    /// place of the `f32` result.
    fn ulps(got: f32, exact: f64) -> f64 {
        let e = (exact as f32).abs().max(f32::MIN_POSITIVE);
        let ulp = f64::from(f32::from_bits(e.to_bits() + 1) - e);
        (f64::from(got) - exact).abs() / ulp
    }

    #[test]
    #[allow(
        clippy::disallowed_methods,
        reason = "std's f64 trig is the reference the test measures against"
    )]
    fn accuracy_within_2_ulp() {
        let mut x = -10_000.0f32;
        let mut worst = 0.0f64;
        while x < 10_000.0 {
            let (s, c) = sin_cos(x);
            // Near a zero of sin or cos, ulps blow up; compare absolutely there.
            let (es, ec) = (f64::from(x).sin(), f64::from(x).cos());
            if es.abs() > 1e-3 {
                worst = worst.max(ulps(s, es));
            }
            if ec.abs() > 1e-3 {
                worst = worst.max(ulps(c, ec));
            }
            assert!((f64::from(s) - es).abs() < 1e-6, "sin({x})");
            assert!((f64::from(c) - ec).abs() < 1e-6, "cos({x})");
            x += 0.003_1;
        }
        assert!(worst <= 2.0, "worst error {worst} ulp");
    }

    #[test]
    fn denormals_work_here() {
        assert!(denormals_work());
    }

    #[test]
    fn exact_at_key_angles() {
        assert_eq!(sin_cos(0.0), (0.0, 1.0));
        let (s, c) = sin_cos(core::f32::consts::PI);
        assert!(s.abs() < 1e-6 && (c + 1.0).abs() < 1e-6);
        let (s, c) = sin_cos(-core::f32::consts::FRAC_PI_2);
        assert!((s + 1.0).abs() < 1e-6 && c.abs() < 1e-6);
    }

    /// Pins the exact output bits. If this fails on some platform, kiln's
    /// trig is no longer deterministic there, which would break replays.
    #[test]
    fn bit_identical_golden_hash() {
        let mut h: u64 = 0xcbf2_9ce4_8422_2325; // FNV-1a
        for i in -5000..5000 {
            let (s, c) = sin_cos(i as f32 * 0.0137);
            for b in s
                .to_bits()
                .to_le_bytes()
                .into_iter()
                .chain(c.to_bits().to_le_bytes())
            {
                h ^= u64::from(b);
                h = h.wrapping_mul(0x0100_0000_01b3);
            }
        }
        assert_eq!(h, GOLDEN, "got {h:#018x}");
    }
    const GOLDEN: u64 = 0x31f9_deb7_da55_ea0b;
}
