//! # kiln-trace
//!
//! Where does the time go? Frame timing, profiling zones, counters, and
//! export to Perfetto, built before anything else so that every later piece
//! is measured from its first line.
//!
//! ```
//! # fn update() {} fn render() {}
//! loop {
//!     {
//!         kiln_trace::zone!("update");      // times the rest of this block
//!         update();
//!     }
//!     {
//!         kiln_trace::zone!("render");
//!         render();
//!     }
//!     kiln_trace::counter!("entities", 42);
//!     kiln_trace::end_frame();               // once per frame, main thread
//! #   break;
//! }
//! let stats = kiln_trace::frame_stats();     // p50 / p99 / worst frame times
//! # let _ = stats;
//! // kiln_trace::export_perfetto("trace.pftrace")?; then open ui.perfetto.dev
//! ```
//!
//! ## How it works
//! - A **zone** reads the CPU's cycle counter when it opens and again when its
//!   guard is dropped, then appends a 16-byte record to its thread's own
//!   buffer. About 16 ns, no locks, no allocation (docs/DECISIONS.md D9–D11).
//! - Once per frame each thread hands its batch to a shared collector, which
//!   keeps the last few seconds in fixed-size ring buffers. Memory never grows.
//! - Ticks become nanoseconds using a rate measured continuously against the
//!   OS clock (D10).
//! - **Export** writes Perfetto's native protobuf format (D12).
//!
//! ## The `enabled` feature
//! Off by default; the `kiln` crate turns it on. When off, [`zone!`] and
//! [`counter!`] compile to nothing (their arguments aren't even evaluated),
//! so profiling costs zero in a shipping build. Frame timing ([`end_frame`],
//! [`frame_stats`]) always works.
//!
//! ## Threads
//! Zones work on any thread. A thread registers itself the first time it
//! records, allocating its buffers (about 1 MB) unless it takes over the
//! slot of an exited thread with the same name, whose buffers it then
//! reuses. Prefer long-lived worker threads all the same: starting a thread
//! allocates in std itself. The main thread is flushed by [`end_frame`];
//! other threads call [`flush_thread`] at the end of their work each frame,
//! and are flushed automatically when they exit.

mod clock;
mod collector;
mod event;
mod local;
mod perfetto;
mod ring;
mod snapshot;

pub use snapshot::TraceSnapshot;

use collector::collector;
use local::LOCAL;
use std::io::{self, Write};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

/// Ticks of waiting reported for the current frame ([`add_wait`]).
static FRAME_WAIT: AtomicU64 = AtomicU64::new(0);

#[doc(hidden)]
pub use local::{ZoneGuard, ZoneName, record_counter};

/// Times the rest of the enclosing block as a named zone.
///
/// ```
/// fn physics() {
///     kiln_trace::zone!("physics");
///     // ... everything until the end of the function is timed
/// }
/// # physics();
/// ```
///
/// The name must be a `&'static str` (a string literal). Zones nest: a zone
/// opened inside another becomes its child in the flame chart.
#[cfg(feature = "enabled")]
#[macro_export]
macro_rules! zone {
    ($name:expr) => {
        let _kiln_zone = $crate::ZoneGuard::begin({
            static NAME: $crate::ZoneName = $crate::ZoneName::new($name);
            &NAME
        });
    };
}

/// Times the rest of the enclosing block as a named zone (disabled: does
/// nothing).
#[cfg(not(feature = "enabled"))]
#[macro_export]
macro_rules! zone {
    ($name:expr) => {};
}

/// Records a named number for this frame, e.g. `counter!("entities", n)`.
/// Shown as a graph in Perfetto and as a value in the overlay. Any numeric
/// type works.
#[cfg(feature = "enabled")]
#[macro_export]
macro_rules! counter {
    ($name:expr, $value:expr) => {
        $crate::record_counter(
            {
                static NAME: $crate::ZoneName = $crate::ZoneName::new($name);
                &NAME
            },
            ($value) as f64,
        )
    };
}

/// Records a named number for this frame (disabled: does nothing, and the
/// value is not evaluated).
#[cfg(not(feature = "enabled"))]
#[macro_export]
macro_rules! counter {
    ($name:expr, $value:expr) => {{
        let _ = || ($value);
    }};
}

