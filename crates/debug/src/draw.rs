//! Debug draw (D53): free functions that queue shapes on the calling
//! thread, drawn by the overlay at the end of the frame.
//!
//! Each thread queues into its own buffers (a `thread_local!`), as cheap as
//! pushing to a `&mut Vec`: no lock per shape. The main thread's shapes are
//! drawn directly; another thread hands its batch over once, under one
//! lock, with [`flush_thread`].
//!
//! **How long a shape lasts** (Bevy's rule): shapes queued during a tick
//! stay until the next tick runs, so a 144 Hz frame that runs no tick still
//! shows them, and a frame that runs three ticks shows only the last one's.
//! Shapes queued anywhere else (in `render`) last one frame.
//!
//! Another thread's shapes follow the main thread: queued while the main
//! thread is inside a tick (a job pool's worker running the tick's jobs),
//! they are that tick's and last until the next one, whenever the worker
//! hands them over (D90, R7: they used to show for one frame only, as
//! workers hand over when going idle, usually after the tick ended).
//!
//! Without the `enabled` feature every function here is empty and
//! `#[inline]`, so the calls compile to nothing.

// With the feature off the functions keep their signatures but use nothing.
#![cfg_attr(not(feature = "enabled"), allow(unused_variables))]

use kiln_math::{Aabb, Color, Mat4, Vec2, Vec3};
use kiln_render::{Canvas, Lines3d};

/// 3D segments one queue holds. Shapes beyond it are dropped and counted
/// ([`DrawStats::dropped`]), never allocated for (D53).
pub const LINE_CAPACITY: usize = 8192;
/// 2D primitives (screen lines and rects) one queue holds.
pub const SHAPE_CAPACITY: usize = 8192;
/// Text labels one queue holds.
pub const TEXT_CAPACITY: usize = 512;
/// Characters of text one queue holds, over all its labels.
pub const CHAR_CAPACITY: usize = 16 * 1024;

/// Width of 3D debug lines, in pixels.
const LINE_WIDTH: f32 = 1.5;
/// Width of 2D debug lines, in pixels.
const SCREEN_LINE_WIDTH: f32 = 1.0;
/// Segments per circle of a sphere: one every 15° (D53).
pub(crate) const CIRCLE_SEGMENTS: usize = 24;

/// A queued text label: where, and which characters of [`Shapes::chars`].
#[derive(Clone, Copy, Debug)]
pub(crate) struct TextItem {
    /// A world point, or (x, y) pixels for screen text.
    pub at: Vec3,
    pub screen: bool,
    pub color: Color,
    pub start: u32,
    pub end: u32,
}

/// One batch of queued shapes.
#[derive(Debug, Default)]
pub(crate) struct Shapes {
    pub lines: Lines3d,
    pub canvas: Canvas,
    pub texts: Vec<TextItem>,
    pub chars: String,
    reserved: bool,
}

impl Shapes {
    /// Reserves the fixed capacities, once: at [`reserve_thread`], or else
    /// the first time a shape is queued.
    #[cfg_attr(not(feature = "enabled"), allow(dead_code))]
    fn reserve(&mut self) {
        if !self.reserved {
            self.reserved = true;
            self.lines = Lines3d::with_capacity(LINE_CAPACITY);
            self.canvas = Canvas::with_capacity(SHAPE_CAPACITY);
            self.texts = Vec::with_capacity(TEXT_CAPACITY);
            self.chars = String::with_capacity(CHAR_CAPACITY);
        }
    }

    /// Empties the batch, keeping its memory.
    #[cfg_attr(not(feature = "enabled"), allow(dead_code))]
    pub fn clear(&mut self) {
        self.lines.clear();
        self.canvas.clear();
        self.texts.clear();
        self.chars.clear();
    }

    /// Whether nothing is queued.
    pub fn is_empty(&self) -> bool {
        self.lines.is_empty() && self.canvas.is_empty() && self.texts.is_empty()
    }

