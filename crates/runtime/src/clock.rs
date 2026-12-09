//! [`FixedClock`]: how many simulation ticks each frame runs (D45).

use std::time::Duration;

const NS_PER_S: u64 = 1_000_000_000;

/// Turns real frame times into a whole number of fixed-length ticks, the
/// "Fix Your Timestep!" accumulator (Glenn Fiedler), counted exactly.
///
/// The leftover time is kept in integer units of 1/(10⁹ × rate) s
/// (nanoseconds times the tick rate), so 60 ticks a second is exactly 60,
/// at any frame rate, with no rounding drift however long the game runs.
/// A frame owing more than `max_ticks_per_frame` runs only that many; the
/// rest is dropped and counted, so a game whose ticks are too slow runs
/// slower instead of freezing ("the spiral of death", D45).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FixedClock {
    rate: u64,
    max_ticks: u32,
    /// Leftover time, in ns × rate. Always below 10⁹ between frames.
    leftover: u64,
    ticks: u64,
    dropped: u64,
    stepped: u64,
}

impl FixedClock {
    /// A clock for `ticks_per_second`, running at most
    /// `max_ticks_per_frame` per frame.
    ///
    /// # Panics
    /// If either is 0.
    #[must_use]
    pub fn new(ticks_per_second: u32, max_ticks_per_frame: u32) -> FixedClock {
        assert!(ticks_per_second > 0, "ticks_per_second must be at least 1");
        assert!(
            max_ticks_per_frame > 0,
            "max_ticks_per_frame must be at least 1"
        );
        FixedClock {
            rate: u64::from(ticks_per_second),
            max_ticks: max_ticks_per_frame,
            leftover: 0,
            ticks: 0,
            dropped: 0,
            stepped: 0,
        }
    }

    /// Adds a frame's real time `dt`; returns how many ticks to run now.
    pub fn advance(&mut self, dt: Duration) -> u32 {
        let ns = u64::try_from(dt.as_nanos()).unwrap_or(u64::MAX);
        let total = self.leftover.saturating_add(ns.saturating_mul(self.rate));
        let due = total / NS_PER_S;
        self.leftover = total % NS_PER_S;
        let run = due.min(u64::from(self.max_ticks));
        self.dropped += due - run;
        self.ticks += run;
        // `run` is at most `max_ticks`, a u32.
        u32::try_from(run).unwrap_or(self.max_ticks)
    }

    /// Counts `n` ticks run without real time passing: F10's single step
    /// while paused (D62). The leftover time, and so `alpha`, stays.
    pub fn step(&mut self, n: u32) {
        self.ticks += u64::from(n);
        self.stepped += u64::from(n);
    }

    /// How far real time has got into the next tick, from 0 (just at the
    /// last tick) up to, not including, 1. Draw moving things at
    /// `previous.lerp(current, alpha)` (D45).
    #[must_use]
    pub fn alpha(&self) -> f32 {
        #[allow(clippy::cast_precision_loss, reason = "below 1e9: exact in f64")]
        let a = self.leftover as f64 / NS_PER_S as f64;
        #[allow(clippy::cast_possible_truncation, reason = "a fraction")]
        let a = a as f32;
        // f32 rounding could make 0.99999999 into 1.0.
        a.min(1.0 - f32::EPSILON / 2.0)
    }

    /// The length of a tick in seconds, as the game sees it: `1 / rate`.
    #[must_use]
    pub fn dt(&self) -> f32 {
        #[allow(clippy::cast_precision_loss, reason = "a small rate")]
        let r = self.rate as f32;
        1.0 / r
    }

    /// Ticks per second.
    #[must_use]
    pub fn ticks_per_second(&self) -> u32 {
        u32::try_from(self.rate).unwrap_or(u32::MAX)
    }

    /// Ticks run so far.
    #[must_use]
    pub fn ticks(&self) -> u64 {
        self.ticks
    }

    /// Ticks owed but dropped by the per-frame cap.
    #[must_use]
    pub fn dropped(&self) -> u64 {
        self.dropped
    }

