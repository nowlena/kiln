//! The sandbox game, as a library so that `tests/zero_alloc.rs` runs
//! exactly what `main.rs` runs.
//!
//! A [`Game`] that the engine runs. You fly through a 10×10 grid of
//! spinning wireframe cubes:
//! - WASD to move, Q/E (or Ctrl/Space) down/up, Shift to go faster;
//! - click to capture the mouse and look around; Escape frees it, and
//!   Escape again quits; the arrow keys turn too;
//! - T shows Phase 4's swarm of 2D triangles (`=`/`-`: twice as many, half);
//! - F1 hides the engine's debug overlay (Phase 7), F2 freezes its flame
//!   chart, F12 writes a Perfetto trace;
//! - F5 saves a replay of everything since the start, F6 plays it back
//!   (and checks every tick), F9 pauses, F10 steps one tick (Phase 8).
//!
//! Each tick (60 a second, whatever the frame rate) moves the camera and
//! does Phase 3's fake game work on two threads: the main thread sorts
//! 100,000 numbers and transforms 20,000 points while a worker thread sums
//! the numbers. It also debug-draws (D53) a box, a label and the distance
//! round each cube near the camera, an arrow over the nearest one, and the
//! worker's own marker. Each frame draws the world between the last two
//! ticks (interpolation, D45) and a small help panel; the engine's overlay
//! draws the frame graph, the numbers and the flame chart.
//!
//! The simulation (the camera, the clock, the swarm's settings) starts
//! over in [`Game::reset`] and is hashed every tick in
//! [`Game::hash_state`], so a replay can check it (D57, D59). The worker's
//! sum and the sorted numbers are fake work that changes nothing.
//!
//! Everything is allocated in [`Sandbox::new`] and
//! [`Game::setup_gpu`]; ticks and frames only reuse it, so once warmed up a
//! frame makes **zero** heap allocations of kiln's own. wgpu's and winit's
//! are counted apart (D22).

use kiln::alloc::{Scope, ScopedStats};
use kiln::debug;
use kiln::input::{Action, ActionMap, Axis, Key, MouseButton};
use kiln::math::{Color, LinearRgba, Mat4, Rng, Vec2, Vec3, Vec4, sin_cos};
use kiln::render::{
    Camera, Canvas, CanvasRenderer, Gpu, LineRenderer, Lines3d, TargetFormat, Triangle,
    TriangleRenderer,
};
use kiln::trace::{self, counter, zone};
use kiln::{Config, Game, RenderCtx, StateHasher, UpdateCtx};
use std::fmt::Write as _;
use std::hint::black_box;
use std::sync::mpsc::{Receiver, SyncSender, sync_channel};
use std::thread::JoinHandle;

/// Triangles in the swarm at the start.
pub const START_TRIANGLES: usize = 4_096;
/// The most `=` can ask for.
pub const MAX_TRIANGLES: usize = 262_144;
/// Cubes nearer than this (in metres) get a debug box and label.
const LABEL_DISTANCE: f32 = 10.0;
/// Cubes along each side of the grid.
pub const GRID: usize = 10;
/// Metres between cube centres.
const SPACING: f32 = 4.0;
/// The most 3D line segments a frame draws: the cubes, the floor, the axes.
const MAX_LINES: usize = GRID * GRID * 12 + 64;

/// The sandbox's actions (D47).
pub mod actions {
    use super::{Action, Axis};
    /// Go faster while held.
    pub const FAST: Action = Action(0);
    /// Show or hide the triangle swarm.
    pub const TRIANGLES: Action = Action(1);
    /// Twice as many triangles.
    pub const MORE: Action = Action(2);
    /// Half as many triangles.
    pub const FEWER: Action = Action(3);
    /// Free the mouse, or quit if it is free.
    pub const BACK: Action = Action(4);
    /// Capture the mouse.
    pub const LOOK: Action = Action(5);
    /// Strafe: -1 left, +1 right.
    pub const MOVE_X: Axis = Axis(0);
    /// Down / up.
    pub const MOVE_Y: Axis = Axis(1);
    /// Backward / forward.
    pub const MOVE_Z: Axis = Axis(2);
    /// Turn with the arrow keys: -1 right, +1 left.
    pub const TURN: Axis = Axis(3);
    /// Look down / up with the arrow keys.
    pub const PITCH: Axis = Axis(4);
}
use actions::*;

