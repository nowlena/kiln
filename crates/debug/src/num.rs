//! Writing numbers into a reused `String` without `write!`'s float code.
//!
//! `write!(s, "{:.2}", x)` took 47 ns per number; this takes about 10 (D52).
//! The overlay writes a few dozen numbers four times a second, so it is
//! small either way, but the debug overlay is the one place that formats
//! many numbers in a frame, and every frame's microseconds add up.

/// Powers of ten up to the most decimals [`write_fixed`] writes.
const POW10: [u64; 7] = [1, 10, 100, 1_000, 10_000, 100_000, 1_000_000];

/// The most decimals [`write_fixed`] writes; more are clamped to this.
pub const MAX_DECIMALS: usize = 6;

/// Appends `x` with `decimals` digits after the point (at most 6), exactly
/// as `write!(out, "{x:.decimals$}")` would: the same rounding (to the
/// nearest, ties to even, on the exact value), `-` for negative values
/// (including `-0.00`), `NaN` and `inf`. Never allocates once `out` has
/// room.
///
/// ```
/// let mut s = String::new();
/// kiln_debug::write_fixed(&mut s, 16.6667, 2);
/// s.push(' ');
/// kiln_debug::write_fixed(&mut s, -0.125, 2);
/// assert_eq!(s, "16.67 -0.12");
/// ```
pub fn write_fixed(out: &mut String, x: f32, decimals: usize) {
    use std::fmt::Write as _;
    let decimals = decimals.min(MAX_DECIMALS);
    if x.is_nan() {
        out.push_str("NaN");
        return;
    }
    if x.is_sign_negative() {
        out.push('-');
    }
    if x.is_infinite() {
        out.push_str("inf");
        return;
    }
    let scale = POW10[decimals];
    // Exact: an f32 has 24 significant bits and 10^6 needs 20 more, well
    // inside an f64's 53, so there is no rounding before ours.
    #[allow(
        clippy::cast_precision_loss,
        reason = "powers of ten up to 10^6 are exact"
    )]
    let t = f64::from(x.abs()) * scale as f64;
    if t >= 1e18 {
        // Too big for the integer path: rare, so let the standard library
        // do it.
        let _ = write!(out, "{:.*}", decimals, x.abs());
        return;
    }
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "0 <= t < 1e18"
    )]
    let mut v = t as u64;
    #[allow(clippy::cast_precision_loss, reason = "v < 1e18, and t - v is exact")]
    let rest = t - v as f64;
    if rest > 0.5 || (rest == 0.5 && v % 2 == 1) {
        v += 1;
    }
    // Digits from the right into a buffer on the stack, appended in one
    // go: a push per character was twice as slow on Windows.
    let mut buf = [b'0'; 32];
    let mut i = buf.len();
    for _ in 0..decimals {
        i -= 1;
        buf[i] = digit(v);
        v /= 10;
    }
    if decimals > 0 {
        i -= 1;
        buf[i] = b'.';
    }
    loop {
        i -= 1;
        buf[i] = digit(v);
        v /= 10;
        if v == 0 {
            break;
        }
    }
    out.push_str(std::str::from_utf8(&buf[i..]).unwrap_or("?"));
}

/// The last decimal digit of `v`, as ASCII.
#[inline]
fn digit(v: u64) -> u8 {
    #[allow(clippy::cast_possible_truncation, reason = "a digit")]
    let d = (v % 10) as u8;
    b'0' + d
}

#[cfg(test)]
mod tests {
    use super::*;
    use kiln_math::Rng;
    use std::fmt::Write as _;

    fn ours(x: f32, d: usize) -> String {
        let mut s = String::new();
        write_fixed(&mut s, x, d);
        s
    }

    #[test]
    fn known_values() {
        assert_eq!(ours(16.666_67, 2), "16.67");
        assert_eq!(ours(0.0, 2), "0.00");
        assert_eq!(ours(-0.0, 1), "-0.0");
        assert_eq!(ours(-0.001, 2), "-0.00");
        assert_eq!(ours(9.995, 2), format!("{:.2}", 9.995f32));
        assert_eq!(ours(0.125, 2), "0.12", "a tie goes to the even digit");
        assert_eq!(ours(0.375, 2), "0.38");
        assert_eq!(ours(2.5, 0), "2");
        assert_eq!(ours(1234.5, 0), "1234");
        assert_eq!(ours(7.0, 9), "7.000000", "clamped to 6 decimals");
        assert_eq!(ours(f32::NAN, 2), "NaN");
        assert_eq!(ours(f32::NEG_INFINITY, 2), "-inf");
        assert_eq!(ours(f32::MAX, 1), format!("{:.1}", f32::MAX));
        assert_eq!(ours(1e17, 2), format!("{:.2}", 1e17f32));
    }

    /// Randomized: the same text as `format!` for every number tried, at
    /// every precision, over a wide range of sizes, and for values that
    /// land exactly on a tie.
    #[test]
    fn matches_format_for_random_values() {
        let mut rng = Rng::new(0xF1A7);
        for i in 0..200_000u32 {
            let x = match i % 4 {
                // Frame times and counts: what the overlay shows.
                0 => rng.range_f32(0.0, 100.0),
                1 => rng.range_f32(-1000.0, 1000.0),
                // Any bit pattern: tiny, huge, subnormal.
                2 => f32::from_bits(rng.next_u32()),
                // Exact ties: k / 2^n.
                _ => {
                    #[allow(clippy::cast_precision_loss, reason = "small ints")]
                    let k = rng.below(100_000) as f32;
                    k / f32::from_bits((127 + rng.below(12)) << 23)
                }
            };
            for d in 0..=MAX_DECIMALS {
                let mut want = String::new();
                let _ = write!(want, "{x:.d$}");
                assert_eq!(ours(x, d), want, "{x:e} ({:#x}) at {d}", x.to_bits());
            }
        }
    }
}
