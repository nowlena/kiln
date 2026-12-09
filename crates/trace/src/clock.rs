//! The clock: raw CPU ticks, and converting them to nanoseconds.

use std::time::Instant;

/// The current time in raw ticks.
///
/// On x86-64 this reads the CPU's time-stamp counter (`rdtsc`): 7.9 ns,
/// against 18 ns for `Instant::now()` (docs/DECISIONS.md, D9). The counter
/// ticks at a constant rate whatever the CPU's speed, and is synchronized
/// across cores on any CPU from the last decade. Ticks are converted to
/// nanoseconds later, off the hot path, by [`Calibration`].
///
/// Elsewhere it falls back to nanoseconds since the first call, so one tick
/// is one nanosecond.
#[inline(always)]
#[must_use]
pub fn ticks() -> u64 {
    #[cfg(target_arch = "x86_64")]
    {
        // SAFETY: `rdtsc` only reads the CPU's time-stamp counter into a
        // register. It touches no memory and has no preconditions; Rust marks
        // all `std::arch` intrinsics `unsafe` regardless. This is the only
        // `unsafe` in kiln-trace (see docs/DECISIONS.md, D9).
        #[allow(unsafe_code)]
        unsafe {
            core::arch::x86_64::_rdtsc()
        }
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        static EPOCH: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
        EPOCH.get_or_init(Instant::now).elapsed().as_nanos() as u64
    }
}

/// Converts ticks to nanoseconds by comparing the tick counter with
/// `Instant` (the OS clock) over the whole run so far.
///
/// The tick rate must be measured, not assumed: on the development machine
/// the kernel reports 4.70 GHz but the counter runs at 4.4657 GHz, which
/// would make every timing 5% wrong (D10). Measuring over a long span makes
/// the estimate precise; it is refreshed every frame.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Calibration {
    base_instant: Instant,
    base_ticks: u64,
    ns_per_tick: f64,
}

/// Measure for at least this long before trusting the rate.
const MIN_SPAN_NS: u128 = 1_000_000;

impl Calibration {
    /// Starts measuring now.
    #[allow(
        clippy::disallowed_methods,
        reason = "the profiler's clock, not the simulation"
    )]
    pub(crate) fn start() -> Calibration {
        Calibration {
            base_instant: Instant::now(),
            base_ticks: ticks(),
            ns_per_tick: 0.0,
        }
    }

    /// Refreshes the rate from the span since [`Self::start`]. Cheap: one
    /// `Instant::now()` and one tick read. If the span is still under 1 ms
    /// (only possible right at startup), waits until it isn't.
    pub(crate) fn update(&mut self) {
        loop {
            #[allow(
                clippy::disallowed_methods,
                reason = "the profiler's clock, not the simulation"
            )]
            let (now, t) = (Instant::now(), ticks());
            let span_ns = now.duration_since(self.base_instant).as_nanos();
            let span_ticks = t.wrapping_sub(self.base_ticks);
            if span_ns >= MIN_SPAN_NS && span_ticks > 0 {
                self.ns_per_tick = span_ns as f64 / span_ticks as f64;
                return;
            }
            std::hint::spin_loop();
        }
    }

    /// Nanoseconds per tick (updating first if never measured).
    pub(crate) fn ns_per_tick(&mut self) -> f64 {
        if self.ns_per_tick == 0.0 {
            self.update();
        }
        self.ns_per_tick
    }

    /// A tick count converted to nanoseconds since the calibration started
    /// (negative for earlier ticks).
    pub(crate) fn ticks_to_ns(&mut self, t: u64) -> i64 {
        let rate = self.ns_per_tick();
        let delta = t.wrapping_sub(self.base_ticks) as i64;
        (delta as f64 * rate) as i64
    }

    /// A tick difference converted to nanoseconds.
    #[cfg(test)]
    pub(crate) fn span_ns(&mut self, ticks: u64) -> u64 {
        (ticks as f64 * self.ns_per_tick()) as u64
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ticks_increase() {
        let a = ticks();
        let b = ticks();
        assert!(b >= a);
    }

    #[test]
    fn calibration_matches_os_clock() {
        let mut c = Calibration::start();
        let t0 = ticks();
        #[allow(
            clippy::disallowed_methods,
            reason = "the profiler's clock, not the simulation"
        )]
        let i0 = Instant::now();
        std::thread::sleep(std::time::Duration::from_millis(20));
        let elapsed_os = i0.elapsed().as_nanos() as f64;
        let elapsed_ticks = ticks() - t0;
        c.update();
        let elapsed_trace = c.span_ns(elapsed_ticks) as f64;
        let err = (elapsed_trace - elapsed_os).abs() / elapsed_os;
        assert!(err < 0.01, "calibrated time off by {:.3}%", err * 100.0);
    }
}
