//! The overlay (D52): a frame-time graph, p50/p99/worst numbers, a flame
//! chart of the slowest recent frame, counters, and the debug-draw shapes,
//! drawn on top of the game in one pass of the frame's encoder (D51).

use crate::draw::{self, AXIS_COLORS, DrawStats, LINE_CAPACITY, Shapes};
use crate::export::Exporter;
use crate::num::write_fixed;
use kiln_alloc::{Scope, ScopedStats};
use kiln_math::{Color, Mat4, Vec2, Vec3};
use kiln_render::{
    Canvas, CanvasRenderer, DrawCounts, FrameEncoder, GLYPH_ADVANCE, GLYPH_HEIGHT, Gpu,
    GpuFrameTime, LINE_HEIGHT, LineRenderer, Pass, Target, TargetFormat,
};
use kiln_trace::{CounterView, FrameStats, ZoneView, zone};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Frames the graph shows, one bar each (D52).
pub const GRAPH_FRAMES: usize = 240;
/// Seconds between rebuilds of the panel's numbers: four times a second,
/// slow enough to read (D52).
const PANEL_EVERY: f32 = 0.25;
/// Seconds the flame chart keeps one frame: the slowest of each second.
const FLAME_EVERY: f32 = 1.0;
/// Zones the flame chart has room for without allocating.
const FLAME_ZONES: usize = 8192;
/// Threads the flame chart gives a row to.
const MAX_THREADS: usize = 64;
/// Rows (thread × nesting depth) the flame chart draws at most.
const MAX_LANES: usize = 24;
/// 2D primitives the overlay's canvases hold before growing.
const CANVAS_CAPACITY: usize = 16 * 1024;
/// Counters the panel lists.
const MAX_COUNTERS: usize = 24;
/// Counters the engine records that the panel already shows in its own
/// lines: left out of its list.
const SHOWN_ELSEWHERE: [&str; 6] = [
    "heap allocs per frame",
    "renderer allocs per frame",
    "platform allocs per frame",
    "ticks this frame",
    "ticks dropped",
    "gpu frame µs",
];
/// Seconds an export's message stays on the panel.
const MESSAGE_SECONDS: f32 = 6.0;
/// "No encoder": a frame that drew nothing.
const NO_ENCODER: u64 = u64::MAX;

const PANEL_BG: Color = Color::rgba(8, 10, 16, 210);
const TEXT: Color = Color::rgb(230, 230, 230);
const DIM: Color = Color::rgba(230, 230, 230, 150);
const CPU: Color = Color::rgb(90, 210, 255);
const GPU: Color = Color::rgb(255, 120, 220);
const GOOD: Color = Color::rgb(90, 200, 110);
const SLOW: Color = Color::rgb(230, 190, 60);
const BAD: Color = Color::rgb(235, 70, 60);
/// The status line ("PAUSED", "REPLAY ...").
const STATUS: Color = Color::rgb(255, 210, 90);
/// The problems list (assets that failed, D106).
const PROBLEM: Color = Color::rgb(255, 110, 100);
/// Problems lines drawn at most; the rest are counted.
const MAX_PROBLEM_LINES: usize = 12;
/// Flame-chart colours, picked by a hash of the zone's name.
const PALETTE: [Color; 10] = [
    Color::rgb(78, 121, 167),
    Color::rgb(242, 142, 43),
    Color::rgb(118, 183, 178),
    Color::rgb(89, 161, 79),
    Color::rgb(237, 201, 72),
    Color::rgb(176, 122, 161),
    Color::rgb(225, 87, 89),
    Color::rgb(156, 117, 95),
    Color::rgb(105, 140, 200),
    Color::rgb(150, 160, 70),
];

/// One frame on the graph.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Sample {
    /// The whole frame, end to end, in ms.
    pub frame_ms: f32,
    /// The frame without the platform's waits (vsync, limiter), in ms.
    pub cpu_ms: f32,
    /// The GPU's time for the frame, in ms, once it has arrived (1–2
    /// frames later, D41); `None` before, or if nothing was drawn.
    pub gpu_ms: Option<f32>,
    /// The frame's [`FrameEncoder::id`], to match its GPU time.
    encoder: u64,
}

impl Default for Sample {
    fn default() -> Sample {
        Sample {
            frame_ms: 0.0,
            cpu_ms: 0.0,
            gpu_ms: None,
            encoder: NO_ENCODER,
        }
    }
}

/// What the runtime tells the overlay each frame: all of it about the
/// **previous** frame, the last one the trace has finished.
#[derive(Clone, Copy, Debug, Default)]
pub struct FrameInfo {
    /// Real time since the previous frame.
    pub dt: Duration,
    /// What the previous frame allocated, by scope.
    pub allocs: ScopedStats,
    /// The previous frame's draw calls and instances.
    pub draws: DrawCounts,
    /// Ticks this frame ran.
    pub ticks: u32,
    /// Ticks dropped so far (D45).
    pub ticks_dropped: u64,
    /// One refresh of the display, when vsync paces the frames.
    pub refresh: Option<Duration>,
    /// The previous frame's [`FrameEncoder::id`], if it drew anything.
    pub encoder: Option<u64>,
}

/// Where the budget the graph colours against comes from.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Budget {
    /// One display refresh (vsync).
    Vsync,
    /// 1/60 s: uncapped, or the refresh is unknown.
    Default,
    /// Set by the game.
    Set,
}

/// The GPU side, rebuilt after a lost GPU.
struct Renderers {
    canvas: CanvasRenderer,
    /// For shapes drawn onto the screen image, in a frame with no scene
    /// pass.
    lines: LineRenderer,
    /// For shapes drawn into the scene pass, depth-tested (D82).
    scene_lines: Option<LineRenderer>,
}