    /// Room for `n` more 3D segments? Counts them as dropped if not.
    fn room_lines(&mut self, n: usize) -> bool {
        self.reserve();
        fits(self.lines.len() + n <= LINE_CAPACITY, n)
    }

    /// Room for `n` more 2D primitives? Counts them as dropped if not.
    fn room_shapes(&mut self, n: usize) -> bool {
        self.reserve();
        fits(self.canvas.len() + n <= SHAPE_CAPACITY, n)
    }

    /// Queues a label, if it fits.
    fn text(&mut self, at: Vec3, screen: bool, color: Color, text: &str) {
        self.reserve();
        let ok = self.texts.len() < TEXT_CAPACITY && self.chars.len() + text.len() <= CHAR_CAPACITY;
        if fits(ok, 1) {
            #[allow(clippy::cast_possible_truncation, reason = "under CHAR_CAPACITY")]
            let start = self.chars.len() as u32;
            self.chars.push_str(text);
            #[allow(clippy::cast_possible_truncation, reason = "under CHAR_CAPACITY")]
            let end = self.chars.len() as u32;
            self.texts.push(TextItem {
                at,
                screen,
                color,
                start,
                end,
            });
        }
    }

    /// Appends `other`'s shapes, as far as they fit.
    #[cfg_attr(not(feature = "enabled"), allow(dead_code))]
    fn extend_from(&mut self, other: &Shapes) {
        if other.is_empty() {
            return;
        }
        if self.room_lines(other.lines.len()) {
            self.lines.extend_from(&other.lines);
        }
        if self.room_shapes(other.canvas.len()) {
            self.canvas.extend_from(&other.canvas);
        }
        for t in &other.texts {
            let text = &other.chars[t.start as usize..t.end as usize];
            self.text(t.at, t.screen, t.color, text);
        }
    }

    /// A circle of `CIRCLE_SEGMENTS` segments around `center`, in the plane
    /// of the unit vectors `u` and `v`.
    fn circle(&mut self, center: Vec3, u: Vec3, v: Vec3, radius: f32, color: Color) {
        let point = |i: usize| {
            let (s, c) = circle_point(i);
            center + (u * c + v * s) * radius
        };
        let mut prev = point(0);
        for i in 1..=CIRCLE_SEGMENTS {
            let next = point(i);
            self.lines.line(prev, next, LINE_WIDTH, color);
            prev = next;
        }
    }

    /// Half of [`circle`](Shapes::circle): from `u` over `v` to `-u`.
    fn half_circle(&mut self, center: Vec3, u: Vec3, v: Vec3, radius: f32, color: Color) {
        let point = |i: usize| {
            let (s, c) = circle_point(i);
            center + (u * c + v * s) * radius
        };
        let mut prev = point(0);
        for i in 1..=CIRCLE_SEGMENTS / 2 {
            let next = point(i);
            self.lines.line(prev, next, LINE_WIDTH, color);
            prev = next;
        }
    }
}

/// `(sin, cos)` of the `i`th of `CIRCLE_SEGMENTS` steps around a circle,
/// from a table built once (kiln-math's deterministic `sin_cos`, D6).
fn circle_point(i: usize) -> (f32, f32) {
    static TABLE: std::sync::LazyLock<[(f32, f32); CIRCLE_SEGMENTS]> =
        std::sync::LazyLock::new(|| {
            std::array::from_fn(|i| {
                #[allow(clippy::cast_precision_loss, reason = "a small index")]
                let angle = i as f32 * std::f32::consts::TAU / CIRCLE_SEGMENTS as f32;
                kiln_math::sin_cos(angle)
            })
        });
    TABLE[i % CIRCLE_SEGMENTS]
}

/// `ok`, counting `n` dropped shapes when it is false.
fn fits(ok: bool, n: usize) -> bool {
    #[cfg(feature = "enabled")]
    if !ok {
        queue::DROPPED.fetch_add(n as u64, std::sync::atomic::Ordering::Relaxed);
    }
    ok
}

