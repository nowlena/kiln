//! GPU timing with timestamp queries (D41).
//!
//! The GPU writes a timestamp at the start and end of each render pass. The
//! frame's timestamps are copied to a readback buffer, one of three in a
//! ring, and read once the GPU has finished, a frame or two later. Nothing
//! ever waits for the GPU.
//!
//! The GPU's clock isn't the CPU's. To put GPU work on the trace's
//! timeline, the timer estimates the gap between them from one fact: a
//! pass can't start before the CPU submitted it. Over the last 64 frames,
//! the smallest "first pass start minus submit time" is the gap plus the
//! GPU's quickest reaction to a submit. So GPU work can appear early by at
//! most that reaction time (tens of µs), never before its submit. The
//! window follows the clocks' drift (13 µs per second, measured).

use crate::Gpu;
use kiln_alloc::Scope;
use kiln_trace::counter;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::Ordering::{Acquire, Release};

/// Frames whose timestamps can be in flight at once.
const RING: usize = 3;
/// Passes timed per frame; later passes in a frame go untimed.
pub const MAX_TIMED_PASSES: usize = 16;
/// Bytes of timestamps per frame: 16 passes × 2 × 8 bytes = 256, which is
/// also the alignment `resolve_query_set` needs.
const SLOT_BYTES: u64 = (MAX_TIMED_PASSES * 2 * 8) as u64;
/// Frames the clock-gap estimate looks back over.
const WINDOW: usize = 64;

/// Times render passes on the GPU and reports them to kiln-trace: as slices
/// on the trace's "GPU" track (one per pass) and as the counter
/// "gpu frame µs" (first pass start to last pass end).
///
/// Make one, then hand it to each frame's [`FrameEncoder`](crate::FrameEncoder).
/// On a GPU without timestamp queries ([`Gpu::can_time_gpu`]) it does
/// nothing. Costs about 2 µs of CPU per frame on Vulkan and 8 µs on DX12
/// (D41).
pub struct GpuTimer {
    inner: Option<Inner>,
    last_frame_us: Option<f32>,
    /// Frames read back and not yet cleared, oldest first.
    arrived: [GpuFrameTime; RING],
    arrived_len: usize,
}

/// One frame's GPU time, as [`GpuTimer::arrived`] reports it.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct GpuFrameTime {
    /// The frame, as [`FrameEncoder::id`](crate::FrameEncoder::id) numbered it.
    pub frame: u64,
    /// From its first pass's start to its last pass's end, in µs.
    pub us: f32,
}

impl std::fmt::Debug for GpuTimer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GpuTimer")
            .field("enabled", &self.inner.is_some())
            .field("last_frame_us", &self.last_frame_us)
            .finish()
    }
}

struct Inner {
    query: wgpu::QuerySet,
    resolve: wgpu::Buffer,
    slots: [Slot; RING],
    /// The slot this frame writes.
    current: usize,
    /// This frame's slot was free, so its passes are timed.
    active: bool,
    /// Nanoseconds per GPU timestamp tick.
    period: f64,
    /// Trace ticks when the timer was made: CPU times are taken relative to
    /// this, so `f64` keeps full precision.
    cpu_base: u64,
    /// The first GPU timestamp seen, for the same reason.
    gpu_base: Option<u64>,
    /// Recent "first pass start − submit" gaps, in ns.
    gaps: [f64; WINDOW],
    gaps_len: usize,
    gaps_next: usize,
}