/// The in-game overlay (D52) and the debug-draw shapes' renderer (D53).
///
/// The runtime owns one: each frame it calls [`record`](Overlay::record)
/// (cheap, always), and when there is something to draw into,
/// [`draw`](Overlay::draw) after the game's passes, into the same encoder
/// (D51). F1, F2 and F12 reach it as [`toggle`](Overlay::toggle),
/// [`toggle_freeze`](Overlay::toggle_freeze) and
/// [`export_trace`](Overlay::export_trace).
///
/// Nothing here allocates per frame: every buffer is sized up front. An
/// export allocates on demand, in `Scope::Dev`.
pub struct Overlay {
    visible: bool,
    frozen: bool,
    budget_set: Option<Duration>,
    budget_ms: f32,
    budget: Budget,
    keys_help: String,
    renderers: Option<Renderers>,

    samples: [Sample; GRAPH_FRAMES],
    /// Samples recorded so far.
    recorded: u64,
    last_trace_frame: Option<u64>,

    panel_age: f32,
    panel_dirty: bool,
    stats: FrameStats,
    counters: Vec<CounterView>,
    /// Kiln's worst allocations in a frame since the panel was rebuilt,
    /// and what the panel shows.
    kiln_worst: u64,
    kiln_shown: u64,
    allocs: ScopedStats,
    draws: DrawCounts,
    ticks: u32,
    ticks_dropped: u64,
    draw_stats: DrawStats,

    flame: Vec<ZoneView>,
    flame_ns: u64,
    candidate: Vec<ZoneView>,
    candidate_ns: u64,
    flame_age: f32,

    exporter: Exporter,
    export_dir: PathBuf,
    last_export: Option<PathBuf>,
    message: String,
    message_age: f32,
    status: String,
    /// Lines of problems, `\n`-separated (D106).
    problems: String,
    /// The problems list's heading, rewritten each frame.
    problems_head: String,

    camera: Option<(Mat4, Mat4)>,
    live: Canvas,
    panel: Canvas,
    text: String,
    label: String,
    /// The target size and text scale the panel was laid out for.
    panel_layout: (u32, u32, u32),
    /// This frame's debug lines were drawn into the scene pass already.
    shapes_in_scene: bool,
}

impl std::fmt::Debug for Overlay {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Overlay")
            .field("visible", &self.visible)
            .field("frozen", &self.frozen)
            .field("budget_ms", &self.budget_ms)
            .field("recorded", &self.recorded)
            .finish_non_exhaustive()
    }
}

impl Overlay {
    /// An overlay, shown at the start if `visible`. `keys_help` is the
    /// panel's last line, naming the keys (e.g. "F1 hide  F2 freeze  F12
    /// export trace").
    #[must_use]
    pub fn new(visible: bool, keys_help: &str) -> Overlay {
        Overlay {
            visible,
            frozen: false,
            budget_set: None,
            budget_ms: 1000.0 / 60.0,
            budget: Budget::Default,
            keys_help: keys_help.to_owned(),
            renderers: None,
            samples: [Sample::default(); GRAPH_FRAMES],
            recorded: 0,
            last_trace_frame: None,
            panel_age: 0.0,
            panel_dirty: true,
            stats: FrameStats::default(),
            counters: Vec::with_capacity(256),
            kiln_worst: 0,
            kiln_shown: 0,
            allocs: ScopedStats::default(),
            draws: DrawCounts::default(),
            ticks: 0,
            ticks_dropped: 0,
            draw_stats: DrawStats::default(),
            flame: Vec::with_capacity(FLAME_ZONES),
            flame_ns: 0,
            candidate: Vec::with_capacity(FLAME_ZONES),
            candidate_ns: 0,
            flame_age: 0.0,
            exporter: Exporter::new(),
            export_dir: PathBuf::from("."),
            last_export: None,
            message: String::with_capacity(512),
            message_age: 0.0,
            status: String::with_capacity(128),
            problems: String::new(),
            problems_head: String::with_capacity(32),
            camera: None,
            live: Canvas::with_capacity(CANVAS_CAPACITY),
            panel: Canvas::with_capacity(4096),
            text: String::with_capacity(4096),
            label: String::with_capacity(256),
            panel_layout: (0, 0, 0),
            shapes_in_scene: false,
        }
    }

    /// Makes the overlay's GPU objects. Called again after a lost GPU, like
    /// a game's `setup_gpu` (D46). `screen` is the format
    /// [`draw`](Overlay::draw)'s target has; `scene`, if there is one, the
    /// format of the pass [`draw_shapes`](Overlay::draw_shapes) is given.
    pub fn setup_gpu(&mut self, gpu: &Gpu, screen: TargetFormat, scene: Option<TargetFormat>) {
        self.renderers = Some(Renderers {
            canvas: CanvasRenderer::new(gpu, screen, CANVAS_CAPACITY),
            lines: LineRenderer::new(gpu, screen, 2 * LINE_CAPACITY),
            scene_lines: scene.map(|f| LineRenderer::new(gpu, f, 2 * LINE_CAPACITY)),
        });
        // A new GPU numbers its frames from 0 again: forget the old ones.
        for s in &mut self.samples {
            s.encoder = NO_ENCODER;
        }
    }

    /// Whether the panels are shown (F1). Debug-draw shapes are drawn
    /// either way (D53).
    #[must_use]
    pub fn visible(&self) -> bool {
        self.visible
    }

    /// Shows or hides the panels.
    pub fn set_visible(&mut self, visible: bool) {
        if visible && !self.visible {
            self.restart_flame();
        }
        self.visible = visible;
        self.panel_dirty = true;
    }

    /// The flame chart starts over from the next frame: the slowest frame
    /// seen before it stopped looking is old news (R18).
    fn restart_flame(&mut self) {
        self.candidate.clear();
        self.candidate_ns = 0;
        self.flame_age = FLAME_EVERY;
    }

    /// F1: shows or hides the panels.
    pub fn toggle(&mut self) {
        self.set_visible(!self.visible);
    }

