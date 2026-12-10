//! When a tick's sound starts (D128, D130): the trace clock mapped onto
//! the mix's sample counter, and the adaptive delay.
//!
//! Each callback says when it started (`kiln_trace::now()`) and the mixer
//! knows how many samples it has made: together they place every sample
//! on the trace clock. Callbacks can be late but never early, so the
//! mapping follows their lower edge: it drops at once and creeps up
//! slowly (2 ms a second at most: clock drift is a few hundredths of
//! that), and a late wake-up doesn't move it.
//!
//! A command from tick *k* wants to start at the tick's time plus a
//! delay. The delay is the largest *lag* (from a tick's time to the
//! first sample that could still play its sound) seen in the last 4 s,
//! plus 0.5 ms: enough that every sound starts at its tick's time plus
//! the same amount, so a rhythm stays a rhythm at any frame rate. Lags
//! over 60 ms (a stall: the game caught up ticks after a long frame)
//! don't count; their sounds start at once, late. D128's research had
//! the delay fall 0.2 ms a second; the build's simulation (D130) showed
//! one 250 ms frame then held it near 250 ms for minutes.

use kiln_format::sound::MIX_RATE;

/// Buckets in the lag window, and samples each covers (250 ms).
const BUCKETS: usize = 16;
const BUCKET_LEN: u64 = MIX_RATE as u64 / 4;
/// Added to the window's largest lag: 0.5 ms.
const MARGIN: u64 = MIX_RATE as u64 / 2_000;
/// Lags over this (60 ms) are stalls, not frame pacing.
const CEILING: u64 = MIX_RATE as u64 * 60 / 1_000;
/// The mapping may creep up by this fraction of the time passed: 2 ms a
/// second.
const CREEP: f64 = 0.002;

#[derive(Clone, Debug)]
pub(crate) struct StartClock {
    /// Trace ticks per mix sample.
    ticks_per_sample: f64,
    /// Trace ticks at mix sample 0 (the lower edge of `now − samples ×
    /// ticks_per_sample`); `None` before the first callback.
    offset: Option<f64>,
    /// The mix sample of the last update.
    last_sample: u64,
    /// The largest lag (in samples) in each 250 ms bucket, and which
    /// bucket number each holds.
    lags: [u32; BUCKETS],
    bucket_of: [u64; BUCKETS],
}

impl StartClock {
    pub(crate) fn new() -> StartClock {
        StartClock {
            ticks_per_sample: 1.0,
            offset: None,
            last_sample: 0,
            lags: [0; BUCKETS],
            bucket_of: [u64::MAX; BUCKETS],
        }
    }

    /// A callback started at trace time `now`, about to make sample
    /// `sample`.
    pub(crate) fn update(&mut self, now: u64, sample: u64, ns_per_tick: f64) {
        if ns_per_tick > 0.0 {
            self.ticks_per_sample = 1e9 / f64::from(MIX_RATE) / ns_per_tick;
        }
        #[allow(clippy::cast_precision_loss, reason = "ticks; f64 holds 2^53")]
        let est = now as f64 - sample as f64 * self.ticks_per_sample;
        #[allow(clippy::cast_precision_loss, reason = "a sample count")]
        let creep =
            (sample.saturating_sub(self.last_sample)) as f64 * self.ticks_per_sample * CREEP;
        self.offset = Some(match self.offset {
            Some(o) if est > o => est.min(o + creep),
            _ => est,
        });
        self.last_sample = sample;
    }

    /// The trace time of mix sample `sample`.
    #[cfg(test)]
    pub(crate) fn time_of(&self, sample: u64) -> f64 {
        #[allow(clippy::cast_precision_loss, reason = "a sample count")]
        let t = self.offset.unwrap_or(0.0) + sample as f64 * self.ticks_per_sample;
        t
    }

    /// The start delay now, in samples: the window's largest lag + 0.5 ms.
    pub(crate) fn delay(&self, block_start: u64) -> u64 {
        let now = block_start / BUCKET_LEN;
        let mut max = 0;
        for (l, &b) in self.lags.iter().zip(&self.bucket_of) {
            if b != u64::MAX && b + BUCKETS as u64 > now {
                max = max.max(*l);
            }
        }
        u64::from(max) + MARGIN
    }