struct Slot {
    read: wgpu::Buffer,
    /// Set by wgpu's callback when `read` is mapped.
    ready: Arc<AtomicBool>,
    in_flight: bool,
    names: [&'static str; MAX_TIMED_PASSES],
    passes: usize,
    /// Trace ticks just before the frame was submitted.
    submitted: u64,
    /// The frame's `FrameEncoder` id.
    frame: u64,
}

impl GpuTimer {
    /// A timer for `gpu`. Does nothing if the GPU can't time itself.
    #[must_use]
    pub fn new(gpu: &Gpu) -> GpuTimer {
        let _scope = kiln_alloc::enter(Scope::Renderer);
        let inner = gpu.timestamps.then(|| {
            let d = &gpu.device;
            let slot = |_| Slot {
                read: d.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("gpu timer readback"),
                    size: SLOT_BYTES,
                    usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
                    mapped_at_creation: false,
                }),
                ready: Arc::new(AtomicBool::new(false)),
                in_flight: false,
                names: [""; MAX_TIMED_PASSES],
                passes: 0,
                submitted: 0,
                frame: 0,
            };
            #[allow(clippy::cast_possible_truncation, reason = "48 queries")]
            let count = (RING * MAX_TIMED_PASSES * 2) as u32;
            Inner {
                query: d.create_query_set(&wgpu::QuerySetDescriptor {
                    label: Some("gpu timer"),
                    ty: wgpu::QueryType::Timestamp,
                    count,
                }),
                resolve: d.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("gpu timer resolve"),
                    size: SLOT_BYTES * RING as u64,
                    usage: wgpu::BufferUsages::QUERY_RESOLVE | wgpu::BufferUsages::COPY_SRC,
                    mapped_at_creation: false,
                }),
                slots: std::array::from_fn(slot),
                current: 0,
                active: false,
                period: f64::from(gpu.queue.get_timestamp_period()),
                cpu_base: kiln_trace::now(),
                gpu_base: None,
                gaps: [0.0; WINDOW],
                gaps_len: 0,
                gaps_next: 0,
            }
        });
        GpuTimer {
            inner,
            last_frame_us: None,
            arrived: [GpuFrameTime::default(); RING],
            arrived_len: 0,
        }
    }

    /// Whether this timer measures anything (the GPU supports it).
    #[must_use]
    pub fn enabled(&self) -> bool {
        self.inner.is_some()
    }

    /// The GPU time of the most recently read-back frame, from its first
    /// pass's start to its last pass's end, in microseconds. A frame or two
    /// behind the CPU. `None` until the first frame arrives, or if the GPU
    /// can't time itself.
    #[must_use]
    pub fn last_frame_us(&self) -> Option<f32> {
        self.last_frame_us
    }

    /// Frames whose GPU times were read back since the last
    /// [`clear_arrived`](GpuTimer::clear_arrived), oldest first: each
    /// frame's time arrives once, a frame or two after it ran. At most 3
    /// are kept; older ones are dropped.
    #[must_use]
    pub fn arrived(&self) -> &[GpuFrameTime] {
        &self.arrived[..self.arrived_len]
    }

    /// Forgets the frames [`arrived`](GpuTimer::arrived) lists.
    pub fn clear_arrived(&mut self) {
        self.arrived_len = 0;
    }

    /// Reads the times of any frames the GPU has finished, into
    /// [`arrived`](GpuTimer::arrived). Never waits. Every
    /// [`FrameEncoder`](crate::FrameEncoder) made with this timer calls it
    /// first; call it yourself to see the times before starting a frame.
    pub fn poll(&mut self) {
        let Some(inner) = self.inner.as_mut() else {
            return;
        };
        for i in 0..RING {
            // Oldest first: the slot after `current` was submitted longest
            // ago.
            let s = (inner.current + i) % RING;
            if inner.slots[s].in_flight
                && inner.slots[s].ready.load(Acquire)
                && let Some(us) = inner.read(s)
            {
                self.last_frame_us = Some(us);
                if self.arrived_len == RING {
                    self.arrived.copy_within(1.., 0);
                    self.arrived_len -= 1;
                }
                self.arrived[self.arrived_len] = GpuFrameTime {
                    frame: inner.slots[s].frame,
                    us,
                };
                self.arrived_len += 1;
            }
        }
    }

    /// Reads any frames the GPU has finished, then claims this frame's slot
    /// for frame `id`.
    pub(crate) fn begin_frame(&mut self, id: u64) {
        self.poll();
        let Some(inner) = self.inner.as_mut() else {
            return;
        };
        // If the GPU is so far behind that this slot's last frame is still
        // in flight, this frame goes untimed and the slot is left alone:
        // its results arrive later and are read as they were recorded.
        let slot = &mut inner.slots[inner.current];
        inner.active = !slot.in_flight;
        if inner.active {
            slot.passes = 0;
            slot.frame = id;
        }
    }

    /// Timestamp writes for the next pass, if it can be timed.
    pub(crate) fn pass_writes(
        &mut self,
        name: &'static str,
    ) -> Option<wgpu::RenderPassTimestampWrites<'_>> {
        let inner = self.inner.as_mut()?;
        let slot = &mut inner.slots[inner.current];
        if !inner.active || slot.passes == MAX_TIMED_PASSES {
            return None;
        }
        slot.names[slot.passes] = name;
        #[allow(clippy::cast_possible_truncation, reason = "at most 96")]
        let first = ((inner.current * MAX_TIMED_PASSES + slot.passes) * 2) as u32;
        slot.passes += 1;
        Some(wgpu::RenderPassTimestampWrites {
            query_set: &inner.query,
            beginning_of_pass_write_index: Some(first),
            end_of_pass_write_index: Some(first + 1),
        })
    }

    /// Records the copy of this frame's timestamps into its readback
    /// buffer, mapped as soon as the GPU has run it.
    pub(crate) fn resolve(&mut self, encoder: &mut wgpu::CommandEncoder) {
        let Some(inner) = self.inner.as_mut() else {
            return;
        };
        let slot = &mut inner.slots[inner.current];
        if !inner.active || slot.passes == 0 {
            return;
        }
        #[allow(clippy::cast_possible_truncation, reason = "at most 96")]
        let first = (inner.current * MAX_TIMED_PASSES * 2) as u32;
        #[allow(clippy::cast_possible_truncation, reason = "at most 32")]
        let count = (slot.passes * 2) as u32;
        let offset = inner.current as u64 * SLOT_BYTES;
        encoder.resolve_query_set(&inner.query, first..first + count, &inner.resolve, offset);
        encoder.copy_buffer_to_buffer(&inner.resolve, offset, &slot.read, 0, SLOT_BYTES);
        let ready = Arc::clone(&slot.ready);
        encoder.map_buffer_on_submit(&slot.read, wgpu::MapMode::Read, .., move |r| {
            // An error means the device is gone: the slot just stays busy.
            if r.is_ok() {
                ready.store(true, Release);
            }
        });
    }

    /// The frame was submitted at trace tick `at`.
    pub(crate) fn submitted(&mut self, at: u64) {
        let Some(inner) = self.inner.as_mut() else {
            return;
        };
        let slot = &mut inner.slots[inner.current];
        if inner.active && slot.passes > 0 {
            slot.submitted = at;
            slot.in_flight = true;
        }
        inner.current = (inner.current + 1) % RING;
    }
}

