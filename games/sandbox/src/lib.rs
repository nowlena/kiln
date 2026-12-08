//! The sandbox's frames, as a library so that `tests/zero_alloc.rs` runs
//! exactly what `main.rs` runs.
//!
//! Each frame:
//! - does some fake game work on two threads (Phase 3): the main thread
//!   sorts 100,000 numbers and transforms 20,000 points, while a worker
//!   thread sums the numbers;
//! - draws the scene (Phases 4 and 5): a drifting background, a few
//!   thousand spinning triangles in one instanced draw (Up and Down double
//!   or halve how many), and a spinning wireframe cube through a camera;
//! - draws the overlay (Phase 5): live numbers (frame time, GPU time,
//!   allocations per frame) and a frame-time graph, in one more draw.
//!
//! Everything is allocated in [`Sandbox::new`] and [`Sandbox::start`];
//! frames only reuse it, so once warmed up a frame makes **zero** heap
//! allocations of kiln's own. wgpu's and winit's are counted apart (D22).

use kiln::alloc::{Scope, ScopedStats};
use kiln::input::{InputState, Key};
use kiln::math::{Color, LinearRgba, Mat4, Rng, Vec2, Vec3, Vec4, sin_cos};
use kiln::platform::{Frame, FrameHandler};
use kiln::render::{
    Canvas, CanvasRenderer, FrameEncoder, Gpu, GpuTimer, LineRenderer, Lines3d, Target,
    TargetFormat, Triangle, TriangleRenderer,
};
use kiln::trace::{self, counter, zone};
use std::fmt::Write as _;
use std::hint::black_box;
use std::sync::mpsc::{Receiver, SyncSender, sync_channel};
use std::thread::JoinHandle;

/// Triangles drawn at the start.
pub const START_TRIANGLES: usize = 4_096;
/// The most Up can ask for.
pub const MAX_TRIANGLES: usize = 262_144;
/// Frames shown in the overlay's frame-time graph.
const GRAPH_FRAMES: usize = 120;

/// How one triangle moves: fixed at startup, so a frame only evaluates it.
#[derive(Clone, Copy)]
struct Orbit {
    center: [f32; 2],
    radius: f32,
    speed: f32,
    phase: f32,
    spin: f32,
    size: f32,
    color: [f32; 4],
}

/// The fake game: its data, one persistent worker thread, and what it
/// draws.
pub struct Sandbox {
    frame: u32,
    /// Seconds since the first frame.
    time: f32,
    data: Vec<u32>,
    sorted: Vec<u32>,
    points: Vec<Vec3>,
    clip: Vec<Vec4>,
    view_proj: Mat4,
    /// Hands the worker a job (the frame number) each frame.
    jobs: Option<SyncSender<u32>>,
    /// The worker's answer.
    results: Receiver<u64>,
    worker: Option<JoinHandle<()>>,
    orbits: Vec<Orbit>,
    /// Rebuilt every frame from `orbits`; capacity reserved up front.
    triangles: Vec<Triangle>,
    /// How many to draw.
    count: usize,
    /// The wireframe cube and axes, rebuilt every frame.
    lines: Lines3d,
    /// The overlay, rebuilt every frame.
    canvas: Canvas,
    /// Overlay text, written with `write!` (never `format!`: it allocates).
    text: String,
    /// Recent frame times in ms, oldest overwritten first.
    graph: [f32; GRAPH_FRAMES],
    /// Frame statistics, refreshed twice a second so they're readable.
    stats: trace::FrameStats,
    renderers: Option<Renderers>,
    /// What the previous frame allocated, by scope (set by the frame loop).
    pub last_allocs: ScopedStats,
    /// Stop after this many frames (`KILN_FRAMES`), for measurements.
    pub max_frames: Option<u64>,
}

/// The GPU side, made in [`Sandbox::start`].
struct Renderers {
    triangles: TriangleRenderer,
    lines: LineRenderer,
    canvas: CanvasRenderer,
    timer: GpuTimer,
}