/// The sandbox's key bindings.
#[must_use]
pub fn bindings() -> ActionMap {
    let mut m = ActionMap::new();
    m.bind(FAST, Key::ShiftLeft)
        .bind(FAST, Key::ShiftRight)
        .bind(TRIANGLES, Key::T)
        .bind(MORE, Key::Equal)
        .bind(MORE, Key::NumpadAdd)
        .bind(FEWER, Key::Minus)
        .bind(FEWER, Key::NumpadSubtract)
        .bind(BACK, Key::Escape)
        .bind(LOOK, MouseButton::Left)
        .bind_axis(MOVE_X, Key::A, Key::D)
        .bind_axis(MOVE_Y, Key::Q, Key::E)
        .bind_axis(MOVE_Y, Key::ControlLeft, Key::Space)
        .bind_axis(MOVE_Z, Key::S, Key::W)
        .bind_axis(TURN, Key::Right, Key::Left)
        .bind_axis(PITCH, Key::Down, Key::Up);
    m
}

/// The sandbox's [`Config`]: its title and bindings, the debug overlay
/// shown from the start; Escape is the game's own (it frees the mouse
/// first).
#[must_use]
pub fn config() -> Config {
    let mut c = Config {
        actions: bindings(),
        overlay: true,
        name: "sandbox".into(),
        build_id: env!("CARGO_PKG_VERSION").into(),
        ..Config::default()
    };
    c.window.title = "kiln sandbox: WASD fly, click to look, Esc to free the mouse or quit".into();
    c.window.quit_on_escape = false;
    c
}

/// Metres a second, normal and with Shift.
const SPEED: (f32, f32) = (6.0, 24.0);
/// Radians of turn per pixel of mouse motion.
const MOUSE_TURN: f32 = 0.0025;
/// Radians a second of turn from the arrow keys.
const KEY_TURN: f32 = 2.0;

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
    /// The camera after the latest tick, and after the one before (D45).
    camera: Camera,
    prev_camera: Camera,
    /// Simulated seconds, after the latest tick and the one before.
    time: f32,
    prev_time: f32,
    data: Vec<u32>,
    sorted: Vec<u32>,
    points: Vec<Vec3>,
    clip: Vec<Vec4>,
    /// Hands the worker a job (the tick number) each tick.
    jobs: Option<SyncSender<u64>>,
    /// The worker's answer.
    results: Receiver<u64>,
    worker: Option<JoinHandle<()>>,
    orbits: Vec<Orbit>,
    /// Rebuilt every frame from `orbits`; capacity reserved up front.
    triangles: Vec<Triangle>,
    /// How many to draw, and whether to.
    count: usize,
    show_triangles: bool,
    /// Whether the swarm is shown at tick 0 ([`Sandbox::show_triangles`]).
    start_with_triangles: bool,
    /// The cubes, floor and axes, rebuilt every frame.
    lines: Lines3d,
    /// The help panel, rebuilt every frame.
    canvas: Canvas,
    /// Panel text, written with `write!` (never `format!`: it allocates).
    text: String,
    /// One debug label at a time, written the same way.
    label: String,
    /// Ticks per second over the last whole second, and its counting.
    tick_rate: (f32, f32, u64),
    renderers: Option<Renderers>,
    /// Allocations per frame over the run.
    pub allocs: AllocSummary,
    /// Destroy the GPU device after this frame (`KILN_LOSE_GPU_AT`), to
    /// test recovery (D46).
    pub lose_gpu_at: Option<u64>,
    /// GPU setups so far: 1, plus one per rebuild after a loss.
    pub gpu_setups: u32,
}

/// The GPU side, made in [`Game::setup_gpu`].
struct Renderers {
    triangles: TriangleRenderer,
    lines: LineRenderer,
    canvas: CanvasRenderer,
}

impl Sandbox {
    /// Allocates everything the ticks and frames will use and starts the
    /// worker.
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
        let orbits = (0..MAX_TRIANGLES).map(|_| random_orbit(&mut rng)).collect();

