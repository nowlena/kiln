//! The global collector: where every thread's recorded zones end up, plus
//! the frame history and the interned names.
//!
//! Recording never touches this. Each thread records into its own buffer
//! (`local.rs`) with no locks, and hands the whole batch over here once per
//! frame. So the lock is taken a few times per frame, not per zone.

use crate::clock::{Calibration, ticks};
use crate::event::{CounterEvent, FrameRecord, ZoneEvent};
use crate::local::Local;
use crate::ring::Ring;
use std::sync::{LazyLock, Mutex, MutexGuard, PoisonError};

/// Zones kept per thread: 262,144 (4 MB). At 1,000 zones per frame and 60
/// frames per second, that is about 4 seconds of history.
pub(crate) const THREAD_ZONE_HISTORY: usize = 1 << 18;
/// Counter samples kept per thread.
pub(crate) const THREAD_COUNTER_HISTORY: usize = 1 << 14;
/// Frames kept (about 17 seconds at 60 FPS).
pub(crate) const FRAME_HISTORY: usize = 1024;
/// GPU zones kept: 16 passes per frame for the whole frame history.
pub(crate) const GPU_ZONE_HISTORY: usize = 1 << 14;
/// Frame statistics look at this many recent frames.
pub(crate) const STATS_WINDOW: usize = 512;

/// Name id 0 means "not registered yet"; this is what id 1 means.
pub(crate) const TOO_MANY_NAMES: u16 = 1;

pub(crate) struct ThreadData {
    pub name: String,
    /// False once the thread has exited; the slot can then be reused.
    pub alive: bool,
    /// The thread had no name of its own (so any unnamed thread may reuse
    /// the slot).
    pub unnamed: bool,
    pub zones: Ring<ZoneEvent>,
    pub counters: Ring<CounterEvent>,
    pub dropped: u64,
    /// The per-thread recording buffers of the thread that last used this
    /// slot, kept when it exited so the next thread to take the slot reuses
    /// them instead of allocating its own (docs/DECISIONS.md D19).
    pub spare_zones: Vec<ZoneEvent>,
    /// As `spare_zones`, for counters.
    pub spare_counters: Vec<CounterEvent>,
}

/// What [`Collector::register_thread`] hands a new thread.
pub(crate) struct Registration {
    /// The thread's id (starting at 1).
    pub id: u16,
    /// Recording buffers left by a previous thread in this slot: empty, and
    /// with no capacity if there was none.
    pub zones: Vec<ZoneEvent>,
    /// As `zones`, for counters.
    pub counters: Vec<CounterEvent>,
}

pub(crate) struct Collector {
    /// Interned zone and counter names; the index is the id.
    pub names: Vec<&'static str>,
    /// Registered threads; thread id `n` is at index `n - 1`.
    pub threads: Vec<ThreadData>,
    pub frames: Ring<FrameRecord>,
    /// Spans of GPU work, already in CPU ticks, on the "GPU" track.
    pub gpu_zones: Ring<ZoneEvent>,
    /// Tick count at which the current frame started.
    pub frame_start: u64,
    pub calib: Calibration,
    /// Scratch space for percentile calculations (allocated once).
    scratch: Vec<u64>,
}

static COLLECTOR: LazyLock<Mutex<Collector>> = LazyLock::new(|| Mutex::new(Collector::new()));