impl Sandbox {
    /// Allocates everything the frames will use and starts the worker.
    ///
    /// # Panics
    /// If the OS can't start a thread.
    #[must_use]
    pub fn new() -> Sandbox {
        let mut rng = Rng::new(0x5EED);
        let data: Vec<u32> = (0..100_000).map(|_| rng.next_u32()).collect();
        let points: Vec<Vec3> = (0..20_000)
            .map(|_| {
                Vec3::new(
                    rng.range_f32(-10.0, 10.0),
                    rng.range_f32(-10.0, 10.0),
                    rng.range_f32(-10.0, 10.0),
                )
            })
            .collect();
        let proj = Mat4::perspective_infinite_reverse_rh(1.0, 16.0 / 9.0, 0.1);
        let view = Mat4::look_at_rh(Vec3::new(0.0, 5.0, 30.0), Vec3::ZERO, Vec3::Y);
        let orbits = (0..MAX_TRIANGLES).map(|_| random_orbit(&mut rng)).collect();

        // One worker for the whole run. Starting a thread every frame would
        // allocate every frame (docs/DECISIONS.md D19). A `sync_channel`
        // with room for one message each way never allocates after the first
        // use.
        let (jobs, job_rx) = sync_channel::<u32>(1);
        let (result_tx, results) = sync_channel::<u64>(1);
        let worker_data = data.clone();
        let worker = std::thread::Builder::new()
            .name("worker".into())
            .spawn(move || {
                trace::set_thread_name("worker");
                // Ends when the sandbox drops its sender.
                for _frame in job_rx {
                    let sum = {
                        zone!("physics (sum)");
                        black_box(&worker_data).iter().map(|&x| u64::from(x)).sum()
                    };
                    // Hand this frame's zones over before replying, so they
                    // land in the frame the main thread is about to end.
                    trace::flush_thread();
                    if result_tx.send(sum).is_err() {
                        break;
                    }
                }
            })
            .expect("couldn't start the worker thread");
        // The first time a thread *blocks* on a std channel, std allocates
        // a small per-thread context. The main thread first blocks whenever
        // the worker happens to be slow, which can be any frame, so block
        // once here instead: nothing has been sent yet, so this waits out
        // the timeout.
        let _ = results.recv_timeout(std::time::Duration::from_millis(1));

        Sandbox {
            frame: 0,
            time: 0.0,
            sorted: data.clone(),
            clip: vec![Vec4::ZERO; points.len()],
            data,
            points,
            view_proj: proj * view,
            jobs: Some(jobs),
            results,
            worker: Some(worker),
            orbits,
            triangles: Vec::with_capacity(MAX_TRIANGLES),
            count: START_TRIANGLES,
            lines: Lines3d::with_capacity(64),
            canvas: Canvas::with_capacity(4096),
            text: String::with_capacity(1024),
            graph: [0.0; GRAPH_FRAMES],
            stats: trace::FrameStats::default(),
            renderers: None,
            last_allocs: ScopedStats::default(),
            max_frames: None,
        }
    }

    /// Creates the GPU pipelines, for targets of `format`.
    pub fn start(&mut self, gpu: &Gpu, format: TargetFormat) {
        self.renderers = Some(Renderers {
            triangles: TriangleRenderer::new(gpu, format, MAX_TRIANGLES),
            lines: LineRenderer::new(gpu, format, 64),
            canvas: CanvasRenderer::new(gpu, format, 4096),
            timer: GpuTimer::new(gpu),
        });
    }

    /// How many triangles each frame draws.
    #[must_use]
    pub fn triangle_count(&self) -> usize {
        self.count
    }