        // One worker for the whole run. Starting a thread every tick would
        // allocate every tick (docs/DECISIONS.md D19). A `sync_channel`
        // with room for one message each way never allocates after the first
        // use.
        let (jobs, job_rx) = sync_channel::<u64>(1);
        let (result_tx, results) = sync_channel::<u64>(1);
        let worker_data = data.clone();
        let worker = std::thread::Builder::new()
            .name("worker".into())
            .spawn(move || {
                trace::set_thread_name("worker");
                // Its debug-draw queue too, now rather than mid-frame.
                debug::reserve_thread();
                // Ends when the sandbox drops its sender.
                for tick in job_rx {
                    let sum = {
                        zone!("physics (sum)");
                        worker_data.iter().map(|&x| u64::from(x)).sum::<u64>()
                    };
                    // A worker draws too: a marker that circles the grid,
                    // handed to the main thread before it answers (D53).
                    #[allow(clippy::cast_precision_loss, reason = "a tick count")]
                    let (s, c) = sin_cos(tick as f32 * 0.01);
                    let at = Vec3::new(c * 26.0, 4.0, s * 26.0);
                    debug::cross(at, 1.5, Color::rgb(255, 160, 40));
                    debug::text(at + Vec3::Y, Color::rgb(255, 160, 40), "worker");
                    debug::flush_thread();
                    // Its zones too, or they reach the trace only when the
                    // thread exits: the overlay's flame chart showed no
                    // worker row until this was added.
                    trace::flush_thread();
                    if result_tx.send(sum).is_err() {
                        break;
                    }
                }
            })
            .expect("couldn't start the worker thread");
        // A thread's first block on a channel allocates (D34): do it now, not
        // in the first tick.
        let _ = results.recv_timeout(std::time::Duration::from_millis(1));

