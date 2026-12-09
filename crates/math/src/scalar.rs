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
/// Bit-identical on every platform. Accurate to ~2 ulp for |x| up to about
/// 100,000; beyond that, accuracy degrades (games rarely need such angles:
/// wrap them).
///
/// ```
/// let (s, c) = kiln_math::sin_cos(std::f32::consts::FRAC_PI_2);
/// assert!((s - 1.0).abs() < 1e-6 && c.abs() < 1e-6);
/// ```
#[inline]
#[must_use]
pub fn sin_cos(x: f32) -> (f32, f32) {
    // 1. Range reduction: write x = k * (pi/2) + r with |r| <= pi/4.
    //    pi/2 is split into three parts (Cody-Waite) so `k * part` is exact
    //    and r keeps its precision.
    const PIO2_HI: f32 = 1.570_312_5;
    const PIO2_MID: f32 = 4.837_513e-4;
    const PIO2_LO: f32 = 7.549_79e-8;
    let k = (x * core::f32::consts::FRAC_2_PI).round();
    let r = ((x - k * PIO2_HI) - k * PIO2_MID) - k * PIO2_LO;

    // 2. Polynomials for sin and cos on [-pi/4, pi/4] (coefficients from
    //    the Cephes library's sinf/cosf).
    let z = r * r;
    let s = r + r * z * (-1.666_665_5e-1 + z * (8.332_161e-3 + z * -1.951_529_6e-4));
    let c = 1.0 - 0.5 * z + z * z * (4.166_664_6e-2 + z * (-1.388_731_6e-3 + z * 2.443_315_7e-5));

    // 3. Quadrant fix-up, branch-free so loops vectorize: odd k swaps sin and
    //    cos; k = 2, 3 negates sin; k = 1, 2 negates cos.
    let q = k as i32 as u32;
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