    /// The first half of a frame: reads `input` and does the fake work,
    /// `dt` seconds after the previous frame.
    ///
    /// # Panics
    /// If the worker thread has died.
    pub fn update(&mut self, input: &InputState, dt: f32) {
        zone!("update");
        if input.was_pressed(Key::Up) {
            self.count = (self.count * 2).min(MAX_TRIANGLES);
        }
        if input.was_pressed(Key::Down) {
            self.count = (self.count / 2).max(1);
        }
        self.time += dt;
        self.graph[self.frame as usize % GRAPH_FRAMES] = dt * 1000.0;

        let jobs = self.jobs.as_ref().expect("worker stopped");
        jobs.send(self.frame).expect("worker died");
        {
            zone!("ai (sort)");
            self.sorted.copy_from_slice(&self.data);
            self.sorted.sort_unstable();
        }
        let sum = self.results.recv().expect("worker died");
        black_box(sum);
        {
            zone!("transform points");
            let model = Mat4::from_rotation_y(self.frame as f32 * 0.02);
            let mvp = self.view_proj * model;
            for (c, p) in self.clip.iter_mut().zip(&self.points) {
                *c = mvp.mul_vec4(p.extend(1.0));
            }
            let visible = self.clip.iter().filter(|c| c.w > 0.1).count();
            counter!("visible points", visible);
        }
        self.frame += 1;
    }

    /// The second half: draws the frame into `target`. `scale_factor` is
    /// the window's DPI scale (1.0 at 100%), used to size the overlay.
    ///
    /// # Panics
    /// If [`start`](Sandbox::start) wasn't called first.
    pub fn draw(&mut self, gpu: &Gpu, target: Target<'_>, scale_factor: f32) {
        zone!("render");
        self.build_triangles();
        counter!("triangles", self.triangles.len());
        let (w, h) = target.size();
        let view_proj = self.build_scene(w, h);
        let gpu_us = self
            .renderers
            .as_ref()
            .and_then(|r| r.timer.last_frame_us());
        self.build_overlay(w, scale_factor, gpu_us);
        let Renderers {
            triangles,
            lines,
            canvas,
            timer,
        } = self
            .renderers
            .as_mut()
            .expect("Sandbox::start wasn't called");
        let mut frame = FrameEncoder::new(gpu, Some(timer));
        {
            let mut pass = frame.pass(target, Some(clear_color(self.time)), "scene");
            triangles.draw(&mut pass, &self.triangles);
            lines.draw(&mut pass, &self.lines, &view_proj);
        }
        {
            let mut pass = frame.pass(target, None, "overlay");
            canvas.draw(&mut pass, &self.canvas);
        }
        frame.submit();
    }

    /// The spinning cube and the axes; returns the camera's view-projection
    /// matrix for a `w` × `h` target.
    fn build_scene(&mut self, w: u32, h: u32) -> Mat4 {
        zone!("render::scene");
        #[allow(clippy::cast_precision_loss, reason = "window sizes")]
        let aspect = w.max(1) as f32 / h.max(1) as f32;
        let proj = Mat4::perspective_infinite_reverse_rh(0.9, aspect, 0.1);
        let view = Mat4::look_at_rh(Vec3::new(0.0, 1.5, 6.0), Vec3::ZERO, Vec3::Y);
        let t = self.time;
        let spin = Mat4::from_rotation_y(t * 0.7) * Mat4::from_rotation_x(t * 0.45);
        self.lines.clear();
        self.lines.cube(
            &(spin * Mat4::from_scale(Vec3::splat(1.2))),
            3.0,
            Color::WHITE,
        );
        self.lines.cube(
            &(spin * Mat4::from_scale(Vec3::splat(0.6))),
            1.5,
            Color::rgb(255, 170, 40),
        );
        let axis = |l: &mut Lines3d, to: Vec3, c: Color| l.line(Vec3::ZERO, to * 2.0, 2.0, c);
        axis(&mut self.lines, Vec3::X, Color::rgb(230, 60, 60));
        axis(&mut self.lines, Vec3::Y, Color::rgb(60, 220, 90));
        axis(&mut self.lines, Vec3::Z, Color::rgb(70, 130, 255));
        proj * view
    }