        let camera = start_camera();
        Sandbox {
            camera,
            prev_camera: camera,
            time: 0.0,
            prev_time: 0.0,
            sorted: data.clone(),
            clip: vec![Vec4::ZERO; points.len()],
            data,
            points,
            jobs: Some(jobs),
            results,
            worker: Some(worker),
            orbits,
            triangles: Vec::with_capacity(MAX_TRIANGLES),
            count: START_TRIANGLES,
            show_triangles: false,
            start_with_triangles: false,
            lines: Lines3d::with_capacity(MAX_LINES),
            canvas: Canvas::with_capacity(4096),
            text: String::with_capacity(1024),
            label: String::with_capacity(64),
            tick_rate: (0.0, 0.0, 0),
            renderers: None,
            allocs: AllocSummary::default(),
            lose_gpu_at: None,
            gpu_setups: 0,
        }
    }

    /// How many triangles the swarm has.
    #[must_use]
    pub fn triangle_count(&self) -> usize {
        self.count
    }

    /// Shows or hides the triangle swarm (T), now and at every reset.
    pub fn show_triangles(&mut self, show: bool) {
        self.show_triangles = show;
        self.start_with_triangles = show;
    }

    /// The camera after the latest tick.
    #[must_use]
    pub fn camera(&self) -> &Camera {
        &self.camera
    }

    /// Moves the camera one tick from the actions and the mouse.
    fn fly(&mut self, ctx: &UpdateCtx<'_>) {
        let a = ctx.actions;
        let c = &mut self.camera;
        if ctx.window.mouse_captured {
            c.yaw -= ctx.input.motion.x * MOUSE_TURN;
            c.pitch -= ctx.input.motion.y * MOUSE_TURN;
        }
        c.yaw += a.axis(TURN) * KEY_TURN * ctx.dt;
        c.pitch += a.axis(PITCH) * KEY_TURN * ctx.dt;
        c.clamp_pitch();
        let speed = if a.is_down(FAST) { SPEED.1 } else { SPEED.0 };
        // Walk on the level (like most games), not along the look.
        let flat = a.axis_pair(MOVE_X, MOVE_Z);
        let (s, co) = sin_cos(c.yaw);
        let ahead = Vec3::new(-s, 0.0, -co);
        let step = c.right() * flat.x + ahead * flat.y + Vec3::Y * a.axis(MOVE_Y);
        c.position += step * (speed * ctx.dt);
    }

    /// Phase 3's fake work: a sort here while the worker sums, and a
    /// transform of 20,000 points.
    fn fake_work(&mut self, tick: u64) {
        let jobs = self.jobs.as_ref().expect("worker stopped");
        jobs.send(tick).expect("worker died");
        {
            zone!("ai (sort)");
            self.sorted.copy_from_slice(&self.data);
            self.sorted.sort_unstable();
        }
        let sum = self.results.recv().expect("worker died");
        black_box(sum);
        zone!("transform points");
        #[allow(clippy::cast_precision_loss, reason = "a tick count")]
        let model = Mat4::from_rotation_y(tick as f32 * 0.02);
        let mvp = self.camera.view_proj(16.0 / 9.0) * model;
        for (c, p) in self.clip.iter_mut().zip(&self.points) {
            *c = mvp.mul_vec4(p.extend(1.0));
        }
        let visible = self.clip.iter().filter(|c| c.w > 0.1).count();
        counter!("visible points", visible);
    }

    /// Debug draw (D53), once a tick: a box, a label and the distance
    /// round each cube near the camera, and an arrow over the nearest.
    /// Drawn until the next tick, so frames between ticks still show them.
    fn debug_shapes(&mut self) {
        zone!("sandbox::debug_shapes");
        let eye = self.camera.position;
        let mut nearest = (f32::MAX, Vec3::ZERO);
        for i in 0..GRID {
            for j in 0..GRID {
                let center = cube_center(i, j);
                let d = (center - eye).length();
                if d < nearest.0 {
                    nearest = (d, center);
                }
                if d > LABEL_DISTANCE {
                    continue;
                }
                let m = cube_transform(i, j, self.time) * Mat4::from_scale(Vec3::splat(1.2));
                debug::obb(&m, Color::rgba(255, 230, 90, 200));
                let label = &mut self.label;
                label.clear();
                let _ = write!(label, "({i},{j}) ");
                debug::write_fixed(label, d, 1);
                label.push_str(" m");
                debug::text(center + Vec3::Y * 2.2, Color::rgb(255, 240, 160), label);
            }
        }
        let (d, center) = nearest;
        if d < 3.0 * LABEL_DISTANCE {
            debug::arrow(center + Vec3::Y * 4.5, center + Vec3::Y * 2.6, Color::CYAN);
            debug::sphere(center, 2.4, Color::rgba(90, 255, 255, 140));
        }
        debug::axes(&Mat4::from_translation(Vec3::new(0.0, 0.02, 0.0)), 1.5);
    }

    /// The grid of cubes, the floor and the axes, at simulated time `t`.
    fn build_scene(&mut self, t: f32) {
        zone!("render::scene");
        let l = &mut self.lines;
        l.clear();
        #[allow(clippy::cast_precision_loss, reason = "a small grid")]
        let half = (GRID - 1) as f32 * SPACING / 2.0;
        for i in 0..GRID {
            for j in 0..GRID {
                let m = cube_transform(i, j, t);
                #[allow(
                    clippy::cast_possible_truncation,
                    clippy::cast_sign_loss,
                    reason = "0..=255"
                )]
                let color = Color::rgb(
                    (90 + i * 165 / GRID) as u8,
                    (120 + (i + j) * 60 / GRID) as u8,
                    (255 - j * 165 / GRID) as u8,
                );
                l.cube(&m, 2.0, color);
            }
        }
        let edge = half + SPACING;
        let floor = Color::rgba(120, 130, 150, 120);
        let mut k = -edge;
        while k <= edge + 0.01 {
            l.line(
                Vec3::new(k, 0.0, -edge),
                Vec3::new(k, 0.0, edge),
                1.0,
                floor,
            );
            l.line(
                Vec3::new(-edge, 0.0, k),
                Vec3::new(edge, 0.0, k),
                1.0,
                floor,
            );
            k += SPACING;
        }
        let axis = |l: &mut Lines3d, to: Vec3, c: Color| l.line(Vec3::ZERO, to * 3.0, 3.0, c);
        axis(l, Vec3::X, Color::rgb(230, 60, 60));
        axis(l, Vec3::Y, Color::rgb(60, 220, 90));
        axis(l, Vec3::Z, Color::rgb(70, 130, 255));
    }

    /// Fills `triangles` with this frame's swarm. Reuses the buffer.
    fn build_triangles(&mut self, t: f32) {
        zone!("render::build");
        self.triangles.clear();
        if !self.show_triangles {
            return;
        }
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

    /// The help panel, top left: what the sandbox is doing and its keys.
    /// The engine's overlay (F1) shows the timings.
    fn build_overlay(&mut self, ctx: &RenderCtx<'_>) {
        zone!("render::overlay");
        #[allow(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "a small scale"
        )]
        let scale = (2.0 * ctx.window.scale_factor).round().max(1.0) as u32;
        #[allow(clippy::cast_precision_loss, reason = "a small scale")]
        let s = scale as f32;
        let cam = self.camera;
        let t = &mut self.text;
        t.clear();
        let _ = writeln!(t, "kiln sandbox  (Phase 8: replays)");
        let _ = write!(t, "ticks  ");
        debug::write_fixed(t, self.tick_rate.0, 0);
        let _ = write!(t, "/s  alpha ");
        debug::write_fixed(t, ctx.alpha, 2);
        t.push('\n');
        let _ = writeln!(
            t,
            "camera ({:.1}, {:.1}, {:.1})  {} lines{}",
            cam.position.x,
            cam.position.y,
            cam.position.z,
            self.lines.len(),
            if self.show_triangles {
                "  + triangles"
            } else {
                ""
            }
        );
        if self.show_triangles {
            let _ = writeln!(t, "       {} triangles (=/-)", self.count);
        }
        let _ = write!(
            t,
            "WASD move  Q/E down/up  Shift fast  arrows turn  T triangles\n\
             F1 overlay  F2 freeze flame chart  F12 write trace\n\
             F5 save replay  F6 replay it  F9 pause  F10 step\n{}",
            if ctx.window.mouse_captured {
                "mouse looks around   Esc: free the mouse"
            } else {
                "click: mouse-look   Esc: quit"
            }
        );

        let c = &mut self.canvas;
        c.clear();
        let pad = 6.0 * s;
        let size = Canvas::text_size(t, scale);
        let origin = Vec2::new(10.0 * s, 10.0 * s);
        let panel = size + Vec2::splat(2.0 * pad);
        c.rect(origin, panel, Color::rgba(8, 10, 16, 200));
        c.rect_outline(origin, panel, 1.0, Color::rgba(255, 255, 255, 60));
        c.text(
            origin + Vec2::splat(pad),
            scale,
            Color::rgb(235, 235, 235),
            t,
        );

        // A crosshair while looking around.
        let (w, h) = ctx.target.size();
        if ctx.window.mouse_captured {
            #[allow(clippy::cast_precision_loss, reason = "window sizes")]
            let mid = Vec2::new(w as f32, h as f32) * 0.5;
            let arm = 6.0 * s;
            let white = Color::rgba(255, 255, 255, 200);
            c.line(
                mid - Vec2::new(arm, 0.0),
                mid + Vec2::new(arm, 0.0),
                s,
                white,
            );
            c.line(
                mid - Vec2::new(0.0, arm),
                mid + Vec2::new(0.0, arm),
                s,
                white,
            );
        }
    }

    /// Records the frame's GPU work into the encoder the engine lends
    /// (D51); the engine adds its overlay and submits.
    fn draw(&mut self, ctx: &mut RenderCtx<'_>, view_proj: &Mat4, t: f32) {
        let Renderers {
            triangles,
            lines,
            canvas,
        } = self.renderers.as_mut().expect("setup_gpu wasn't called");
        {
            let mut pass = ctx.pass(Some(clear_color(t)), "scene");
            triangles.draw(&mut pass, &self.triangles);
            lines.draw(&mut pass, &self.lines, view_proj);
        }
        {
            let mut pass = ctx.pass(None, "hud");
            canvas.draw(&mut pass, &self.canvas);
        }
    }
}