/// What the debug-draw queues hold, for the overlay.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DrawStats {
    /// 3D segments queued for this frame (the last tick's and the frame's).
    pub lines: usize,
    /// 2D primitives.
    pub shapes: usize,
    /// Text labels.
    pub texts: usize,
    /// Shapes dropped since the program started because a queue was full.
    pub dropped: u64,
}

#[cfg(feature = "enabled")]
mod queue {
    use super::Shapes;
    use std::cell::RefCell;
    use std::sync::atomic::{
        AtomicBool, AtomicU64, Ordering::Acquire, Ordering::Relaxed, Ordering::Release,
    };
    use std::sync::{Mutex, PoisonError};

    /// Shapes dropped because a queue was full.
    pub(super) static DROPPED: AtomicU64 = AtomicU64::new(0);
    /// Batches other threads handed over ([`super::flush_thread`]).
    static INBOX: Mutex<Option<Inbox>> = Mutex::new(None);
    /// Something is in the inbox: saves taking the lock when not.
    static INBOX_FULL: AtomicBool = AtomicBool::new(false);
    /// The main thread is inside a tick: other threads' shapes are tick
    /// shapes.
    static IN_TICK: AtomicBool = AtomicBool::new(false);
    /// Ticks started so far: stamps other threads' tick shapes.
    static TICKS: AtomicU64 = AtomicU64::new(0);

    #[derive(Default)]
    pub(super) struct Inbox {
        /// Tick shapes, all from tick `tick_stamp`.
        tick: Shapes,
        tick_stamp: u64,
        frame: Shapes,
    }

    /// [`Queue::mode`]: another thread.
    pub(super) const OTHER: u8 = 0;
    /// The main thread, outside a tick.
    pub(super) const MAIN: u8 = 1;
    /// The main thread, inside a tick.
    pub(super) const MAIN_IN_TICK: u8 = 2;

    #[derive(Default)]
    pub(super) struct Queue {
        /// Shapes from the latest tick; kept until the next tick starts.
        pub tick: Shapes,
        /// Shapes from outside ticks; drawn once, then cleared.
        pub frame: Shapes,
        /// Which batch the next shape goes into: [`OTHER`] for a thread
        /// that isn't the main one (until it runs a tick), [`MAIN`] or
        /// [`MAIN_IN_TICK`] for the main thread. One byte, one compare
        /// per shape.
        pub mode: u8,
        /// Another thread's: the tick its `tick` batch belongs to.
        pub tick_stamp: u64,
    }

    thread_local! {
        static QUEUE: RefCell<Queue> = RefCell::new(Queue::default());
    }

    /// Runs `f` on this thread's queue. Does nothing while the thread is
    /// being torn down.
    #[inline(always)]
    pub(super) fn with_queue(f: impl FnOnce(&mut Queue)) {
        let _ = QUEUE.try_with(|q| f(&mut q.borrow_mut()));
    }

    /// Runs `f` on the batch the next shape goes into.
    #[inline(always)]
    pub(super) fn with_current(f: impl FnOnce(&mut Shapes)) {
        with_queue(|q| {
            // One call of `f`, so its shape code is inlined once.
            let tick = match q.mode {
                MAIN_IN_TICK => true,
                MAIN => false,
                _ => other_thread_in_tick(q),
            };
            let batch = if tick { &mut q.tick } else { &mut q.frame };
            f(batch);
        });
    }

    /// Whether another thread's next shape is a tick shape: the main
    /// thread is inside a tick. Starts the thread's tick batch over when
    /// the tick is a new one: only the latest tick's shapes are kept (a
    /// frame that runs two ticks shows the second's).
    #[cold]
    #[inline(never)]
    fn other_thread_in_tick(q: &mut Queue) -> bool {
        if !IN_TICK.load(Acquire) {
            return false;
        }
        let tick = TICKS.load(Acquire);
        if q.tick_stamp != tick {
            q.tick.clear();
            q.tick_stamp = tick;
        }
        true
    }

    /// The main thread starts a tick.
    pub(super) fn begin_tick(q: &mut Queue) {
        q.mode = MAIN_IN_TICK;
        q.tick.clear();
        TICKS.fetch_add(1, Release);
        IN_TICK.store(true, Release);
    }