    /// The overlay: a panel of live numbers and a frame-time graph.
    fn build_overlay(&mut self, w: u32, scale_factor: f32, gpu_us: Option<f32>) {
        zone!("render::overlay");
        if self.frame % 30 == 1 {
            self.stats = trace::frame_stats();
        }
        #[allow(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "a small scale"
        )]
        let scale = (2.0 * scale_factor).round().max(1.0) as u32;
        #[allow(clippy::cast_precision_loss, reason = "a small scale")]
        let s = scale as f32;
        let a = &self.last_allocs;
        let t = &mut self.text;
        t.clear();
        let _ = writeln!(t, "kiln sandbox  (Phase 5: 2D, text, 3D lines)");
        let _ = writeln!(
            t,
            "frame  p50 {:.2} ms  p99 {:.2} ms",
            self.stats.p50_ms, self.stats.p99_ms
        );
        match gpu_us {
            Some(us) => {
                let _ = writeln!(t, "gpu    {us:.1} us  (scene + overlay passes)");
            }
            None => {
                let _ = writeln!(t, "gpu    (no timestamps on this GPU)");
            }
        }
        let _ = writeln!(
            t,
            "allocs kiln {}  renderer {}  platform {}",
            a.scope(Scope::Kiln).heap_requests(),
            a.scope(Scope::Renderer).heap_requests(),
            a.scope(Scope::Platform).heap_requests()
        );
        let _ = writeln!(
            t,
            "draws  {} triangles, {} lines, {} 2D quads",
            self.count,
            self.lines.len(),
            self.canvas.len()
        );
        let _ = write!(
            t,
            "Up/Down: triangles   Esc: quit\nedit crates/render/src/shaders/*.wgsl: reloads live"
        );

        let c = &mut self.canvas;
        c.clear();
        let pad = 6.0 * s;
        let size = Canvas::text_size(t, scale);
        let origin = Vec2::new(10.0 * s, 10.0 * s);
        c.rect(
            origin,
            size + Vec2::splat(2.0 * pad),
            Color::rgba(8, 10, 16, 200),
        );
        c.rect_outline(
            origin,
            size + Vec2::splat(2.0 * pad),
            1.0,
            Color::rgba(255, 255, 255, 60),
        );
        c.text(
            origin + Vec2::splat(pad),
            scale,
            Color::rgb(235, 235, 235),
            t,
        );

        // Frame-time graph, top right: one bar per frame, 16.7 ms marked.
        let bar = (2.0 * s).max(2.0);
        #[allow(clippy::cast_precision_loss, reason = "a small count")]
        let graph_w = GRAPH_FRAMES as f32 * bar;
        let graph_h = 60.0 * s;
        #[allow(clippy::cast_precision_loss, reason = "window sizes")]
        let right = w as f32 - 10.0 * s;
        let min = Vec2::new(right - graph_w, 10.0 * s);
        c.rect(
            min,
            Vec2::new(graph_w, graph_h),
            Color::rgba(8, 10, 16, 200),
        );
        let ms_to_px = graph_h / 33.3;
        for i in 0..GRAPH_FRAMES {
            // Oldest on the left.
            let ms = self.graph[(self.frame as usize + i) % GRAPH_FRAMES];
            let hgt = (ms * ms_to_px).min(graph_h);
            let color = if ms <= 17.5 {
                Color::rgb(90, 200, 110)
            } else if ms <= 34.0 {
                Color::rgb(230, 190, 60)
            } else {
                Color::rgb(230, 70, 60)
            };
            #[allow(clippy::cast_precision_loss, reason = "a small index")]
            let x = min.x + i as f32 * bar;
            c.rect(
                Vec2::new(x, min.y + graph_h - hgt),
                Vec2::new(bar - 1.0, hgt),
                color,
            );
        }
        let budget_y = min.y + graph_h - 16.7 * ms_to_px;
        c.line(
            Vec2::new(min.x, budget_y),
            Vec2::new(min.x + graph_w, budget_y),
            1.0,
            Color::rgba(255, 255, 255, 140),
        );
        c.text(
            Vec2::new(min.x + 2.0, min.y + 2.0),
            scale.div_ceil(2),
            Color::rgba(255, 255, 255, 170),
            "16.7 ms",
        );
    }

    /// Fills `triangles` with this frame's positions. Reuses the buffer.
    fn build_triangles(&mut self) {
        zone!("render::build");
        let t = self.time;
        self.triangles.clear();
        self.triangles
            .extend(self.orbits[..self.count].iter().map(|o| {
                let (s, c) = sin_cos(o.phase + t * o.speed);
                Triangle {
                    center: [o.center[0] + o.radius * c, o.center[1] + o.radius * s],
                    size: o.size,
                    rotation: t * o.spin,
                    color: o.color,
                }
            }));
    }
}