/// South of the grid, a little up, looking at it.
fn start_camera() -> Camera {
    Camera::new(Vec3::new(0.0, 3.0, 28.0), 0.0, -0.08)
}

impl Game for Sandbox {
    fn setup_gpu(&mut self, gpu: &Gpu, format: TargetFormat) {
        self.gpu_setups += 1;
        self.renderers = Some(Renderers {
            triangles: TriangleRenderer::new(gpu, format, MAX_TRIANGLES),
            lines: LineRenderer::new(gpu, format, MAX_LINES),
            canvas: CanvasRenderer::new(gpu, format, 4096),
        });
    }

    /// Back to the start. Nothing here is random, so the seed is unused.
    fn reset(&mut self, _seed: u64) {
        self.camera = start_camera();
        self.prev_camera = self.camera;
        self.time = 0.0;
        self.prev_time = 0.0;
        self.count = START_TRIANGLES;
        self.show_triangles = self.start_with_triangles;
    }

    fn update(&mut self, ctx: &mut UpdateCtx<'_>) {
        zone!("sandbox::update");
        self.prev_camera = self.camera;
        self.prev_time = self.time;
        let a = ctx.actions;
        if a.was_pressed(BACK) {
            if ctx.window.mouse_captured {
                ctx.capture_mouse(false);
            } else {
                ctx.quit();
            }
        }
        if a.was_pressed(LOOK) && !ctx.window.mouse_captured {
            ctx.capture_mouse(true);
        }
        if a.was_pressed(TRIANGLES) {
            self.show_triangles = !self.show_triangles;
        }
        if a.was_pressed(MORE) {
            self.count = (self.count * 2).min(MAX_TRIANGLES);
        }
        if a.was_pressed(FEWER) {
            self.count = (self.count / 2).max(1);
        }
        self.fly(ctx);
        self.time += ctx.dt;
        self.fake_work(ctx.tick);
        self.debug_shapes();
    }

