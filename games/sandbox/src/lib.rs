//! The sandbox's frames, as a library so that `tests/zero_alloc.rs` runs
//! exactly what `main.rs` runs.
//!
//! Each frame:
//! - does some fake game work on two threads (Phase 3): the main thread
//!   sorts 100,000 numbers and transforms 20,000 points, while a worker
//!   thread sums the numbers;
//! - draws (Phase 4): clears to a colour that drifts over time, then draws a
//!   few thousand spinning, orbiting triangles in one instanced draw. Up and
//!   Down double or halve how many.
//!
//! Everything is allocated in [`Sandbox::new`] and [`Sandbox::start`];
//! frames only reuse it, so once warmed up a frame makes **zero** heap
//! allocations of kiln's own. wgpu's and winit's are counted apart (D22).

use kiln::input::{InputState, Key};
use kiln::math::{Mat4, Rng, Vec3, Vec4, sin_cos};
use kiln::platform::{Frame, FrameHandler};
use kiln::render::{Gpu, Target, TargetFormat, Triangle, TriangleRenderer};
use kiln::trace::{self, counter, zone};
use std::hint::black_box;
use std::sync::mpsc::{Receiver, SyncSender, sync_channel};
use std::thread::JoinHandle;

/// Triangles drawn at the start.
pub const START_TRIANGLES: usize = 4_096;
/// The most Up can ask for.
pub const MAX_TRIANGLES: usize = 262_144;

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
    renderer: Option<TriangleRenderer>,
    /// Stop after this many frames (`KILN_FRAMES`), for measurements.
    pub max_frames: Option<u64>,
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
            renderer: None,
            max_frames: None,
        }
    }

    /// Creates the GPU pipeline, for targets of `format`.
    pub fn start(&mut self, gpu: &Gpu, format: TargetFormat) {
        self.renderer = Some(TriangleRenderer::new(gpu, format, MAX_TRIANGLES));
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

    /// The second half: draws the frame into `target`.
    ///
    /// # Panics
    /// If [`start`](Sandbox::start) wasn't called first.
    pub fn draw(&mut self, gpu: &Gpu, target: Target<'_>) {
        zone!("render");
        self.build_triangles();
        counter!("triangles", self.triangles.len());
        let renderer = self
            .renderer
            .as_mut()
            .expect("Sandbox::start wasn't called");
        renderer.draw(gpu, target, clear_color(self.time), &self.triangles);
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
fn clear_color(t: f32) -> [f32; 4] {
    let (s, c) = sin_cos(t * 0.4);
    [0.03 + 0.03 * s, 0.03 + 0.03 * c, 0.06 - 0.03 * s, 1.0]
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
        self.sandbox.update(f.input, f.dt);
        if let Some(target) = f.target {
            self.sandbox.draw(f.gpu, target);
        }
        if self.sandbox.max_frames.is_some_and(|m| f.index + 1 >= m) {
            f.quit();
        }
    }
}