    /// Whether the flame chart is frozen (F2).
    #[must_use]
    pub fn frozen(&self) -> bool {
        self.frozen
    }

    /// F2: freezes the flame chart on the frame it shows, or lets it move
    /// on again (puffin's pause, D52).
    pub fn toggle_freeze(&mut self) {
        self.frozen = !self.frozen;
        if !self.frozen {
            self.restart_flame();
        }
        self.panel_dirty = true;
    }

    /// F12: writes the trace to `kiln-YYYYMMDD-HHMMSS.pftrace` in the
    /// export folder (the working folder unless
    /// [`set_export_dir`](Overlay::set_export_dir) changed it), encoded on a
    /// background thread (D54). Returns `false`, doing nothing, while an
    /// export is still running.
    pub fn export_trace(&mut self) -> bool {
        let started = self.exporter.start(&self.export_dir);
        if started {
            let _dev = kiln_alloc::enter(Scope::Dev);
            self.message.clear();
            self.message.push_str("exporting the trace...");
            self.message_age = 0.0;
            self.panel_dirty = true;
        }
        started
    }

    /// Writes `bytes` to `kiln-YYYYMMDD-HHMMSS.<extension>` in the export
    /// folder on the export thread, as [`export_trace`](Overlay::export_trace)
    /// does a trace: F5's replays (D57). Returns `false`, doing nothing,
    /// while an export is still running. The panel says when it is written.
    pub fn write_file(&mut self, extension: &str, bytes: Vec<u8>) -> bool {
        let started = self.exporter.write_file(&self.export_dir, extension, bytes);
        if started {
            let _dev = kiln_alloc::enter(Scope::Dev);
            self.message.clear();
            let _ = write!(self.message, "writing the .{extension} file...");
            self.message_age = 0.0;
            self.panel_dirty = true;
        }
        started
    }

    /// Shows `text` on the panel for a few seconds (and prints it), as
    /// export messages are shown.
    pub fn show_message(&mut self, text: &str) {
        let _dev = kiln_alloc::enter(Scope::Dev);
        self.message.clear();
        self.message.push_str(text);
        self.message_age = 0.0;
        self.panel_dirty = true;
        eprintln!("kiln: {text}");
    }

    /// Sets the status line, drawn at the top middle of the window even
    /// when the panels are hidden: "PAUSED", "REPLAY 120 / 600" (D62).
    /// Empty: no line. Copies only when it changed; doesn't allocate for
    /// lines up to 128 bytes.
    pub fn set_status(&mut self, text: &str) {
        if self.status != text {
            self.status.clear();
            self.status.push_str(text);
        }
    }

    /// The status line.
    #[must_use]
    pub fn status(&self) -> &str {
        &self.status
    }

    /// Sets the problems list: lines (`\n` between them) drawn in red at
    /// the bottom left, even when the panels are hidden, such as assets
    /// that failed to load (D106). Empty: none. Copies only when it
    /// changed (in `Scope::Dev`); the first 12 lines are drawn and the
    /// rest counted.
    pub fn set_problems(&mut self, text: &str) {
        if self.problems != text {
            let _dev = kiln_alloc::enter(Scope::Dev);
            self.problems.clear();
            self.problems.push_str(text);
        }
    }

    /// The problems list.
    #[must_use]
    pub fn problems(&self) -> &str {
        &self.problems
    }

    /// Whether an export is running.
    #[must_use]
    pub fn exporting(&self) -> bool {
        self.exporter.busy()
    }

    /// Where [`export_trace`](Overlay::export_trace) writes its files.
    pub fn set_export_dir(&mut self, dir: impl Into<PathBuf>) {
        self.export_dir = dir.into();
    }

    /// Where exports and F5's replays are written.
    #[must_use]
    pub fn export_dir(&self) -> &Path {
        &self.export_dir
    }

    /// The file the last finished export wrote, if it succeeded.
    #[must_use]
    pub fn last_export(&self) -> Option<&Path> {
        self.last_export.as_deref()
    }

    /// Sets the frame-time budget the graph colours against, instead of the
    /// display's refresh (or 1/60 s when uncapped).
    pub fn set_budget(&mut self, budget: Option<Duration>) {
        self.budget_set = budget;
    }

    /// The budget in use, in ms.
    #[must_use]
    pub fn budget_ms(&self) -> f32 {
        self.budget_ms
    }

