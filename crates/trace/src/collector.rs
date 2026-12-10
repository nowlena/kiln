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
    /// Counter samples lost because the thread's buffer was full.
    pub dropped_counters: u64,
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
    /// The audio callback's runs, on the "audio" track (D129).
    pub audio_zones: Ring<ZoneEvent>,
    /// Recent frames' GPU times in ms, as the renderer reports them (a
    /// frame or two late).
    gpu_frames: Ring<f32>,
    /// Frames ended so far.
    frame_count: u64,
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
            audio_zones: Ring::new(GPU_ZONE_HISTORY),
            gpu_frames: Ring::new(STATS_WINDOW),
            frame_count: 0,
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
            dropped_counters: 0,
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
        t.dropped_counters += local.dropped_counters;
        local.zones.clear();
        local.counters.clear();
        local.dropped = 0;
        local.dropped_counters = 0;
    }

    /// Records a span of GPU work. Allocates only the first time a name is
    /// seen (interning it).
    pub(crate) fn gpu_zone(&mut self, name: &'static str, start: u64, end: u64) {
        let name = self.intern(name);
        self.gpu_zones.push(ZoneEvent::new(start, end, name, 0));
    }

    /// Records a run of the audio callback. Allocates only the first time
    /// a name is seen.
    pub(crate) fn audio_zone(&mut self, name: &'static str, start: u64, end: u64) {
        let name = self.intern(name);
        self.audio_zones.push(ZoneEvent::new(start, end, name, 0));
    }

    /// Closes the current frame at tick `now`, `wait` ticks of which were
    /// spent waiting.
    pub(crate) fn end_frame(&mut self, now: u64, wait: u64) {
        let start = self.frame_start;
        self.frames.push(FrameRecord {
            start,
            end: now,
            wait: wait.min(now.saturating_sub(start)),
        });
        self.frame_start = now;
        self.frame_count += 1;
        self.calib.update();
    }

    /// Records a frame's GPU time.
    pub(crate) fn gpu_frame(&mut self, ms: f32) {
        self.gpu_frames.push(ms);
    }

    /// The last completed frame.
    pub(crate) fn last_frame(&mut self) -> Option<crate::FrameTime> {
        let f = self.frames.last()?;
        let ns_per_tick = self.calib.ns_per_tick();
        let ns = |t: u64| (t as f64 * ns_per_tick) as u64;
        Some(crate::FrameTime {
            index: self.frame_count - 1,
            total_ns: ns(f.end - f.start),
            wait_ns: ns(f.wait),
        })
    }

    /// Frame time statistics over the last `STATS_WINDOW` frames.
    pub(crate) fn frame_stats(&mut self) -> crate::FrameStats {
        let n = self.frames.len().min(STATS_WINDOW);
        let mut stats = crate::FrameStats {
            frames: self.frames.len() as u32,
            gpu_frames: self.gpu_frames.len() as u32,
            dropped_zones: self.threads.iter().map(|t| t.dropped).sum(),
            dropped_counters: self.threads.iter().map(|t| t.dropped_counters).sum(),
            ..crate::FrameStats::default()
        };
        let ms_per_tick = self.calib.ns_per_tick() * 1e-6;
        let to_ms = |t: u64| (t as f64 * ms_per_tick) as f32;
        if n > 0 {
            self.scratch.clear();
            self.scratch
                .extend(self.frames.iter().rev().take(n).map(|f| f.end - f.start));
            stats.last_ms = to_ms(self.scratch[0]);
            let s = spread(&mut self.scratch);
            (stats.p50_ms, stats.p99_ms, stats.worst_ms) = (to_ms(s[0]), to_ms(s[1]), to_ms(s[2]));
            self.scratch.clear();
            self.scratch.extend(
                self.frames
                    .iter()
                    .rev()
                    .take(n)
                    .map(|f| f.end - f.start - f.wait),
            );
            let s = spread(&mut self.scratch);
            stats.cpu = crate::Spread {
                p50_ms: to_ms(s[0]),
                p99_ms: to_ms(s[1]),
                worst_ms: to_ms(s[2]),
            };
        }
        if self.gpu_frames.len() > 0 {
            // As whole nanoseconds, so the same selection works.
            self.scratch.clear();
            self.scratch
                .extend(self.gpu_frames.iter().map(|&ms| (ms.max(0.0) * 1e6) as u64));
            let s = spread(&mut self.scratch);
            let ms = |ns: u64| (ns as f64 * 1e-6) as f32;
            stats.gpu = crate::Spread {
                p50_ms: ms(s[0]),
                p99_ms: ms(s[1]),
                worst_ms: ms(s[2]),
            };
        }
        stats
    }

    /// The zones (on every thread) that started during the last completed
    /// frame, grouped by thread; within a thread, in the order they ended.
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
        // No sort: a flame chart needs no order, and sorting was 90% of
        // this call's cost (D52). Read newest first, so reverse each
        // thread's run back into recording order.
        let mut from = 0;
        while from < out.len() {
            let thread = out[from].thread;
            let len = out[from..]
                .iter()
                .take_while(|z| z.thread == thread)
                .count();
            out[from..from + len].reverse();
            from += len;
        }
    }

    /// Copies everything held into `s`, reusing its memory.
    pub(crate) fn snapshot_into(&self, s: &mut crate::TraceSnapshot) {
        s.names.clone_from(&self.names);
        s.threads.truncate(self.threads.len());
        while s.threads.len() < self.threads.len() {
            s.threads.push(crate::snapshot::ThreadSnapshot::default());
        }
        for (to, from) in s.threads.iter_mut().zip(&self.threads) {
            from.name.clone_into(&mut to.name);
            copy_ring(&from.zones, &mut to.zones);
            copy_ring(&from.counters, &mut to.counters);
        }
        copy_ring(&self.frames, &mut s.frames);
        copy_ring(&self.gpu_zones, &mut s.gpu_zones);
        copy_ring(&self.audio_zones, &mut s.audio_zones);
        s.calib = Some(self.calib);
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

/// `v` sorted just enough to read it: nearest-rank p50, p99 and the
/// largest value, found without a full sort. `v` must not be empty.
fn spread(v: &mut [u64]) -> [u64; 3] {
    let n = v.len();
    let rank = |p: f64| ((p * n as f64).ceil() as usize).clamp(1, n) - 1;
    let p50 = *v.select_nth_unstable(rank(0.50)).1;
    let p99 = *v.select_nth_unstable(rank(0.99)).1;
    let worst = v.iter().copied().max().unwrap_or(0);
    [p50, p99, worst]
}

/// Replaces `to`'s contents with the ring's, oldest first.
fn copy_ring<T: Copy + Default>(ring: &Ring<T>, to: &mut Vec<T>) {
    let (a, b) = ring.as_slices();
    to.clear();
    to.reserve(a.len() + b.len());
    to.extend_from_slice(a);
    to.extend_from_slice(b);
}
