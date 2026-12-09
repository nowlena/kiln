//! A seeded random number generator.

/// A fast, seeded, deterministic random number generator (SplitMix64).
///
/// Same seed, same sequence, on every platform: that is what makes replays
/// exact. Never seed it from the clock inside the engine. Pass the seed in,
/// and record it.
///
/// Why SplitMix64 (measured in docs/DECISIONS.md): it was the fastest of the
/// generators tested (0.08 ns per number, against 0.5–1.3 ns for xorshift,
/// PCG32, xoshiro128++ and wyrand) and passes the standard BigCrush quality
/// tests. Its state is a counter, so position `n` of a sequence can also be
/// computed directly with [`hash64`], with no generator at all.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Rng {
    state: u64,
}

/// The constant SplitMix64 adds per step (2^64 divided by the golden ratio).
const GAMMA: u64 = 0x9E37_79B9_7F4A_7C15;

/// Mixes the bits of `x` thoroughly: a high-quality 64-bit hash, and the
/// output function of SplitMix64. Use it for "random but repeatable" values
/// tied to something, e.g. `hash64(seed ^ tile_index)` for a tile's variant,
/// with no generator state to carry around.
#[inline]
#[must_use]
pub const fn hash64(x: u64) -> u64 {
    let mut z = x;
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

impl Rng {
    /// A generator that produces the sequence for `seed`.
    #[inline]
    #[must_use]
    pub const fn new(seed: u64) -> Rng {
        Rng { state: seed }
    }

    /// An independent generator for one part of the game, derived from a
    /// seed and a stream id, so e.g. enemy spawning and particle effects
    /// don't disturb each other's sequences.
    #[inline]
    #[must_use]
    pub const fn stream(seed: u64, id: u64) -> Rng {
        Rng {
            state: hash64(seed ^ hash64(id.wrapping_add(GAMMA))),
        }
    }

    /// The next 64 random bits.
    #[inline]
    pub fn next_u64(&mut self) -> u64 {
        self.state = self.state.wrapping_add(GAMMA);
        hash64(self.state)
    }

    /// The next 32 random bits (the high half of [`Self::next_u64`], the best
    /// mixed).
    #[inline]
    pub fn next_u32(&mut self) -> u32 {
        (self.next_u64() >> 32) as u32
    }

    /// A uniform float in `[0, 1)`: 0 is possible, 1 is not.
    #[inline]
    pub fn next_f32(&mut self) -> f32 {
        // The top 24 bits fill an f32's mantissa exactly: every result is
        // equally likely and exactly representable.
        let v = (self.next_u32() >> 8) as f32;
        v * (1.0 / 16_777_216.0)
    }

    /// A uniform integer in `[0, n)`, without the bias of `next_u32() % n`.
    /// Uses Daniel Lemire's method: usually one multiply, no division.
    ///
    /// `n` must be greater than 0.
    #[inline]
    pub fn below(&mut self, n: u32) -> u32 {
        debug_assert!(n > 0, "below(0) has no valid result");
        let mut m = u64::from(self.next_u32()) * u64::from(n);
        let mut low = m as u32;
        if low < n {
            let threshold = n.wrapping_neg() % n;
            while low < threshold {
                m = u64::from(self.next_u32()) * u64::from(n);
                low = m as u32;
            }
        }
        (m >> 32) as u32
    }

    /// A uniform integer in `[lo, hi)`. `lo` must be less than `hi`.
    #[inline]
    pub fn range_i32(&mut self, lo: i32, hi: i32) -> i32 {
        debug_assert!(lo < hi);
        let span = hi.wrapping_sub(lo) as u32;
        lo.wrapping_add(self.below(span) as i32)
    }

    /// A uniform float in `[lo, hi)`.
    #[inline]
    pub fn range_f32(&mut self, lo: f32, hi: f32) -> f32 {
        in_range(lo, hi, self.next_f32())
    }

    /// True with probability `p` (0 never, 1 always).
    #[inline]
    pub fn chance(&mut self, p: f32) -> bool {
        self.next_f32() < p
    }
}

/// `lo + (hi - lo) * f` for `f` in `[0, 1)`, kept below `hi`: rounding can
/// land exactly on `hi` (with `f = 1 - 2^-24`, for (1, 2) or (10, 11):
/// about 1 draw in 33 million, R11). That rare case gives `lo` instead.
#[inline]
fn in_range(lo: f32, hi: f32, f: f32) -> f32 {
    let v = lo + (hi - lo) * f;
    if v < hi { v } else { lo }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// R11: the largest `next_f32` used to round up to `hi`.
    #[test]
    fn range_f32_never_returns_hi() {
        let top = 1.0 - f32::EPSILON / 2.0; // 1 - 2^-24
        for (lo, hi) in [(1.0, 2.0), (10.0, 11.0), (-3.0, 5.0), (0.0, 1.0)] {
            assert!(lo + (hi - lo) * top <= hi);
            let v = in_range(lo, hi, top);
            assert!(v >= lo && v < hi, "({lo}, {hi}): {v}");
        }
        assert_eq!(in_range(1.0, 2.0, top), 1.0, "it did round to hi");
        assert_eq!(in_range(1.0, 2.0, 0.5), 1.5);
    }

    /// Reference output of SplitMix64 for seed 1234567, from the algorithm's
    /// published C implementation. Proves the generator is the real thing.
    #[test]
    fn matches_reference_sequence() {
        let mut r = Rng::new(1_234_567);
        let expected: [u64; 5] = [
            6_457_827_717_110_365_317,
            3_203_168_211_198_807_973,
            9_817_491_932_198_370_423,
            4_593_380_528_125_082_431,
            16_408_922_859_458_223_821,
        ];
        for e in expected {
            assert_eq!(r.next_u64(), e);
        }
    }

    #[test]
    fn same_seed_same_sequence() {
        let mut a = Rng::new(42);
        let mut b = Rng::new(42);
        for _ in 0..1000 {
            assert_eq!(a.next_u64(), b.next_u64());
        }
        assert_ne!(Rng::stream(42, 1).next_u64(), Rng::stream(42, 2).next_u64());
    }

    #[test]
    fn floats_in_unit_range() {
        let mut r = Rng::new(7);
        let mut sum = 0.0f64;
        for _ in 0..100_000 {
            let f = r.next_f32();
            assert!((0.0..1.0).contains(&f));
            sum += f64::from(f);
        }
        let mean = sum / 100_000.0;
        assert!((mean - 0.5).abs() < 0.01, "mean {mean}");
    }

    #[test]
    fn below_is_in_range_and_roughly_uniform() {
        let mut r = Rng::new(9);
        let mut counts = [0u32; 6];
        for _ in 0..60_000 {
            counts[r.below(6) as usize] += 1;
        }
        for c in counts {
            assert!((9_000..11_000).contains(&c), "{counts:?}");
        }
        for _ in 0..1000 {
            let v = r.range_i32(-3, 4);
            assert!((-3..4).contains(&v));
        }
    }
}