    /// The graph's frames, oldest first.
    pub fn history(&self) -> impl Iterator<Item = Sample> + '_ {
        let n = self.recorded.min(GRAPH_FRAMES as u64);
        (self.recorded - n..self.recorded).map(|i| self.samples[(i % GRAPH_FRAMES as u64) as usize])
    }

    /// The zones the flame chart shows: the slowest frame of the last whole
    /// second (or, during the first second, the slowest so far).
    #[must_use]
    pub fn flame_zones(&self) -> &[ZoneView] {
        if self.flame.is_empty() {
            &self.candidate
        } else {
            &self.flame
        }
    }

    /// The view and projection that 3D debug shapes, 3D text and the axis
    /// gizmo are seen through this frame. Until it is set, they are
    /// skipped (D53). Forgotten after each [`draw`](Overlay::draw).
    pub fn set_camera(&mut self, view: &Mat4, proj: &Mat4) {
        self.camera = Some((*view, *proj));
    }

    /// Takes in the previous frame (the last the trace finished): its
    /// times, allocations and draws. Call once per frame, drawn or not.
    pub fn record(&mut self, info: &FrameInfo) {
        zone!("debug::record");
        let dt = info.dt.as_secs_f32();
        self.poll_export(dt);
        (self.budget_ms, self.budget) = match (self.budget_set, info.refresh) {
            (Some(d), _) => (d.as_secs_f32() * 1e3, Budget::Set),
            (None, Some(r)) => (r.as_secs_f32() * 1e3, Budget::Vsync),
            (None, None) => (1000.0 / 60.0, Budget::Default),
        };
        self.allocs = info.allocs;
        self.kiln_worst = self
            .kiln_worst
            .max(info.allocs.scope(Scope::Kiln).heap_requests());
        self.draws = info.draws;
        self.ticks = info.ticks;
        self.ticks_dropped = info.ticks_dropped;
        self.panel_age += dt;

        let Some(f) = kiln_trace::last_frame() else {
            return;
        };
        if self.last_trace_frame == Some(f.index) {
            return;
        }
        self.last_trace_frame = Some(f.index);
        #[allow(clippy::cast_precision_loss, reason = "frame times in ns")]
        let ms = |ns: u64| (ns as f64 * 1e-6) as f32;
        self.samples[(self.recorded % GRAPH_FRAMES as u64) as usize] = Sample {
            frame_ms: ms(f.total_ns),
            cpu_ms: ms(f.cpu_ns()),
            gpu_ms: None,
            encoder: info.encoder.unwrap_or(NO_ENCODER),
        };
        self.recorded += 1;

        if !self.visible {
            return;
        }
        if !self.frozen {
            // Each frame's length is known before its zones are read, so
            // only a new slowest-this-second frame pays for the read (D52).
            self.flame_age += dt;
            if f.total_ns > self.candidate_ns {
                kiln_trace::last_frame_zones(&mut self.candidate);
                self.candidate_ns = f.total_ns;
            }
            if self.flame_age >= FLAME_EVERY {
                std::mem::swap(&mut self.flame, &mut self.candidate);
                self.flame_ns = self.candidate_ns;
                self.candidate.clear();
                self.candidate_ns = 0;
                self.flame_age = 0.0;
            }
        }
        if self.panel_age >= PANEL_EVERY || self.panel_dirty {
            self.stats = kiln_trace::frame_stats();
            kiln_trace::last_frame_counters(&mut self.counters);
            self.kiln_shown = self.kiln_worst;
            self.kiln_worst = 0;
            self.panel_age = 0.0;
            self.panel_dirty = true;
        }
    }

    /// Frames whose GPU times have arrived (`GpuTimer::arrived`): each is
    /// put on its frame's bar, 1–2 frames late (D52).
    pub fn gpu_arrived(&mut self, times: &[GpuFrameTime]) {
        let n = self.recorded.min(GRAPH_FRAMES as u64);
        for t in times {
            for k in 1..=n {
                let s = &mut self.samples[((self.recorded - k) % GRAPH_FRAMES as u64) as usize];
                if s.encoder == t.frame {
                    s.gpu_ms = Some(t.us * 1e-3);
                    break;
                }
            }
        }
    }

    /// Draws the debug shapes' lines into the game's scene pass, where the
    /// depth buffer hides the parts behind solid things (D53, D82). The
    /// runtime calls it as the scene pass ends. [`draw`](Overlay::draw)
    /// then leaves the lines out and adds only their text labels; in a
    /// frame where this wasn't called, it draws the lines too, on top of
    /// everything.
    pub fn draw_shapes(&mut self, pass: &mut Pass<'_>, view_proj: &Mat4) {
        let Some(lines) = self.renderers.as_mut().and_then(|r| r.scene_lines.as_mut()) else {
            return;
        };
        zone!("debug shapes");
        draw::with_main(|tick, frame| {
            lines.draw(pass, &tick.lines, view_proj);
            lines.draw(pass, &frame.lines, view_proj);
        });
        self.shapes_in_scene = true;
    }

    /// Draws the debug shapes and (if shown) the panels into `target`, in a
    /// pass of its own after the game's (D51). Opens no pass when there is
    /// nothing to draw. `scale_factor` is the window's DPI scale.
    pub fn draw(&mut self, encoder: &mut FrameEncoder<'_>, target: Target<'_>, scale_factor: f32) {
        zone!("debug overlay");
        let size = target.size();
        let sf = scale_factor.max(0.5);
        #[allow(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "a small text scale"
        )]
        let scale = (2.0 * sf).round().max(1.0) as u32;
        let view_proj = self.camera.map(|(view, proj)| proj * view);
        self.draw_stats = draw::stats();

        self.live.clear();
        let mut any_shapes = false;
        let live = &mut self.live;
        draw::with_main(|tick, frame| {
            any_shapes = !tick.is_empty() || !frame.is_empty();
            for s in [tick, frame] {
                layout_texts(live, s, view_proj.as_ref(), size, scale);
            }
        });
        if !self.status.is_empty() {
            #[allow(clippy::cast_precision_loss, reason = "window sizes")]
            let mid = size.0 as f32 * 0.5;
            let s = 2 * scale;
            let text = Canvas::text_size(&self.status, s);
            let pad = 4.0 * sf;
            let at = Vec2::new((mid - text.x * 0.5).round(), (8.0 * sf).round());
            self.live.rect(
                at - Vec2::splat(pad),
                text + Vec2::splat(2.0 * pad),
                PANEL_BG,
            );
            self.live.text(at, s, STATUS, &self.status);
        }
        if !self.problems.is_empty() {
            self.layout_problems(size, sf, scale);
        }
        if self.visible {
            let graph = self.build_graph(size, sf, scale);
            self.build_gizmo(
                Vec2::new(graph.0 - 46.0 * sf, graph.1 + 36.0 * sf),
                30.0 * sf,
                scale,
            );
            self.build_flame(size, sf, scale);
            if self.panel_dirty || self.panel_layout != (size.0, size.1, scale) {
                self.build_panel(
                    size,
                    Vec2::new(graph.0 + graph.2, graph.1 + graph.3 + 8.0 * sf),
                    sf,
                    scale,
                );
                self.panel_dirty = false;
                self.panel_layout = (size.0, size.1, scale);
            }
        }
        if let Some(r) = self.renderers.as_mut()
            && (self.visible || any_shapes || !self.status.is_empty() || !self.problems.is_empty())
        {
            let mut pass = encoder.pass(target, None, "debug overlay");
            draw::with_main(|tick, frame| {
                if let Some(vp) = &view_proj
                    && !self.shapes_in_scene
                {
                    r.lines.draw(&mut pass, &tick.lines, vp);
                    r.lines.draw(&mut pass, &frame.lines, vp);
                }
                r.canvas.draw(&mut pass, &tick.canvas);
                r.canvas.draw(&mut pass, &frame.canvas);
            });
            r.canvas.draw(&mut pass, &self.live);
            if self.visible {
                r.canvas.draw(&mut pass, &self.panel);
            }
        }
        self.end_frame();
    }

    /// The problems list, bottom left.
    fn layout_problems(&mut self, size: (u32, u32), sf: f32, scale: u32) {
        let total = self.problems.lines().count();
        let shown = total.min(MAX_PROBLEM_LINES);
        let pad = 4.0 * sf;
        #[allow(clippy::cast_precision_loss, reason = "a dozen lines; window sizes")]
        let (lines, height) = (shown as f32 + 1.0, size.1 as f32);
        let line = Canvas::text_size("X", scale).y + 2.0 * sf;
        let mut at = Vec2::new(pad * 2.0, (height - pad * 2.0 - line * lines).round());
        let mut width = Canvas::text_size("PROBLEMS", scale).x;
        for l in self.problems.lines().take(shown) {
            width = width.max(Canvas::text_size(l, scale).x);
        }
        self.live.rect(
            at - Vec2::splat(pad),
            Vec2::new(width, line * lines) + Vec2::splat(2.0 * pad),
            PANEL_BG,
        );
        let head = &mut self.problems_head;
        head.clear();
        head.push_str("PROBLEMS");
        if total > shown {
            head.push_str(" (");
            #[allow(clippy::cast_precision_loss, reason = "a count of lines")]
            write_fixed(head, (total - shown) as f32, 0);
            head.push_str(" more)");
        }
        self.live.text(at, scale, PROBLEM, &self.problems_head);
        for l in self.problems.lines().take(shown) {
            at.y += line;
            self.live.text(at, scale, PROBLEM, l);
        }
    }

    /// A frame with nothing to draw into (minimized): its debug shapes and
    /// camera are dropped all the same.
    pub fn end_frame(&mut self) {
        draw::end_frame();
        self.camera = None;
        self.shapes_in_scene = false;
    }

    /// Takes in a finished export, and ages its message.
    fn poll_export(&mut self, dt: f32) {
        // Before the outcome exists: it is freed (as it was allocated) in
        // the developer tools' scope, not kiln's.
        let _dev = kiln_alloc::enter(Scope::Dev);
        if let Some(o) = self.exporter.poll() {
            self.message.clear();
            match &o.result {
                Ok(path) => {
                    self.last_export = Some(path.clone());
                    let _ = match o.zones {
                        Some(zones) => write!(
                            self.message,
                            "wrote {} ({zones} zones; encoded in {:.0} ms, written in {:.0} ms)",
                            path.display(),
                            o.encode_ms,
                            o.write_ms
                        ),
                        None => write!(
                            self.message,
                            "wrote {} ({} KB in {:.0} ms)",
                            path.display(),
                            o.bytes.div_ceil(1024),
                            o.write_ms
                        ),
                    };
                    eprintln!("kiln: {}", self.message);
                }
                Err(e) => {
                    let _ = write!(self.message, "writing the file failed: {e}");
                    eprintln!("kiln: {}", self.message);
                }
            }
            self.message_age = 0.0;
            self.panel_dirty = true;
        }
        if !self.message.is_empty() && !self.exporter.busy() {
            self.message_age += dt;
            if self.message_age > MESSAGE_SECONDS {
                self.message.clear();
                self.panel_dirty = true;
            }
        }
    }

    /// The frame graph, top right. Returns its rectangle (x, y, w, h).
    fn build_graph(&mut self, (w, _h): (u32, u32), sf: f32, scale: u32) -> (f32, f32, f32, f32) {
        let bar = sf.round().max(1.0);
        #[allow(clippy::cast_precision_loss, reason = "240 bars")]
        let gw = GRAPH_FRAMES as f32 * bar;
        let gh = (80.0 * sf).round();
        let margin = (10.0 * sf).round();
        #[allow(clippy::cast_precision_loss, reason = "window sizes")]
        let x0 = (w as f32 - margin - gw).max(margin);
        let y0 = margin;
        let c = &mut self.live;
        c.rect(Vec2::new(x0, y0), Vec2::new(gw, gh), PANEL_BG);
        // The graph's top is 2.5 budgets: over-budget bars stay visible.
        let budget = self.budget_ms.max(0.1);
        let px_per_ms = gh / (2.5 * budget);
        let y_of = |ms: f32| y0 + gh - (ms * px_per_ms).clamp(0.0, gh);
        let n = self.recorded.min(GRAPH_FRAMES as u64);
        let first = GRAPH_FRAMES as u64 - n;
        let at = |i: u64| self.samples[((self.recorded - n + i) % GRAPH_FRAMES as u64) as usize];
        let x_of = |i: u64| {
            #[allow(clippy::cast_precision_loss, reason = "under 240")]
            let slot = (first + i) as f32;
            x0 + slot * bar
        };
        let bar_w = if bar >= 3.0 { bar - 1.0 } else { bar };
        for i in 0..n {
            let s = at(i);
            let color = if s.frame_ms <= budget * 1.05 {
                GOOD
            } else if s.frame_ms <= budget * 2.0 {
                SLOW
            } else {
                BAD
            };
            let top = y_of(s.frame_ms);
            c.rect(
                Vec2::new(x_of(i), top),
                Vec2::new(bar_w, y0 + gh - top),
                color,
            );
        }
        for (ms, alpha) in [(budget, 150), (2.0 * budget, 70)] {
            let y = y_of(ms).round();
            c.rect(
                Vec2::new(x0, y),
                Vec2::new(gw, 1.0),
                Color::rgba(255, 255, 255, alpha),
            );
        }
        // CPU and GPU lines through the bars' middles; the GPU line stops
        // where a frame's time hasn't arrived yet.
        let lw = 1.5 * sf;
        let mid = bar * 0.5;
        for i in 1..n {
            let (a, b) = (at(i - 1), at(i));
            let (xa, xb) = (x_of(i - 1) + mid, x_of(i) + mid);
            c.line(
                Vec2::new(xa, y_of(a.cpu_ms)),
                Vec2::new(xb, y_of(b.cpu_ms)),
                lw,
                CPU,
            );
            if let (Some(ga), Some(gb)) = (a.gpu_ms, b.gpu_ms) {
                c.line(Vec2::new(xa, y_of(ga)), Vec2::new(xb, y_of(gb)), lw, GPU);
            }
        }
        let small = scale.div_ceil(2);
        let t = &mut self.label;
        t.clear();
        write_fixed(t, budget, 2);
        t.push_str(" ms");
        let pad = 2.0 * sf;
        c.text(
            Vec2::new(x0 + pad, y_of(budget) - pad - GLYPH_HEIGHT * small_f(small)),
            small,
            DIM,
            t,
        );
        let mut pen = Vec2::new(x0 + pad, y0 + pad);
        for (name, color) in [("frame ", GOOD), ("cpu ", CPU), ("gpu", GPU)] {
            pen = c.text(pen, small, color, name);
        }
        (x0, y0, gw, gh)
    }

    /// The numbers, under the graph, right-aligned to `top_right`.
    fn build_panel(&mut self, _size: (u32, u32), top_right: Vec2, sf: f32, scale: u32) {
        /// Lines of at most this many colours.
        const MAX_LINES: usize = 64;
        let mut colors = [TEXT; MAX_LINES];
        let mut lines = 0;
        let t = &mut self.text;
        t.clear();
        let mut line = |t: &mut String, color: Color| {
            t.push('\n');
            if lines < MAX_LINES {
                colors[lines] = color;
            }
            lines += 1;
        };
        let spread = |t: &mut String, label: &str, p50: f32, p99: f32, worst: f32| {
            t.push_str(label);
            for (name, v) in [("p50 ", p50), ("  p99 ", p99), ("  worst ", worst)] {
                t.push_str(name);
                let pad = if v < 10.0 { " " } else { "" };
                t.push_str(pad);
                write_fixed(t, v, 2);
            }
            t.push_str(" ms");
        };
        let s = self.stats;
        spread(t, "frame ", s.p50_ms, s.p99_ms, s.worst_ms);
        line(t, TEXT);
        spread(t, "cpu   ", s.cpu.p50_ms, s.cpu.p99_ms, s.cpu.worst_ms);
        line(t, CPU);
        if s.gpu_frames > 0 {
            spread(t, "gpu   ", s.gpu.p50_ms, s.gpu.p99_ms, s.gpu.worst_ms);
        } else {
            t.push_str("gpu   no GPU timestamps yet");
        }
        line(t, GPU);
        t.push_str("budget ");
        write_fixed(t, self.budget_ms, 2);
        t.push_str(match self.budget {
            Budget::Vsync => " ms (one refresh)",
            Budget::Default => " ms (1/60 s)",
            Budget::Set => " ms (set by the game)",
        });
        line(t, DIM);
        let a = &self.allocs;
        let _ = write!(
            t,
            "allocs kiln {}  renderer {}  platform {}",
            self.kiln_shown,
            a.scope(Scope::Renderer).heap_requests(),
            a.scope(Scope::Platform).heap_requests()
        );
        line(t, if self.kiln_shown == 0 { TEXT } else { BAD });
        let _ = write!(
            t,
            "draws {}  instances {}",
            self.draws.draws, self.draws.instances
        );
        line(t, TEXT);
        let _ = write!(
            t,
            "ticks {} this frame  {} dropped",
            self.ticks, self.ticks_dropped
        );
        line(t, TEXT);
        let d = self.draw_stats;
        if d.lines + d.shapes + d.texts > 0 || d.dropped > 0 {
            let _ = write!(
                t,
                "debug {} lines  {} shapes  {} texts",
                d.lines, d.shapes, d.texts
            );
            if d.dropped > 0 {
                let _ = write!(t, "  {} dropped", d.dropped);
            }
            line(t, if d.dropped > 0 { SLOW } else { TEXT });
        }
        let listed = self
            .counters
            .iter()
            .filter(|c| !SHOWN_ELSEWHERE.contains(&c.name));
        for c in listed.take(MAX_COUNTERS) {
            let _ = write!(t, "  {} ", c.name);
            #[allow(clippy::cast_possible_truncation, reason = "a displayed value")]
            let v = c.value as f32;
            if c.value.fract() == 0.0 && c.value.abs() < 1e15 {
                #[allow(clippy::cast_possible_truncation, reason = "a whole number")]
                let n = c.value as i64;
                let _ = write!(t, "{n}");
            } else {
                write_fixed(t, v, 2);
            }
            line(t, DIM);
        }
        if !self.message.is_empty() {
            t.push_str(&self.message);
            line(t, SLOW);
        }
        t.push_str(&self.keys_help);
        if self.frozen {
            t.push_str("  (flame chart frozen)");
        }
        line(t, DIM);
        // The last newline would add an empty line.
        t.pop();

        let p = &mut self.panel;
        p.clear();
        let pad = (6.0 * sf).round();
        let size = Canvas::text_size(t, scale) + Vec2::splat(2.0 * pad);
        let min = Vec2::new((top_right.x - size.x).max(0.0), top_right.y);
        p.rect(min, size, PANEL_BG);
        let step = LINE_HEIGHT * small_f(scale);
        let mut y = min.y + pad;
        for (i, text) in t.split('\n').enumerate() {
            p.text(
                Vec2::new(min.x + pad, y),
                scale,
                colors[i.min(MAX_LINES - 1)],
                text,
            );
            y += step;
        }
    }

    /// The flame chart, along the bottom: one row per thread and nesting
    /// depth, zones as bars along the frame's length, labelled where they
    /// fit.
    fn build_flame(&mut self, (w, h): (u32, u32), sf: f32, scale: u32) {
        let (zones, frame_ns) = if self.flame.is_empty() {
            (&self.candidate, self.candidate_ns)
        } else {
            (&self.flame, self.flame_ns)
        };
        if zones.is_empty() || frame_ns == 0 {
            return;
        }
        // Rows: each thread gets as many as its deepest zone needs.
        let mut depth = [0u8; MAX_THREADS];
        for z in zones {
            let t = usize::from(z.thread).min(MAX_THREADS - 1);
            depth[t] = depth[t].max(z.depth.saturating_add(1));
        }
        let mut base = [0usize; MAX_THREADS];
        let mut lanes = 0;
        for (b, &d) in base.iter_mut().zip(&depth) {
            *b = lanes;
            lanes += usize::from(d);
        }
        let lanes = lanes.min(MAX_LANES);
        let small = scale.div_ceil(2);
        let sm = small_f(small);
        let lane_h = (GLYPH_HEIGHT * sm + 4.0 * sf).round();
        let header = (LINE_HEIGHT * sm + 6.0 * sf).round();
        let margin = (10.0 * sf).round();
        #[allow(clippy::cast_precision_loss, reason = "window sizes, a few rows")]
        let (fw, fh) = (w as f32 - 2.0 * margin, header + lanes as f32 * lane_h);
        #[allow(clippy::cast_precision_loss, reason = "window sizes")]
        let top = h as f32 - margin - fh;
        let c = &mut self.live;
        c.rect(Vec2::new(margin, top), Vec2::new(fw, fh), PANEL_BG);
        let t = &mut self.label;
        t.clear();
        t.push_str("slowest frame of the last second: ");
        #[allow(clippy::cast_precision_loss, reason = "a frame time in ns")]
        let frame_ms = (frame_ns as f64 * 1e-6) as f32;
        write_fixed(t, frame_ms, 2);
        t.push_str(" ms");
        if self.frozen {
            t.push_str("  (frozen: F2 to resume)");
        }
        let pad = 3.0 * sf;
        c.text(Vec2::new(margin + pad, top + pad), small, TEXT, t);
        #[allow(clippy::cast_precision_loss, reason = "frame times in ns")]
        let px_per_ns = fw / frame_ns as f32;
        let advance = GLYPH_ADVANCE * sm;
        for z in zones {
            let t_i = usize::from(z.thread).min(MAX_THREADS - 1);
            let lane = base[t_i] + usize::from(z.depth);
            if lane >= lanes {
                continue;
            }
            #[allow(clippy::cast_precision_loss, reason = "ns within a frame, rows")]
            let (x, zw, y) = (
                margin + z.start_ns as f32 * px_per_ns,
                (z.dur_ns as f32 * px_per_ns).max(1.0),
                top + header + lane as f32 * lane_h,
            );
            if x >= margin + fw {
                continue;
            }
            let zw = zw.min(margin + fw - x);
            c.rect(
                Vec2::new(x, y),
                Vec2::new(zw, lane_h - 1.0),
                zone_color(z.name),
            );
            // A label where at least three characters fit: the name, cut
            // to the bar, then its time if there is room.
            #[allow(
                clippy::cast_possible_truncation,
                clippy::cast_sign_loss,
                reason = "a character count"
            )]
            let fit = ((zw - 2.0 * pad) / advance).max(0.0) as usize;
            if fit < 3 {
                continue;
            }
            let label = &mut self.label;
            label.clear();
            label.extend(z.name.chars().take(fit));
            let used = label.chars().count();
            if fit >= used + 7 {
                label.push(' ');
                #[allow(clippy::cast_precision_loss, reason = "a zone time in ns")]
                write_fixed(label, (z.dur_ns as f64 * 1e-6) as f32, 2);
            }
            let ty = y + ((lane_h - 1.0 - GLYPH_HEIGHT * sm) * 0.5).round();
            c.text(
                Vec2::new(x + pad, ty),
                small,
                Color::rgb(250, 250, 250),
                label,
            );
        }
    }

    /// The axis gizmo: X, Y and Z as the camera sees them, from `center`.
    fn build_gizmo(&mut self, center: Vec2, radius: f32, scale: u32) {
        let Some((view, _)) = self.camera else {
            return;
        };
        let small = scale.div_ceil(2);
        let sm = small_f(small);
        let c = &mut self.live;
        let r = radius + 8.0 * sm;
        c.rect(center - Vec2::splat(r), Vec2::splat(2.0 * r), PANEL_BG);
        // Far axes first, so near ones draw over them (the camera looks
        // down -Z: smaller z is farther).
        let mut axes = [(0.0f32, Vec2::ZERO, Color::WHITE, "X"); 3];
        for (slot, ((axis, color), name)) in
            axes.iter_mut().zip(AXIS_COLORS.iter().zip(["X", "Y", "Z"]))
        {
            let v = view.transform_vector3(*axis);
            *slot = (v.z, Vec2::new(v.x, -v.y), *color, name);
        }
        axes.sort_unstable_by(|a, b| a.0.total_cmp(&b.0));
        for (_, dir, color, name) in axes {
            let end = center + dir * radius;
            c.line(center, end, 2.0 * sm, color);
            let half = Vec2::new(GLYPH_ADVANCE, GLYPH_HEIGHT) * (0.5 * sm);
            c.text(end + dir * (5.0 * sm) - half, small, color, name);
        }
    }
}