/// Locks the collector. A panic on another thread while holding the lock
/// doesn't make the data unusable, so a poisoned lock is simply taken over.
pub(crate) fn collector() -> MutexGuard<'static, Collector> {
    COLLECTOR.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Collector {
    fn new() -> Collector {
        let mut names = Vec::with_capacity(1024);
        names.push("<unregistered>");
        names.push("<too many names>");
        Collector {
            names,
            threads: Vec::with_capacity(64),
            frames: Ring::new(FRAME_HISTORY),
            gpu_zones: Ring::new(GPU_ZONE_HISTORY),
            frame_start: ticks(),
            calib: Calibration::start(),
            scratch: Vec::with_capacity(STATS_WINDOW),
        }
    }

    /// Returns the id for `name`, adding it if new. Runs once per call site.
    pub(crate) fn intern(&mut self, name: &'static str) -> u16 {
        if let Some(i) = self.names.iter().position(|&n| n == name) {
            return i as u16;
        }
        if self.names.len() > usize::from(u16::MAX) {
            return TOO_MANY_NAMES;
        }
        self.names.push(name);
        (self.names.len() - 1) as u16
    }

    /// Registers a thread and returns its id (starting at 1), with any
    /// recording buffers a previous thread left in the slot.
    ///
    /// A slot left by a thread that exited is reused when the new thread has
    /// the same name (or both are unnamed). So a game that starts a fresh
    /// "worker" thread every frame keeps one history and one timeline row,
    /// instead of allocating 4 MB per thread forever, and reuses the dead
    /// thread's 1 MB recording buffers too.
    pub(crate) fn register_thread(&mut self, name: Option<&str>) -> Registration {
        let reusable = self.threads.iter().position(|t| {
            !t.alive
                && match name {
                    Some(n) => !t.unnamed && t.name == n,
                    None => t.unnamed,
                }
        });
        if let Some(i) = reusable {
            let t = &mut self.threads[i];
            t.alive = true;
            return Registration {
                id: (i + 1) as u16,
                zones: std::mem::take(&mut t.spare_zones),
                counters: std::mem::take(&mut t.spare_counters),
            };
        }
        let id = self.threads.len() + 1;
        self.threads.push(ThreadData {
            name: name.map_or_else(|| format!("thread {id}"), str::to_owned),
            alive: true,
            unnamed: name.is_none(),
            zones: Ring::new(THREAD_ZONE_HISTORY),
            counters: Ring::new(THREAD_COUNTER_HISTORY),
            dropped: 0,
            spare_zones: Vec::new(),
            spare_counters: Vec::new(),
        });
        Registration {
            id: id as u16,
            zones: Vec::new(),
            counters: Vec::new(),
        }
    }

    /// Renames a registered thread.
    pub(crate) fn rename_thread(&mut self, id: u16, name: &str) {
        let t = &mut self.threads[usize::from(id) - 1];
        name.clone_into(&mut t.name);
        t.unnamed = false;
    }

    /// Marks a thread as exited, freeing its slot (and its recording
    /// buffers, which `local` has just flushed) for reuse.
    pub(crate) fn thread_exited(&mut self, local: &mut Local) {
        let t = &mut self.threads[usize::from(local.thread) - 1];
        t.alive = false;
        t.spare_zones = std::mem::take(&mut local.zones);
        t.spare_counters = std::mem::take(&mut local.counters);
    }

    /// Moves a thread's batch of recorded events into history.
    pub(crate) fn absorb(&mut self, local: &mut Local) {
        let t = &mut self.threads[usize::from(local.thread) - 1];
        t.zones.extend_from_slice(&local.zones);
        t.counters.extend_from_slice(&local.counters);
        t.dropped += local.dropped;
        local.zones.clear();
        local.counters.clear();
        local.dropped = 0;
    }

    /// Records a span of GPU work. Allocates only the first time a name is
    /// seen (interning it).
    pub(crate) fn gpu_zone(&mut self, name: &'static str, start: u64, end: u64) {
        let name = self.intern(name);
        self.gpu_zones.push(ZoneEvent::new(start, end, name, 0));
    }

    /// Closes the current frame at tick `now`.
    pub(crate) fn end_frame(&mut self, now: u64) {
        self.frames.push(FrameRecord {
            start: self.frame_start,
            end: now,
        });
        self.frame_start = now;
        self.calib.update();
    }

    /// Frame time statistics over the last `STATS_WINDOW` frames.
    pub(crate) fn frame_stats(&mut self) -> crate::FrameStats {
        let n = self.frames.len().min(STATS_WINDOW);
        let mut stats = crate::FrameStats {
            frames: self.frames.len() as u32,
            dropped_zones: self.threads.iter().map(|t| t.dropped).sum(),
            ..crate::FrameStats::default()
        };
        if n == 0 {
            return stats;
        }
        self.scratch.clear();
        self.scratch
            .extend(self.frames.iter().rev().take(n).map(|f| f.end - f.start));
        let last = self.scratch[0];
        let ms_per_tick = self.calib.ns_per_tick() * 1e-6;
        let to_ms = |t: u64| (t as f64 * ms_per_tick) as f32;
        // Nearest-rank percentiles, found without a full sort.
        let rank = |p: f64| ((p * n as f64).ceil() as usize).clamp(1, n) - 1;
        let p50 = *self.scratch.select_nth_unstable(rank(0.50)).1;
        let p99 = *self.scratch.select_nth_unstable(rank(0.99)).1;
        let worst = self.scratch.iter().copied().max().unwrap_or(0);
        stats.last_ms = to_ms(last);
        stats.p50_ms = to_ms(p50);
        stats.p99_ms = to_ms(p99);
        stats.worst_ms = to_ms(worst);
        stats
    }

    /// The zones (on every thread) that started during the last completed
    /// frame, ordered by thread and start time.
    pub(crate) fn last_frame_zones(&mut self, out: &mut Vec<crate::ZoneView>) {
        out.clear();
        let Some(frame) = self.frames.last() else {
            return;
        };
        let ns_per_tick = self.calib.ns_per_tick();
        for (i, t) in self.threads.iter().enumerate() {
            for e in t.zones.iter().rev() {
                // History is ordered by end time, so once zones end before the
                // frame starts, everything older does too.
                if e.end() < frame.start {
                    break;
                }
                if e.start >= frame.start && e.start < frame.end {
                    out.push(crate::ZoneView {
                        name: self.names[usize::from(e.name())],
                        thread: (i + 1) as u16,
                        depth: e.depth(),
                        start_ns: ((e.start - frame.start) as f64 * ns_per_tick) as u64,
                        dur_ns: (e.dur() as f64 * ns_per_tick) as u64,
                    });
                }
            }
        }
        out.sort_unstable_by_key(|z| (z.thread, z.start_ns, z.depth));
    }

    /// The last value of each counter recorded during the last completed
    /// frame.
    pub(crate) fn last_frame_counters(&self, out: &mut Vec<crate::CounterView>) {
        out.clear();
        let Some(frame) = self.frames.last() else {
            return;
        };
        for t in &self.threads {
            for c in t.counters.iter().rev() {
                if c.ticks < frame.start {
                    break;
                }
                if c.ticks < frame.end {
                    let name = self.names[usize::from(c.name)];
                    if !out.iter().any(|v| v.name == name) {
                        out.push(crate::CounterView {
                            name,
                            value: c.value,
                        });
                    }
                }
            }
        }
        out.sort_unstable_by_key(|c| c.name);
    }
}