    /// Ticks run by [`step`](FixedClock::step), with no time owed for
    /// them; included in [`ticks`](FixedClock::ticks). Time accounts for
    /// the rest: `ticks - stepped + dropped` is the whole number of ticks
    /// the [`advance`](FixedClock::advance)d time owes.
    #[must_use]
    pub fn stepped(&self) -> u64 {
        self.stepped
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kiln_math::Rng;

    fn ns(n: u64) -> Duration {
        Duration::from_nanos(n)
    }

    #[test]
    fn exactly_sixty_a_second_at_any_frame_rate() {
        // 60 Hz with the real (not round) refresh, 144 Hz, 30 Hz, and
        // uncapped at 0.7 ms: ten seconds each, in whole frames.
        for frame_ns in [16_666_667, 6_944_444, 33_333_333, 700_000] {
            let mut c = FixedClock::new(60, 8);
            let frames = 10 * NS_PER_S / frame_ns;
            let mut total = 0u64;
            for _ in 0..frames {
                total += u64::from(c.advance(ns(frame_ns)));
            }
            let elapsed = frames * frame_ns;
            assert_eq!(total, elapsed * 60 / NS_PER_S, "{frame_ns} ns frames");
            assert_eq!(c.ticks(), total);
            assert_eq!(c.dropped(), 0);
        }
    }

    #[test]
    fn a_tick_runs_exactly_when_its_time_has_come() {
        let mut c = FixedClock::new(60, 8);
        // 1/60 s is 16,666,666.67 ns: 16,666,666 ns is just short.
        assert_eq!(c.advance(ns(16_666_666)), 0);
        assert_eq!(c.advance(ns(1)), 1);
        assert!(c.alpha() < 1e-6);
        assert_eq!(c.advance(ns(8_333_333)), 0);
        assert!((c.alpha() - 0.5).abs() < 1e-6);
    }

    #[test]
    fn a_long_stall_runs_at_most_the_cap_and_counts_the_rest() {
        let mut c = FixedClock::new(60, 8);
        assert_eq!(c.advance(Duration::from_secs(1)), 8);
        assert_eq!(c.dropped(), 52);
        // An hour in a debugger is no different, and nothing overflows.
        assert_eq!(c.advance(Duration::from_secs(3600)), 8);
        assert_eq!(c.advance(Duration::MAX), 8);
    }

    #[test]
    fn the_game_sees_a_constant_dt() {
        assert_eq!(FixedClock::new(60, 8).dt(), 1.0 / 60.0);
        assert_eq!(FixedClock::new(120, 8).ticks_per_second(), 120);
    }

    #[test]
    #[should_panic(expected = "ticks_per_second")]
    fn zero_ticks_a_second_is_refused() {
        let _ = FixedClock::new(0, 8);
    }

    /// Random frame times and rates: ticks run plus ticks dropped always
    /// equal the whole ticks in the total time, no frame runs more than the
    /// cap, and alpha stays in [0, 1). 300 seeds × 1,000 frames.
    #[test]
    fn random_frames_never_gain_or_lose_a_tick() {
        for seed in 0..300 {
            let mut rng = Rng::new(seed);
            let rate = [30, 50, 60, 64, 120, 144, 1000][rng.below(7) as usize];
            let cap = 1 + rng.below(10);
            let mut c = FixedClock::new(rate, cap);
            let mut total_ns: u128 = 0;
            for _ in 0..1000 {
                let dt = match rng.below(10) {
                    0 => u64::from(rng.below(100)),                     // nanoseconds
                    1..8 => 300_000 + u64::from(rng.below(40_000_000)), // frames
                    _ => u64::from(rng.below(2_000_000_000)),           // stalls
                };
                total_ns += u128::from(dt);
                let n = c.advance(ns(dt));
                assert!(n <= cap, "seed {seed}");
                let a = c.alpha();
                assert!((0.0..1.0).contains(&a), "seed {seed}: alpha {a}");
                let whole = total_ns * u128::from(rate) / u128::from(NS_PER_S);
                assert_eq!(u128::from(c.ticks() + c.dropped()), whole, "seed {seed}");
            }
        }
    }
}