/// A text scale as a float.
fn small_f(scale: u32) -> f32 {
    #[allow(clippy::cast_precision_loss, reason = "a small scale")]
    let s = scale as f32;
    s
}

/// The colour of a zone's bars, from its name: the same name always gets
/// the same colour (FNV-1a).
fn zone_color(name: &str) -> Color {
    let mut h: u32 = 0x811C_9DC5;
    for b in name.bytes() {
        h = (h ^ u32::from(b)).wrapping_mul(0x0100_0193);
    }
    PALETTE[h as usize % PALETTE.len()]
}

/// Lays out `s`'s text labels into `out`: screen text where it was asked,
/// world text centred on its point's projection (skipped behind the camera,
/// or without one).
fn layout_texts(
    out: &mut Canvas,
    s: &Shapes,
    view_proj: Option<&Mat4>,
    (w, h): (u32, u32),
    scale: u32,
) {
    #[allow(clippy::cast_precision_loss, reason = "window sizes")]
    let (w, h) = (w as f32, h as f32);
    for t in &s.texts {
        let text = &s.chars[t.start as usize..t.end as usize];
        let pos = if t.screen {
            Vec2::new(t.at.x, t.at.y)
        } else {
            let Some(p) = view_proj.and_then(|vp| project(vp, t.at, w, h)) else {
                continue;
            };
            p - Canvas::text_size(text, scale) * 0.5
        };
        out.text(
            Vec2::new(pos.x.round(), pos.y.round()),
            scale,
            t.color,
            text,
        );
    }
}