/// Marks the end of a frame. Call once per frame, from the main thread.
///
/// Records the frame's duration and hands the main thread's recorded zones to
/// the collector.
pub fn end_frame() {
    let now = clock::ticks();
    flush_thread();
    let wait = FRAME_WAIT.swap(0, Relaxed);
    collector().end_frame(now, wait);
}

/// Reports `ticks` (see [`now`]) of the current frame spent waiting rather
/// than working: for vsync, for the next screen buffer, for a frame-rate
/// limiter. The platform calls it around each wait, and [`FrameStats::cpu`]
/// is the frames' time without these waits. Lock-free; works with the
/// `enabled` feature off, like frame timing.
pub fn add_wait(ticks: u64) {
    FRAME_WAIT.fetch_add(ticks, Relaxed);
}

/// Reports one frame's GPU time, in milliseconds, for
/// [`FrameStats::gpu`]. The renderer's GPU timer reads a frame's time a
/// frame or two after it ran (D41); call this when it arrives.
pub fn add_gpu_frame(ms: f32) {
    collector().gpu_frame(ms);
}

/// The last completed frame's timing, as [`last_frame`] returns it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FrameTime {
    /// The frame's number: frames ended before it, from 0.
    pub index: u64,
    /// From the previous frame's end to this one's, in nanoseconds.
    pub total_ns: u64,
    /// The part spent waiting ([`add_wait`]).
    pub wait_ns: u64,
}

impl FrameTime {
    /// The CPU's part: the frame without its waits, in nanoseconds.
    #[must_use]
    pub fn cpu_ns(&self) -> u64 {
        self.total_ns - self.wait_ns
    }
}

/// The last completed frame's timing, or `None` before the first
/// [`end_frame`]. Cheap (one lock, no search): the overlay reads it every
/// frame.
#[must_use]
pub fn last_frame() -> Option<FrameTime> {
    collector().last_frame()
}

/// Hands this thread's recorded zones to the collector. Worker threads call
/// it at the end of their work each frame. (The main thread doesn't need to:
/// [`end_frame`] does it.)
///
/// A thread also flushes when it exits, but don't rely on that to land zones
/// in a particular frame: `std::thread::scope` returns once its threads'
/// closures have returned, which can be before a thread has finished
/// exiting. Call this at the end of the closure, or `join` the thread.
pub fn flush_thread() {
    LOCAL.with_borrow_mut(local::Local::flush);
}

/// The current time on the trace's clock, in raw ticks (the CPU's
/// time-stamp counter on x86-64; D9). Zones and frames are measured in
/// these. Convert with [`ns_per_tick`].
#[inline]
#[must_use]
pub fn now() -> u64 {
    clock::ticks()
}

/// Nanoseconds per tick of the trace's clock, measured against the OS clock
/// over the whole run so far (D10). Changes slightly as the measurement
/// improves; doesn't allocate.
#[must_use]
pub fn ns_per_tick() -> f64 {
    collector().calib.ns_per_tick()
}

/// Records a span of GPU work, from `start` to `end` in trace ticks (see
/// [`now`]), on the "GPU" track of the Perfetto export (D41). The renderer
/// calls this once per timed render pass, a frame or two after the pass ran,
/// once the GPU's timestamps have been read back and converted to the CPU's
/// clock.
///
/// Takes the collector's lock: meant for a handful of calls per frame. It
/// allocates only the first time it sees a `name`.
pub fn gpu_zone(name: &'static str, start: u64, end: u64) {
    collector().gpu_zone(name, start, end);
}

/// Records one run of the audio callback, from `start` to `end` in trace
/// ticks (see [`now`]), on the "audio" track of the Perfetto export
/// (D129). The callback can't take the collector's lock (it may never
/// wait), so it reads [`now`] at its start and end and sends the pair to
/// the main thread, which calls this; `kiln-audio` does it each frame.
///
/// Takes the collector's lock: meant for a handful of calls per frame. It
/// allocates only the first time it sees a `name`.
pub fn audio_zone(name: &'static str, start: u64, end: u64) {
    collector().audio_zone(name, start, end);
}

/// Names the calling thread in exported traces (e.g. "main", "render 3").
/// Without it, the thread's own name is used, or "thread N".
pub fn set_thread_name(name: &str) {
    LOCAL.with_borrow_mut(|l| {
        if l.thread == 0 {
            l.init(Some(name));
        } else {
            collector().rename_thread(l.thread, name);
        }
    });
}