    /// The main thread ends its tick.
    pub(super) fn end_tick(q: &mut Queue) {
        q.mode = MAIN;
        IN_TICK.store(false, Release);
    }

    /// Moves another thread's batches into the inbox.
    pub(super) fn hand_over(q: &mut Queue) {
        if q.tick.is_empty() && q.frame.is_empty() {
            return;
        }
        let mut inbox = INBOX.lock().unwrap_or_else(PoisonError::into_inner);
        let inbox = inbox.get_or_insert_with(Inbox::default);
        if !q.tick.is_empty() {
            if q.tick_stamp > inbox.tick_stamp {
                // A newer tick: what the inbox holds is stale.
                inbox.tick.clear();
                inbox.tick_stamp = q.tick_stamp;
            }
            if q.tick_stamp == inbox.tick_stamp {
                inbox.tick.extend_from(&q.tick);
            }
            q.tick.clear();
        }
        inbox.frame.extend_from(&q.frame);
        q.frame.clear();
        INBOX_FULL.store(true, Release);
    }

    /// Reserves the inbox's memory.
    pub(super) fn reserve_inbox() {
        let mut inbox = INBOX.lock().unwrap_or_else(PoisonError::into_inner);
        let inbox = inbox.get_or_insert_with(Inbox::default);
        inbox.tick.reserve();
        inbox.frame.reserve();
    }

    /// The main thread takes in what other threads handed over: tick
    /// shapes of the latest tick join its tick batch (older ones are
    /// dropped), frame shapes its frame batch.
    pub(super) fn take_inbox(q: &mut Queue) {
        if !INBOX_FULL.swap(false, Acquire) {
            return;
        }
        let mut inbox = INBOX.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(i) = inbox.as_mut() {
            if i.tick_stamp == TICKS.load(Relaxed) {
                q.tick.extend_from(&i.tick);
            }
            i.tick.clear();
            q.frame.extend_from(&i.frame);
            i.frame.clear();
        }
    }
}

/// Runs `f` with the main thread's last-tick and this-frame shapes, after
/// taking in what other threads handed over. For the overlay's draw.
pub(crate) fn with_main(f: impl FnOnce(&Shapes, &Shapes)) {
    #[cfg(feature = "enabled")]
    queue::with_queue(|q| {
        queue::take_inbox(q);
        f(&q.tick, &q.frame);
    });
}

/// Ends the frame on the main thread: this frame's shapes are gone,
/// including any other thread handed over, so a frame that draws nothing
/// (minimized) lets nothing pile up (R16).
pub(crate) fn end_frame() {
    #[cfg(feature = "enabled")]
    queue::with_queue(|q| {
        queue::take_inbox(q);
        q.frame.clear();
    });
}

/// Reserves the calling thread's debug-draw queues now (about 1.1 MB:
/// one batch for shapes queued while the main thread is in a tick, one
/// for the rest), so that no shape it queues allocates in the middle of a
/// frame. A worker thread calls it once when it starts, as it names
/// itself for the trace; otherwise each batch is reserved by its first
/// shape. The runtime does the main thread's ([`reserve_main_thread`]).
pub fn reserve_thread() {
    #[cfg(feature = "enabled")]
    queue::with_queue(|q| {
        q.tick.reserve();
        q.frame.reserve();
    });
}

/// Reserves the main thread's queues (for ticks and for frames) and the
/// shared inbox other threads hand their shapes to. The runtime calls it
/// at startup, on the main thread.
pub fn reserve_main_thread() {
    #[cfg(feature = "enabled")]
    {
        queue::with_queue(|q| {
            q.mode = queue::MAIN;
            q.tick.reserve();
            q.frame.reserve();
        });
        queue::reserve_inbox();
    }
}

