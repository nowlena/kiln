//! `sin_cos` against `f64` over the whole `f32` range (D90, R6): the fast
//! path up to 12,288 rad, the exact reduction beyond.
//!
//! The reference is `std`'s `f64` sine and cosine (exact range reduction,
//! about 0.5 ulp of `f64`): the test only, never the engine.

#![allow(
    clippy::disallowed_methods,
    reason = "std's f64 trig is the reference the test measures against"
)]

use kiln_math::sin_cos;

/// The worst absolute error of `sin_cos(x)` against `f64`, and whether
/// both results are within [-1, 1].
fn error(x: f32) -> (f64, bool) {
    let (s, c) = sin_cos(x);
    let (es, ec) = (f64::from(x).sin(), f64::from(x).cos());
    let err = (f64::from(s) - es).abs().max((f64::from(c) - ec).abs());
    (err, s.abs() <= 1.0 && c.abs() <= 1.0)
}

/// 1,024-rad bands from 0 to 300,000 (the review's sweep): the worst
/// error in each, never more than an `f32` rounding or two of a value
/// near 1. Before D90 it passed 1.9e-6 at ~103,000 and 7.8e-3 at 131,072.
#[test]
fn accurate_in_every_band_to_300_000() {
    let mut worst = (0.0f64, 0.0f32);
    let mut x = 0.0f32;
    while x < 300_000.0 {
        for sign in [1.0, -1.0] {
            let (err, in_range) = error(sign * x);
            assert!(in_range, "sin_cos({}) leaves [-1, 1]", sign * x);
            if err > worst.0 {
                worst = (err, sign * x);
            }
        }
        x += (x * 2.4e-7).max(0.137);
    }
    assert!(worst.0 < 2.5e-7, "worst error {:e} at {}", worst.0, worst.1);
}

/// From 1e5 up by ×1.001 to `f32::MAX`: always in [-1, 1] and accurate.
/// Before D90 results left [-1, 1] from ~3.3e7, and 1e20 gave infinities.
#[test]
fn accurate_up_to_f32_max() {
    let mut x = 1e5f32;
    let mut n = 0;
    while x.is_finite() {
        for v in [x, -x, f32::from_bits(x.to_bits() + 1)] {
            let (err, in_range) = error(v);
            assert!(in_range && err < 2.5e-7, "sin_cos({v:e}): error {err:e}");
        }
        x *= 1.001;
        n += 1;
    }
    assert!(n > 70_000, "{n} steps");
    let (err, _) = error(f32::MAX);
    assert!(err < 2.5e-7);
}

/// The edges of the fast path, the review's examples, the ends of the
/// range, infinity and NaN.
#[test]
fn hard_cases_and_the_fast_paths_edge() {
    let cases = [
        16_367_173.0,
        1.678_313_7e8,
        1.032_755_3e15,
        12_288.0,
        12_288.001,
        -12_288.001,
        12_867.963,
        8_192.0,
        1.0e10,
        3.0e9,
        1.0e20,
        f32::MAX,
        -f32::MAX,
    ];
    for x in cases {
        let (err, in_range) = error(x);
        assert!(in_range && err < 2.5e-7, "sin_cos({x:e}): error {err:e}");
    }
    let (s, c) = sin_cos(f32::INFINITY);
    assert!(s.is_nan() && c.is_nan());
    let (s, c) = sin_cos(f32::NAN);
    assert!(s.is_nan() && c.is_nan());
}

/// Near a multiple of pi/2 the result is tiny, so compare it in ulps of
/// the result too: an exact reduction keeps every digit there.
#[test]
fn tiny_results_keep_their_digits() {
    // Every float in a small range around a large multiple of pi/2, at
    // several magnitudes.
    for k in [1e6f64, 3.7e9, 2.1e17, 9.9e30] {
        let target = (k * std::f64::consts::FRAC_PI_2) as f32;
        let mut x = target;
        for _ in 0..200 {
            let (s, c) = sin_cos(x);
            let (es, ec) = (f64::from(x).sin(), f64::from(x).cos());
            for (got, want) in [(s, es), (c, ec)] {
                let err = (f64::from(got) - want).abs();
                if want.abs() < 1e-3 {
                    // Tiny: within a millionth of itself (a few ulp).
                    assert!(
                        err / want.abs() < 1e-6,
                        "sin_cos({x:e}): {got:e} against {want:e}"
                    );
                } else {
                    assert!(err < 2.5e-7, "sin_cos({x:e}): {got:e} against {want:e}");
                }
            }
            x = f32::from_bits(x.to_bits() + 1);
        }
    }
}

/// `sin_cos_fast` is `sin_cos` bit for bit up to the limit.
#[test]
fn the_fast_version_matches_below_the_limit() {
    let mut x = -12_288.0f32;
    while x <= 12_288.0 {
        let (a, b) = (sin_cos(x), kiln_math::sin_cos_fast(x));
        assert_eq!(
            (a.0.to_bits(), a.1.to_bits()),
            (b.0.to_bits(), b.1.to_bits()),
            "{x}"
        );
        x += 0.0731;
    }
}

/// Debug builds catch an angle the fast version can't handle.
#[test]
#[cfg(debug_assertions)]
#[should_panic(expected = "use sin_cos")]
fn the_fast_version_refuses_large_angles_in_debug() {
    let _ = kiln_math::sin_cos_fast(20_000.0);
}