/// Where `p` lands on a `w` × `h` target, in pixels from the top-left, or
/// `None` if it is behind the camera or far off the screen.
fn project(view_proj: &Mat4, p: Vec3, w: f32, h: f32) -> Option<Vec2> {
    let c = view_proj.mul_vec4(p.extend(1.0));
    if c.w <= 1e-6 {
        return None;
    }
    let (x, y) = (c.x / c.w, c.y / c.w);
    if x.abs() > 2.0 || y.abs() > 2.0 {
        return None;
    }
    Some(Vec2::new((x * 0.5 + 0.5) * w, (0.5 - y * 0.5) * h))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn projection_lands_on_the_screen_or_nowhere() {
        let view = Mat4::look_at_rh(Vec3::new(0.0, 0.0, 5.0), Vec3::ZERO, Vec3::Y);
        let proj = Mat4::perspective_infinite_reverse_rh(1.0, 2.0, 0.1);
        let vp = proj * view;
        let mid = project(&vp, Vec3::ZERO, 200.0, 100.0).unwrap();
        assert!((mid - Vec2::new(100.0, 50.0)).length() < 1e-3, "{mid:?}");
        // Up in the world is up on the screen (smaller y).
        assert!(project(&vp, Vec3::Y, 200.0, 100.0).unwrap().y < 50.0);
        assert!(
            project(&vp, Vec3::new(0.0, 0.0, 10.0), 200.0, 100.0).is_none(),
            "behind"
        );
    }

    #[test]
    fn gpu_times_land_on_their_frames() {
        let mut o = Overlay::new(true, "");
        for i in 0..300u64 {
            o.samples[(o.recorded % GRAPH_FRAMES as u64) as usize] = Sample {
                encoder: 1000 + i,
                ..Sample::default()
            };
            o.recorded += 1;
        }
        o.gpu_arrived(&[
            GpuFrameTime {
                frame: 1298,
                us: 250.0,
            },
            GpuFrameTime {
                frame: 1299,
                us: 500.0,
            },
            // Long gone from the graph: ignored.
            GpuFrameTime {
                frame: 1001,
                us: 9.0,
            },
        ]);
        let h: Vec<Sample> = o.history().collect();
        assert_eq!(h.len(), GRAPH_FRAMES);
        assert_eq!(h[GRAPH_FRAMES - 1].gpu_ms, Some(0.5));
        assert_eq!(h[GRAPH_FRAMES - 2].gpu_ms, Some(0.25));
        assert!(h[..GRAPH_FRAMES - 2].iter().all(|s| s.gpu_ms.is_none()));
    }

    #[test]
    fn the_budget_follows_vsync_unless_set() {
        let mut o = Overlay::new(false, "");
        let info = FrameInfo {
            refresh: Some(Duration::from_micros(6_944)),
            ..FrameInfo::default()
        };
        o.record(&info);
        assert!((o.budget_ms() - 6.944).abs() < 1e-3);
        o.record(&FrameInfo::default());
        assert!((o.budget_ms() - 16.667).abs() < 1e-3);
        o.set_budget(Some(Duration::from_millis(10)));
        o.record(&info);
        assert!((o.budget_ms() - 10.0).abs() < 1e-3);
    }

    /// R18: after F2 unfreezes (or F1 shows the panels again) the flame
    /// chart's next frame is a fresh one, not a slow frame from before.
    #[test]
    fn the_flame_chart_starts_over_after_a_freeze() {
        let mut o = Overlay::new(true, "");
        o.candidate_ns = 99_000_000; // a slow frame from before the freeze
        o.flame_age = 0.5;
        o.toggle_freeze();
        o.toggle_freeze();
        assert_eq!(o.candidate_ns, 0, "not the old slow frame");
        // The next recorded frame is swapped in at once.
        assert!(o.flame_age >= FLAME_EVERY);

        o.candidate_ns = 99_000_000;
        o.set_visible(false);
        o.set_visible(true);
        assert_eq!(o.candidate_ns, 0);
    }

    #[test]
    fn zone_colours_are_stable() {
        assert_eq!(zone_color("update"), zone_color("update"));
        let distinct: Vec<Color> = ["update", "render", "physics", "ai (sort)"]
            .iter()
            .map(|n| zone_color(n))
            .collect();
        assert!(distinct.windows(2).any(|w| w[0] != w[1]));
    }
}