/// Starts a tick on this thread (the runtime calls it before each
/// `Game::update`): the last tick's shapes are cleared, and shapes queued
/// from now until [`end_tick`] last until the next tick.
#[inline]
pub fn begin_tick() {
    #[cfg(feature = "enabled")]
    queue::with_queue(queue::begin_tick);
}

/// Ends the tick [`begin_tick`] started. Shapes other threads queued
/// during the tick join it, whether handed over yet or later.
#[inline]
pub fn end_tick() {
    #[cfg(feature = "enabled")]
    queue::with_queue(|q| {
        queue::end_tick(q);
        queue::take_inbox(q);
    });
}

/// Hands the calling thread's queued shapes to the main thread, under one
/// lock. A thread of the game's own calls it when its work for the tick or
/// frame is done; the job pool's workers call it when they go idle (the
/// runtime passes it as `JobsConfig::on_idle`, D71). Shapes queued while
/// the main thread was in a tick last as that tick's shapes (until the
/// next tick), even when handed over after it ended; others join the next
/// frame. The main thread never needs it.
pub fn flush_thread() {
    #[cfg(feature = "enabled")]
    queue::with_queue(queue::hand_over);
}

/// What the calling thread's queues hold now (the main thread's: what the
/// overlay will draw, including what other threads handed over, R17).
#[must_use]
pub fn stats() -> DrawStats {
    #[cfg(feature = "enabled")]
    {
        let mut s = DrawStats {
            dropped: queue::DROPPED.load(std::sync::atomic::Ordering::Relaxed),
            ..DrawStats::default()
        };
        queue::with_queue(|q| {
            if q.mode != queue::OTHER {
                queue::take_inbox(q);
            }
            for b in [&q.tick, &q.frame] {
                s.lines += b.lines.len();
                s.shapes += b.canvas.len();
                s.texts += b.texts.len();
            }
        });
        s
    }
    #[cfg(not(feature = "enabled"))]
    DrawStats::default()
}

/// Queues `f`'s shapes into the current batch.
#[inline]
fn queue(f: impl FnOnce(&mut Shapes)) {
    #[cfg(feature = "enabled")]
    queue::with_current(f);
}

/// A 3D line from `a` to `b`.
#[inline]
pub fn line(a: Vec3, b: Vec3, color: Color) {
    queue(|s| {
        if s.room_lines(1) {
            s.lines.line(a, b, LINE_WIDTH, color);
        }
    });
}

/// An arrow from `from` to `to`, its head at `to`.
pub fn arrow(from: Vec3, to: Vec3, color: Color) {
    queue(|s| {
        if !s.room_lines(5) {
            return;
        }
        s.lines.line(from, to, LINE_WIDTH, color);
        let d = to - from;
        let len = d.length();
        if len <= 1e-6 {
            return;
        }
        let dir = d * (1.0 / len);
        // Any two directions square to the shaft.
        let side = if dir.y.abs() < 0.9 { Vec3::Y } else { Vec3::X };
        let p = dir.cross(side).normalize();
        let q = dir.cross(p);
        let head = len * 0.2;
        let base = to - dir * head;
        for w in [p, -p, q, -q] {
            s.lines.line(to, base + w * (head * 0.4), LINE_WIDTH, color);
        }
    });
}

/// The 12 edges of an axis-aligned box.
pub fn aabb(b: Aabb, color: Color) {
    queue(|s| {
        if s.room_lines(12) {
            s.lines.aabb(b, LINE_WIDTH, color);
        }
    });
}

/// The 12 edges of an oriented box: the cube from -1 to 1 on every axis,
/// moved by `transform` (scale it to the box's half-size, rotate, place).
pub fn obb(transform: &Mat4, color: Color) {
    queue(|s| {
        if s.room_lines(12) {
            s.lines.cube(transform, LINE_WIDTH, color);
        }
    });
}

/// A wire sphere: three circles of 24 segments, one round each axis.
pub fn sphere(center: Vec3, radius: f32, color: Color) {
    queue(|s| {
        if s.room_lines(3 * CIRCLE_SEGMENTS) {
            s.circle(center, Vec3::X, Vec3::Y, radius, color);
            s.circle(center, Vec3::Y, Vec3::Z, radius, color);
            s.circle(center, Vec3::Z, Vec3::X, radius, color);
        }
    });
}