/// A dark colour that drifts slowly through the hues (linear RGB).
fn clear_color(t: f32) -> LinearRgba {
    let (s, c) = sin_cos(t * 0.4);
    LinearRgba::rgb(0.03 + 0.03 * s, 0.03 + 0.03 * c, 0.06 - 0.03 * s)
}

fn random_orbit(rng: &mut Rng) -> Orbit {
    // Bright, saturated colours: one channel high, one random, one low.
    let mut color = [1.0, rng.next_f32(), 0.05, 1.0];
    let a = rng.below(3) as usize;
    color.swap(0, a);
    let b = rng.below(3) as usize;
    color.swap(1, b);
    Orbit {
        center: [rng.range_f32(-1.6, 1.6), rng.range_f32(-0.9, 0.9)],
        radius: rng.range_f32(0.02, 0.3),
        speed: rng.range_f32(-2.0, 2.0),
        phase: rng.range_f32(0.0, std::f32::consts::TAU),
        spin: rng.range_f32(-4.0, 4.0),
        size: rng.range_f32(0.006, 0.03),
        color,
    }
}

impl Default for Sandbox {
    fn default() -> Sandbox {
        Sandbox::new()
    }
}

impl Drop for Sandbox {
    /// Stops the worker: dropping the job sender ends its loop.
    fn drop(&mut self) {
        self.jobs = None;
        if let Some(w) = self.worker.take() {
            let _ = w.join();
        }
    }
}

/// Per-frame allocation counts over a run, by scope, after warm-up.
#[derive(Clone, Copy, Debug, Default)]
pub struct AllocSummary {
    /// Frames counted (after warm-up).
    pub frames: u64,
    /// The most heap requests kiln's own code made in one frame (must be 0).
    pub kiln_worst: u64,
    /// The fewest and most wgpu made in one frame.
    pub renderer: (u64, u64),
    /// The fewest and most winit made in one frame.
    pub platform: (u64, u64),
}

impl AllocSummary {
    /// Frames ignored at the start, while things are set up (thread
    /// registration, trace buffers, the channels' first use, first GPU
    /// uploads).
    pub const WARM_UP: u64 = 3;

    /// Adds frame `index`'s counts.
    pub fn add(&mut self, index: u64, d: &kiln::alloc::ScopedStats) {
        use kiln::alloc::Scope;
        if index < Self::WARM_UP {
            return;
        }
        let r = d.scope(Scope::Renderer).heap_requests();
        let p = d.scope(Scope::Platform).heap_requests();
        if self.frames == 0 {
            self.renderer = (r, r);
            self.platform = (p, p);
        }
        self.frames += 1;
        self.kiln_worst = self.kiln_worst.max(d.scope(Scope::Kiln).heap_requests());
        self.renderer = (self.renderer.0.min(r), self.renderer.1.max(r));
        self.platform = (self.platform.0.min(p), self.platform.1.max(p));
    }
}

/// The windowed sandbox: [`Sandbox`] plus what the run collects.
pub struct Windowed {
    /// The game.
    pub sandbox: Sandbox,
    /// Allocations per frame.
    pub allocs: AllocSummary,
}

impl FrameHandler for Windowed {
    fn start(&mut self, gpu: &Gpu, format: TargetFormat) {
        self.sandbox.start(gpu, format);
    }

    fn frame(&mut self, f: &mut Frame<'_>) {
        // `f.allocs` is the previous frame's.
        if f.index > 0 {
            self.allocs.add(f.index - 1, &f.allocs);
        }
        self.sandbox.last_allocs = f.allocs;
        self.sandbox.update(f.input, f.dt);
        if let Some(target) = f.target {
            self.sandbox.draw(f.gpu, target, f.scale_factor);
        }
        if self.sandbox.max_frames.is_some_and(|m| f.index + 1 >= m) {
            f.quit();
        }
    }
}