/// Frame time statistics. Percentiles show stutter that averages hide: p99 is
/// the frame time that 99% of frames were faster than.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct FrameStats {
    /// Frames recorded so far (up to the history size).
    pub frames: u32,
    /// The most recent frame, in milliseconds.
    pub last_ms: f32,
    /// Median frame time over the last 512 frames.
    pub p50_ms: f32,
    /// 99th-percentile frame time over the last 512 frames.
    pub p99_ms: f32,
    /// Slowest frame in the last 512.
    pub worst_ms: f32,
    /// The same frames' CPU time: each frame without its waits
    /// ([`add_wait`]).
    pub cpu: Spread,
    /// GPU time over the last 512 frames reported with [`add_gpu_frame`];
    /// all zero if none were.
    pub gpu: Spread,
    /// How many GPU times [`gpu`](FrameStats::gpu) covers.
    pub gpu_frames: u32,
    /// Zones lost because a thread recorded more than its buffer holds
    /// between flushes. Should always be 0.
    pub dropped_zones: u64,
    /// Counter samples lost the same way. Should always be 0.
    pub dropped_counters: u64,
}

/// Frame time statistics over the last 512 frames. Doesn't allocate.
#[must_use]
pub fn frame_stats() -> FrameStats {
    collector().frame_stats()
}

/// Median, 99th percentile and worst of a set of times, in milliseconds.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Spread {
    /// The median.
    pub p50_ms: f32,
    /// 99% are at most this.
    pub p99_ms: f32,
    /// The largest.
    pub worst_ms: f32,
}

/// A recorded zone, as returned by [`last_frame_zones`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ZoneView {
    /// The zone's name.
    pub name: &'static str,
    /// Which thread recorded it (1 = the first thread that recorded).
    pub thread: u16,
    /// Nesting depth: 0 for an outermost zone.
    pub depth: u8,
    /// Start, in nanoseconds after the frame started.
    pub start_ns: u64,
    /// Duration in nanoseconds.
    pub dur_ns: u64,
}

/// Fills `out` with the zones that started in the last completed frame:
/// everything a flame chart needs. They come grouped by thread and, within
/// a thread, in the order they ended (an inner zone before its outer one).
/// Not sorted by start time: sorting was 90% of the call's cost (D52), and
/// a flame chart doesn't need it; sort `out` yourself to print a list.
/// Reuses `out`'s memory, so it doesn't allocate once `out` has grown to
/// fit.
pub fn last_frame_zones(out: &mut Vec<ZoneView>) {
    collector().last_frame_zones(out);
}

/// A counter's value, as returned by [`last_frame_counters`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CounterView {
    /// The counter's name.
    pub name: &'static str,
    /// Its last value during the frame.
    pub value: f64,
}

/// Fills `out` with the last value of each counter recorded during the last
/// completed frame, sorted by name.
pub fn last_frame_counters(out: &mut Vec<CounterView>) {
    collector().last_frame_counters(out);
}

/// Writes everything recorded (the last few seconds) as a Perfetto trace.
/// Open it at <https://ui.perfetto.dev>.
///
/// Allocates and takes a few milliseconds: call it on demand (a key press),
/// not every frame. Flushes the calling thread first.
///
/// # Errors
/// Any error from creating or writing the file.
pub fn export_perfetto(path: impl AsRef<Path>) -> io::Result<()> {
    let mut file = io::BufWriter::new(std::fs::File::create(path)?);
    write_perfetto(&mut file)?;
    file.flush()
}

/// Like [`export_perfetto`], but writes to any [`Write`] destination.
///
/// # Errors
/// Any error from `w`.
pub fn write_perfetto(w: &mut impl Write) -> io::Result<()> {
    let mut snapshot = TraceSnapshot::new();
    snapshot_into(&mut snapshot);
    let mut bytes = Vec::new();
    snapshot.encode_perfetto(&mut bytes);
    w.write_all(&bytes)
}

/// Copies everything recorded into `snapshot`, reusing its memory, so it
/// can be encoded later on another thread without holding up the
/// recording threads (D54). Holds the collector's lock only for the copy:
/// about 0.1–0.3 ms with full history in reused memory, a few ms the first
/// time. Flushes the calling thread first.
pub fn snapshot_into(snapshot: &mut TraceSnapshot) {
    flush_thread();
    collector().snapshot_into(snapshot);
}