    /// The mix sample a command sent at trace time `at` starts on (0:
    /// as soon as possible), given that the block being made starts at
    /// `block_start`; and whether it is late (its time + delay had
    /// passed). Records its lag.
    pub(crate) fn start_of(&mut self, at: u64, block_start: u64) -> (u64, bool) {
        let Some(offset) = self.offset else {
            return (block_start, false);
        };
        if at == 0 {
            return (block_start, false);
        }
        let delay = self.delay(block_start);
        #[allow(clippy::cast_precision_loss, reason = "ticks")]
        let at_sample = (at as f64 - offset) / self.ticks_per_sample;
        #[allow(clippy::cast_precision_loss, reason = "a sample count")]
        let lag = block_start as f64 - at_sample;
        #[allow(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "clamped"
        )]
        if lag > 0.0 && lag <= CEILING as f64 {
            let lag = lag as u32;
            let b = block_start / BUCKET_LEN;
            #[allow(clippy::cast_possible_truncation, reason = "mod 16")]
            let i = (b % BUCKETS as u64) as usize;
            if self.bucket_of[i] != b {
                self.bucket_of[i] = b;
                self.lags[i] = 0;
            }
            self.lags[i] = self.lags[i].max(lag);
        }
        #[allow(clippy::cast_precision_loss, reason = "a sample count")]
        let target = at_sample + delay as f64;
        #[allow(clippy::cast_precision_loss, reason = "a sample count")]
        if target < block_start as f64 {
            (block_start, true)
        } else {
            #[allow(
                clippy::cast_possible_truncation,
                clippy::cast_sign_loss,
                reason = "positive"
            )]
            let t = target as u64;
            (t, false)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 1 tick = 1 ns: a callback of 480 samples every 10 ms.
    const NS: f64 = 1.0;
    const TPS: u64 = 1_000_000_000 / MIX_RATE as u64;

    #[test]
    fn the_mapping_follows_the_earliest_callbacks() {
        let mut c = StartClock::new();
        c.update(1_000_000, 0, NS);
        // A late callback (2 ms) doesn't move it.
        c.update(1_000_000 + 10_000_000 + 2_000_000, 480, NS);
        // (It may creep up 2 ms a second: 20 µs over this block.)
        assert!((c.time_of(480) - 11_000_000.0).abs() < 21_000.0);
        // An earlier one does, at once.
        c.update(1_000_000 + 20_000_000 - 500_000, 960, NS);
        assert!((c.time_of(960) - 20_500_000.0).abs() < 1.0);
    }

    #[test]
    fn every_tick_starts_after_the_same_delay() {
        let mut c = StartClock::new();
        // Ticks every 16.67 ms, sent at frames whose phase drifts; the
        // callback every 10 ms.
        let mut starts = Vec::new();
        let tick = 16_666_667u64;
        let mut sample = 0u64;
        let mut next_tick = 0u64;
        for block in 0..600u64 {
            let now = block * 10_000_000 + 3_000_000;
            c.update(now, sample, NS);
            // Ticks whose frame ran before this callback (frames at 144 Hz).
            while next_tick * tick + 6_944_444 < now {
                let (s, late) = c.start_of(next_tick * tick + 1, sample);
                if block > 100 {
                    assert!(!late, "tick {next_tick} late");
                    #[allow(
                        clippy::cast_precision_loss,
                        clippy::cast_possible_truncation,
                        clippy::cast_possible_wrap
                    )]
                    starts.push((s as f64 * 1e9 / 48_000.0) as i64 - (next_tick * tick) as i64);
                }
                next_tick += 1;
            }
            sample += 480;
        }
        let (lo, hi) = (starts.iter().min().unwrap(), starts.iter().max().unwrap());
        // The same delay for every tick, to the sample.
        assert!(hi - lo <= 2 * TPS as i64, "delays {lo}..{hi} ns");
    }

    #[test]
    fn a_stall_is_forgotten_after_the_window() {
        let mut c = StartClock::new();
        c.update(0, 0, NS);
        // A 40 ms lag raises the delay at once...
        let (_, late) = c.start_of(1, 40 * 48);
        assert!(late);
        assert!(c.delay(40 * 48) >= 40 * 48);
        // ...and 4 s later it's back to the margin.
        assert_eq!(c.delay(5 * 48_000), MARGIN);
        // A 200 ms stall doesn't count at all.
        let (_, late) = c.start_of(6 * 48_000 * TPS, 6 * 48_000 + 200 * 48);
        assert!(late);
        assert_eq!(c.delay(6 * 48_000 + 200 * 48), MARGIN);
    }
}