    /// Everything the ticks change.
    fn hash_state(&self, h: &mut StateHasher) {
        for c in [&self.camera, &self.prev_camera] {
            h.write_vec3(c.position);
            h.write_f32s(&[c.yaw, c.pitch, c.fov_y, c.near]);
        }
        h.write_f32s(&[self.time, self.prev_time]);
        h.write_usize(self.count);
        h.write_bool(self.show_triangles);
    }

    fn render(&mut self, ctx: &mut RenderCtx<'_>) {
        zone!("sandbox::render");
        self.allocs.add(ctx.frame, &ctx.allocs);
        // Ticks per second, measured over each whole second of real time.
        self.tick_rate.1 += ctx.dt;
        if self.tick_rate.1 >= 1.0 {
            #[allow(clippy::cast_precision_loss, reason = "a tick count")]
            let ticks = (ctx.total_ticks.0 - self.tick_rate.2) as f32;
            self.tick_rate = (ticks / self.tick_rate.1, 0.0, ctx.total_ticks.0);
        }

        // D45: draw between the last two ticks.
        let camera = self.prev_camera.lerp(&self.camera, ctx.alpha);
        let t = self.prev_time + (self.time - self.prev_time) * ctx.alpha;
        let (w, h) = ctx.target.size();
        #[allow(clippy::cast_precision_loss, reason = "window sizes")]
        let aspect = w.max(1) as f32 / h.max(1) as f32;
        let (view, proj) = (camera.view(), camera.proj(aspect));
        let view_proj = proj * view;
        // The debug shapes are seen through the same camera (D53).
        ctx.set_camera(&view, &proj);

        self.build_triangles(t);
        counter!("triangles", self.triangles.len());
        self.build_scene(t);
        self.build_overlay(ctx);
        self.draw(ctx, &view_proj, t);

        // D46's test: lose the GPU after a frame is submitted, as a driver
        // reset would. The next frame notices and rebuilds it.
        if self.lose_gpu_at == Some(ctx.frame) {
            ctx.gpu.simulate_loss();
        }
    }
}

/// The middle of cube (`i`, `j`) of the grid.
fn cube_center(i: usize, j: usize) -> Vec3 {
    #[allow(clippy::cast_precision_loss, reason = "a small grid")]
    let half = (GRID - 1) as f32 * SPACING / 2.0;
    #[allow(clippy::cast_precision_loss, reason = "a small grid")]
    let (x, z) = (i as f32 * SPACING - half, j as f32 * SPACING - half);
    Vec3::new(x, 1.0, z)
}

/// Cube (`i`, `j`)'s place and spin at simulated time `t`.
fn cube_transform(i: usize, j: usize, t: f32) -> Mat4 {
    #[allow(clippy::cast_precision_loss, reason = "a small grid")]
    let phase = (i * GRID + j) as f32 * 0.37;
    let spin =
        Mat4::from_rotation_y(t * 0.6 + phase) * Mat4::from_rotation_x(t * 0.35 + phase * 0.5);
    Mat4::from_translation(cube_center(i, j)) * spin
}

/// A dark colour that drifts slowly through the hues (linear RGB).
fn clear_color(t: f32) -> LinearRgba {
    let (s, c) = sin_cos(t * 0.4);
    LinearRgba::rgb(0.02 + 0.015 * s, 0.02 + 0.015 * c, 0.04 - 0.015 * s)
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

    /// Adds the counts of the frame before frame `index` (what a frame's
    /// `allocs` holds).
    pub fn add(&mut self, index: u64, d: &ScopedStats) {
        if index <= Self::WARM_UP {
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