/// A wire capsule: everything within `radius` of the segment `a`–`b`.
/// Two rings at each end, a half circle over each end in two planes, and
/// four lines along the side.
pub fn capsule(a: Vec3, b: Vec3, radius: f32, color: Color) {
    queue(|s| {
        if !s.room_lines(4 * CIRCLE_SEGMENTS + 4) {
            return;
        }
        let axis = b - a;
        let len = axis.length();
        let up = if len > 1e-6 {
            axis * (1.0 / len)
        } else {
            Vec3::Y
        };
        let side = if up.y.abs() < 0.9 { Vec3::Y } else { Vec3::X };
        let u = up.cross(side).normalize();
        let v = up.cross(u);
        s.circle(a, u, v, radius, color);
        s.circle(b, u, v, radius, color);
        for w in [u, v] {
            s.lines
                .line(a + w * radius, b + w * radius, LINE_WIDTH, color);
            s.lines
                .line(a - w * radius, b - w * radius, LINE_WIDTH, color);
            // The round ends: half circles in the planes of `w` and the axis.
            s.half_circle(b, w, up, radius, color);
            s.half_circle(a, w, -up, radius, color);
        }
    });
}

/// A wire circle round `center` in the plane of `u` and `v` (two unit
/// vectors at right angles): on the ground, `Vec3::X` and `Vec3::Z`.
pub fn circle(center: Vec3, u: Vec3, v: Vec3, radius: f32, color: Color) {
    queue(|s| {
        if s.room_lines(CIRCLE_SEGMENTS) {
            s.circle(center, u, v, radius, color);
        }
    });
}

/// A small 3D cross marking a point: three lines `size` long.
pub fn cross(at: Vec3, size: f32, color: Color) {
    queue(|s| {
        if s.room_lines(3) {
            let h = size * 0.5;
            for axis in [Vec3::X, Vec3::Y, Vec3::Z] {
                s.lines
                    .line(at - axis * h, at + axis * h, LINE_WIDTH, color);
            }
        }
    });
}

/// A transform's axes, `size` long: X red, Y green, Z blue.
pub fn axes(transform: &Mat4, size: f32) {
    queue(|s| {
        if s.room_lines(3) {
            let o = transform.transform_point3(Vec3::ZERO);
            for (axis, color) in AXIS_COLORS {
                let end = transform.transform_point3(axis * size);
                s.lines.line(o, end, LINE_WIDTH + 0.5, color);
            }
        }
    });
}

/// The colours of X, Y and Z, here and in the overlay's axis gizmo.
pub(crate) const AXIS_COLORS: [(Vec3, Color); 3] = [
    (Vec3::X, Color::rgb(230, 70, 70)),
    (Vec3::Y, Color::rgb(80, 210, 90)),
    (Vec3::Z, Color::rgb(80, 140, 255)),
];

/// Text centred on a world point. Not drawn when the point is behind the
/// camera.
pub fn text(at: Vec3, color: Color, text: &str) {
    queue(|s| s.text(at, false, color, text));
}

/// A 2D line between two points in pixels (top-left origin, y down, like
/// the canvas, D37).
#[inline]
pub fn screen_line(a: Vec2, b: Vec2, color: Color) {
    queue(|s| {
        if s.room_shapes(1) {
            s.canvas.line(a, b, SCREEN_LINE_WIDTH, color);
        }
    });
}

/// A filled 2D rectangle in pixels: top-left `min`, `size` wide and high.
#[inline]
pub fn screen_rect(min: Vec2, size: Vec2, color: Color) {
    queue(|s| {
        if s.room_shapes(1) {
            s.canvas.rect(min, size, color);
        }
    });
}

/// A 2D rectangle's outline, a pixel wide.
pub fn screen_rect_outline(min: Vec2, size: Vec2, color: Color) {
    queue(|s| {
        if s.room_shapes(4) {
            s.canvas.rect_outline(min, size, 1.0, color);
        }
    });
}