impl Inner {
    /// Reads slot `s`'s timestamps and reports them. Returns the frame's
    /// GPU time in µs.
    fn read(&mut self, s: usize) -> Option<f32> {
        let _scope = kiln_alloc::enter(Scope::Renderer);
        let mut ticks = [0u64; MAX_TIMED_PASSES * 2];
        let slot = &mut self.slots[s];
        let n = slot.passes * 2;
        {
            let Ok(mapped) = slot.read.get_mapped_range(..) else {
                return None;
            };
            let (words, _) = mapped.as_chunks::<8>();
            for (t, bytes) in ticks[..n].iter_mut().zip(words) {
                *t = u64::from_le_bytes(*bytes);
            }
        }
        slot.read.unmap();
        slot.ready.store(false, Release);
        slot.in_flight = false;
        let (names, submitted) = (slot.names, slot.submitted);
        if n == 0 {
            return None;
        }

        let base = *self.gpu_base.get_or_insert(ticks[0]);
        let period = self.period;
        // GPU ns since `base`.
        #[allow(clippy::cast_precision_loss, reason = "relative to the base: small")]
        let gpu_ns = |t: u64| t.wrapping_sub(base).cast_signed() as f64 * period;
        let ns_per_tick = kiln_trace::ns_per_tick();
        #[allow(clippy::cast_precision_loss, reason = "relative to the base: small")]
        let submit_ns = submitted.wrapping_sub(self.cpu_base).cast_signed() as f64 * ns_per_tick;

        // The clock gap, as the smallest recent "start minus submit".
        self.gaps[self.gaps_next] = gpu_ns(ticks[0]) - submit_ns;
        self.gaps_next = (self.gaps_next + 1) % WINDOW;
        self.gaps_len = (self.gaps_len + 1).min(WINDOW);
        let gap = self.gaps[..self.gaps_len]
            .iter()
            .copied()
            .fold(f64::INFINITY, f64::min);

        #[allow(
            clippy::cast_possible_truncation,
            reason = "ns since the base, divided into ticks: well within i64"
        )]
        let to_ticks = |ns: f64| {
            self.cpu_base
                .wrapping_add_signed(((ns - gap) / ns_per_tick) as i64)
        };
        for (i, name) in names[..n / 2].iter().enumerate() {
            let (b, e) = (gpu_ns(ticks[2 * i]), gpu_ns(ticks[2 * i + 1]));
            if e >= b {
                kiln_trace::gpu_zone(name, to_ticks(b), to_ticks(e));
            }
        }
        let total = gpu_ns(ticks[n - 1]) - gpu_ns(ticks[0]);
        #[allow(clippy::cast_possible_truncation, reason = "a duration in µs")]
        let us = (total / 1000.0) as f32;
        counter!("gpu frame µs", us);
        kiln_trace::add_gpu_frame(us / 1000.0);
        Some(us)
    }
}