/// Text with its top-left at `at`, in pixels, at the overlay's text size.
pub fn screen_text(at: Vec2, color: Color, text: &str) {
    queue(|s| s.text(Vec3::new(at.x, at.y, 0.0), true, color, text));
}

#[cfg(all(test, feature = "enabled"))]
mod tests {
    use super::*;
    use std::sync::{Mutex, MutexGuard, PoisonError};

    /// The inbox is shared by every thread: tests that touch the queues run
    /// one at a time, so one's worker can't feed another's tick.
    fn serial() -> MutexGuard<'static, ()> {
        static SERIAL: Mutex<()> = Mutex::new(());
        SERIAL.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Shape counts on this thread, as (lines, shapes, texts).
    fn counts() -> (usize, usize, usize) {
        let s = stats();
        (s.lines, s.shapes, s.texts)
    }

    fn frame_done() {
        end_frame();
    }

    /// Bevy's rule: tick shapes last until the next tick; frame shapes one
    /// frame.
    #[test]
    fn lifetimes() {
        let _serial = serial();
        // Each test runs on its own thread, so its queue starts empty.
        begin_tick();
        line(Vec3::ZERO, Vec3::X, Color::RED);
        sphere(Vec3::ZERO, 1.0, Color::RED);
        end_tick();
        screen_rect(Vec2::ZERO, Vec2::splat(1.0), Color::WHITE);
        text(Vec3::Y, Color::WHITE, "hi");
        assert_eq!(counts(), (1 + 72, 1, 1));
        frame_done();
        // A frame with no tick (144 Hz): the tick's shapes are still there.
        assert_eq!(counts(), (73, 0, 0));
        frame_done();
        assert_eq!(counts(), (73, 0, 0));
        // Two ticks in one frame: only the last one's shapes remain.
        for n in [3, 1] {
            begin_tick();
            for _ in 0..n {
                cross(Vec3::ZERO, 1.0, Color::GREEN);
            }
            end_tick();
        }
        assert_eq!(counts(), (3, 0, 0));
    }

    #[test]
    fn full_queues_drop_and_count() {
        let _serial = serial();
        let before = stats().dropped;
        for _ in 0..LINE_CAPACITY {
            line(Vec3::ZERO, Vec3::X, Color::RED);
        }
        aabb(Aabb::new(Vec3::ZERO, Vec3::ONE), Color::RED);
        assert_eq!(counts().0, LINE_CAPACITY);
        assert_eq!(stats().dropped, before + 12);
        let long = "x".repeat(CHAR_CAPACITY + 1);
        text(Vec3::ZERO, Color::WHITE, &long);
        assert_eq!(counts().2, 0);
        frame_done();
    }

    /// A worker's shapes reach the main thread once it flushes: as tick
    /// shapes when handed over during a tick.
    #[test]
    fn workers_hand_over() {
        let _serial = serial();
        begin_tick();
        std::thread::spawn(|| {
            arrow(Vec3::ZERO, Vec3::Y, Color::WHITE);
            screen_text(Vec2::ZERO, Color::WHITE, "worker");
            flush_thread();
        })
        .join()
        .unwrap();
        end_tick();
        assert_eq!(counts(), (5, 0, 1));
        frame_done();
        assert_eq!(counts(), (5, 0, 1), "tick shapes outlive the frame");
    }

    /// R7: a worker's shapes from a tick last until the next tick, even
    /// handed over after the tick ended; a stale tick's are dropped.
    #[test]
    fn late_worker_tick_shapes_last_until_the_next_tick() {
        let _serial = serial();
        reserve_main_thread();
        let (go, wait) = std::sync::mpsc::channel::<u8>();
        let (done, finished) = std::sync::mpsc::channel::<()>();
        let worker = std::thread::spawn(move || {
            while let Ok(step) = wait.recv() {
                match step {
                    0 => cross(Vec3::ZERO, 1.0, Color::GREEN), // 3 lines
                    _ => flush_thread(),
                }
                done.send(()).unwrap();
            }
        });
        let step = |n| {
            go.send(n).unwrap();
            finished.recv().unwrap();
        };
        begin_tick();
        step(0); // queued during the tick
        end_tick();
        step(1); // handed over after it
        assert_eq!(counts(), (3, 0, 0));
        frame_done();
        assert_eq!(counts(), (3, 0, 0), "still there the next frame");
        frame_done();
        begin_tick();
        end_tick();
        assert_eq!(counts(), (0, 0, 0), "gone with the next tick");

        // Queued in one tick, handed over after the next began: stale.
        begin_tick();
        step(0);
        end_tick();
        begin_tick();
        step(1);
        end_tick();
        assert_eq!(counts(), (0, 0, 0), "an older tick's shapes are dropped");
        frame_done();
        drop(go);
        worker.join().unwrap();
    }

    /// A worker that reserved its queue at start (the job pool's
    /// `on_start` hook) queues tick shapes and frame shapes, and hands them
    /// over, without touching the heap. Before this test, `reserve_thread`
    /// reserved only the frame batch: a worker's first shape during a tick
    /// allocated 0.5 MB mid-frame, on whichever frame that first happened
    /// (CI's 4-core runners failed `zero_alloc` at frames 36 and 103).
    #[test]
    fn a_reserved_worker_never_allocates() {
        let _serial = serial();
        reserve_main_thread();
        let (go, wait) = std::sync::mpsc::channel::<u8>();
        let (done, finished) = std::sync::mpsc::channel::<u64>();
        let worker = std::thread::spawn(move || {
            reserve_thread();
            while let Ok(step) = wait.recv() {
                let before = kiln_alloc::thread_stats();
                match step {
                    0 => cross(Vec3::ZERO, 1.0, Color::GREEN),
                    _ => flush_thread(),
                }
                let after = kiln_alloc::thread_stats();
                done.send(after.heap_requests() - before.heap_requests())
                    .unwrap();
            }
        });
        let step = |n| {
            go.send(n).unwrap();
            finished.recv().unwrap()
        };
        begin_tick();
        assert_eq!(step(0), 0, "a tick shape allocated");
        end_tick();
        assert_eq!(step(0), 0, "a frame shape allocated");
        assert_eq!(step(1), 0, "handing over allocated");
        assert_eq!(counts(), (6, 0, 0));
        frame_done();
        begin_tick();
        end_tick();
        frame_done();
        drop(go);
        worker.join().unwrap();
    }

    /// R16, R17: frames that draw nothing still empty the inbox, and the
    /// counts include handed-over shapes.
    #[test]
    fn the_inbox_is_emptied_every_frame() {
        let _serial = serial();
        reserve_main_thread();
        std::thread::spawn(|| {
            screen_text(Vec2::ZERO, Color::WHITE, "late");
            flush_thread();
        })
        .join()
        .unwrap();
        assert_eq!(counts(), (0, 0, 1), "counted before the draw");
        frame_done();
        assert_eq!(counts(), (0, 0, 0));
        std::thread::spawn(|| {
            screen_rect(Vec2::ZERO, Vec2::ONE, Color::WHITE);
            flush_thread();
        })
        .join()
        .unwrap();
        frame_done(); // minimized: nothing drawn
        assert_eq!(counts(), (0, 0, 0), "nothing piles up");
    }

    #[test]
    fn shapes_are_where_they_were_asked() {
        let mut s = Shapes::default();
        assert!(s.room_lines(5));
        s.circle(Vec3::new(1.0, 2.0, 3.0), Vec3::X, Vec3::Y, 2.0, Color::RED);
        assert_eq!(s.lines.len(), CIRCLE_SEGMENTS);
        let (s0, c0) = circle_point(0);
        assert_eq!((s0, c0), (0.0, 1.0));
        let (s6, c6) = circle_point(6);
        assert!((s6 - 1.0).abs() < 1e-6 && c6.abs() < 1e-6, "a quarter turn");
    }
}
