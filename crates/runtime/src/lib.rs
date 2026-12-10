//! # kiln-runtime (Phase 6, the main loop and the glue)
//!
//! Connects every other crate and runs the frame. A game implements
//! [`Game`] and calls `kiln::run(config, &mut my_game)`.
//!
//! ## What is here
//! - [`Game`]: `setup_gpu`, `update` (fixed ticks) and `render` (once per
//!   frame). The engine calls it as `dyn Game` (D44), so the loop isn't
//!   recompiled inside every game.
//! - [`FixedClock`]: 60 ticks a second by default, counted exactly with
//!   integers, at most 8 a frame (D45).
//! - [`UpdateCtx`] and [`RenderCtx`]: what each call gets, borrowed for
//!   its length.
//! - [`Runner`]: the loop itself, as a `kiln_platform::FrameHandler`. Tests
//!   drive it with hand-made frames (`Frame::headless`), no window needed.
//! - [`run`]: opens the window and runs a game until it quits.
//! - The debug overlay (Phase 7, D51–D54): the runtime owns a
//!   `kiln_debug::Overlay` and the frame's `GpuTimer`, takes F1 / F2 / F12
//!   ([`DebugKeys`]) out of the game's input, and draws the overlay after
//!   the game in the same frame encoder.
//! - Replays (Phase 8, D57–D62): the runtime records every tick from tick
//!   0 (its input and the game's state hash), and can play a recording
//!   back, checking each tick's hash. F5 saves the recording, F6 replays
//!   it, F9 pauses the ticks, F10 steps one.
//! - Snapshots (Phase 12, D113): every few seconds the runtime asks the
//!   game for a [`Snapshot`] of its state and keeps the last few, so F7
//!   rewinds and [`Runner::seek`] replays from the nearest one instead of
//!   from tick 0.
//! - The job pool and the frame arena (Phase 9, D66–D71): the runtime
//!   owns a `kiln_jobs::Jobs` (one worker per core but one) and the main
//!   thread's frame [`Arena`], reset at the start of every frame, and lends
//!   both to the game as `ctx.jobs` and `ctx.arena`.
//!
//! ## One frame
//! ```text
//! reset the frame arena; count the last frame's jobs and arena use
//! take the debug keys out of the frame's input; fold it into the ticks'
//! clock.advance(frame time)  → n ticks (0 to 8; 0 or 1 while paused)
//! n times:                                                           zone "update"
//!     the tick's input: the player's, or the replay's next
//!     actions.evaluate → game.update(ctx) → game.hash_state(hasher)
//!     recording.push(input, hash); while replaying, compare the hash
//!     input.end_tick()
//! overlay.record(the previous frame's times, allocations, draws)
//! if there is a target:                                              zone "render"
//!     FrameEncoder::new(gpu, timer)    one encoder for the frame (D51)
//!     game.render(ctx)                 its passes, through ctx.pass()
//!     overlay.draw(encoder)            debug shapes and panels: one more pass
//!     encoder.submit()                 once
//! ```
//!
//! ## Interpolation (D45)
//! A tick moves the world in steps of 1/60 s, but a 144 Hz screen shows a
//! frame every 1/144 s. So `render` gets [`RenderCtx::alpha`]: how far
//! real time has got into the next tick. A game keeps the previous tick's
//! value of anything that moves and draws `previous.lerp(current, alpha)`.
//! What is drawn is always exactly one tick behind the newest state.
//!
//! ## Ownership model
//! The runtime owns the input state, the action state, the clock, the job
//! pool and the frame arena; the game owns itself. They are lent out as
//! `&` / `&mut` inside the context structs for one call. No
//! `Rc<RefCell<_>>`, no globals except the tracer and the allocator.
//!
//! ## Determinism (D61)
//! A tick sees only its [`UpdateCtx`]: input and window state, both
//! recorded, plus the fixed `dt` and the tick number. The same seed and
//! the same input per tick then give the same simulation on every
//! machine, if the game keeps to the rules: kiln's maths (clippy bans the
//! platform's), no clock (clippy bans `Instant::now`), no hash-map order,
//! no pointer addresses, threads combined in a fixed order (`ctx.jobs`
//! keeps results by chunk number, D69), and `render` never changing
//! simulation state. Replays check it every tick.

mod clock;
mod snapshot;

pub use clock::FixedClock;
pub use snapshot::Snapshot;

pub use kiln_alloc::Arena;
use kiln_alloc::ScopedStats;
pub use kiln_audio::{Audio, AudioConfig, Sounds};
use kiln_debug::{FrameInfo, Overlay};
use kiln_input::{ActionMap, ActionState, InputState, Key};
use kiln_jobs::JobStats;
pub use kiln_jobs::{Jobs, JobsConfig};
use kiln_math::{LinearRgba, Mat4, Vec2};
use kiln_platform::{Frame, FrameHandler, PlatformError, WindowConfig, WindowState};
use kiln_render::{
    Blend, DrawCounts, FrameEncoder, Gpu, GpuTimer, Pass, PresentMode, SceneTargets, Target,
    TargetFormat, Tonemap,
};
pub use kiln_replay::StateHasher;
use kiln_replay::{Header, Recording, ReplayCursor, TickInput, TickWindow};
use kiln_trace::{counter, zone};
use std::fmt::Write as _;
use std::path::PathBuf;
use std::time::Duration;

/// A game, as the engine sees it. The engine owns the loop and calls these;
/// the game never calls the engine's loop itself (as a web page's handlers
/// are called by the browser).
///
/// ```no_run
/// use kiln_runtime::{Config, Formats, Game, RenderCtx, UpdateCtx};
/// use kiln_render::Gpu;
/// use kiln_math::LinearRgba;
///
/// struct Counter {
///     ticks: u64,
/// }
///
/// impl Game for Counter {
///     fn setup_gpu(&mut self, _gpu: &Gpu, _formats: Formats) {}
///     fn reset(&mut self, _seed: u64) {
///         self.ticks = 0;
///     }
///     fn update(&mut self, ctx: &mut UpdateCtx<'_>) {
///         self.ticks += 1;
///         if self.ticks == 600 {
///             ctx.quit(); // after ten seconds
///         }
///     }
///     fn render(&mut self, ctx: &mut RenderCtx<'_>) {
///         // The 3D scene's pass, cleared to black; renderers would draw
///         // into it.
///         let _pass = ctx.scene_pass(LinearRgba::BLACK, "scene");
///     }
/// }
///
/// kiln_runtime::run(Config::default(), &mut Counter { ticks: 0 })?;
/// # Ok::<(), kiln_platform::PlatformError>(())
/// ```
pub trait Game {
    /// Creates the game's GPU objects (renderers, pipelines, buffers).
    /// Called once the GPU is ready, and **again** after the GPU was lost
    /// and rebuilt (D46): replace everything made from an older [`Gpu`].
    ///
    /// `formats` says what the renderers will draw into: build each for
    /// `formats.scene` (drawn in [`RenderCtx::scene_pass`]) or
    /// `formats.screen` (drawn in [`RenderCtx::pass`]).
    fn setup_gpu(&mut self, gpu: &Gpu, formats: Formats);

    /// Puts the simulation back to its state before tick 0, deriving every
    /// random sequence from `seed` (e.g. `Rng::stream(seed, id)`). Called
    /// before the first tick, and again before each replay (D57). GPU
    /// objects and loaded data can stay; everything the ticks change must
    /// start over, or a replay will play out differently (which its hashes
    /// will show).
    fn reset(&mut self, seed: u64);

    /// One simulation tick of exactly [`UpdateCtx::dt`] seconds. Runs 60
    /// times a second whatever the frame rate (0, 1 or several times a
    /// frame), so the same input gives the same result on every machine.
    /// Read only what `ctx` gives: never the clock (D61).
    fn update(&mut self, ctx: &mut UpdateCtx<'_>);

    /// Hashes the simulation state the ticks change, after each tick, so a
    /// replay can name the first tick that played out differently (D59).
    /// Write every value that matters; slices of floats are the fastest
    /// (`h.write_f32s`). The default hashes nothing, and a replay then
    /// says it can't check.
    fn hash_state(&self, h: &mut StateHasher) {
        let _ = h;
    }

    /// Copies everything the ticks change into `s` (see [`Snapshot`]),
    /// so a replay can start here instead of from tick 0 (D113). Called
    /// every [`Config::snapshot_every`] ticks, after the tick and its
    /// hash. The default saves nothing and returns `false`: the runtime
    /// then stops asking, and rewinding replays from tick 0.
    fn save_snapshot(&self, s: &mut Snapshot) -> bool {
        let _ = s;
        false
    }

    /// Puts back the state [`save_snapshot`](Game::save_snapshot) saved,
    /// reading the parts in the order they were saved. Like
    /// [`reset`](Game::reset), it must leave nothing behind that the
    /// ticks change, or the replay from here plays out differently.
    fn load_snapshot(&mut self, s: &Snapshot) {
        let _ = s;
    }

    /// Draws one frame, blending the last two ticks by
    /// [`RenderCtx::alpha`]: the 3D scene in [`RenderCtx::scene_pass`],
    /// then 2D on top in passes opened with [`RenderCtx::pass`]. Not
    /// called while minimized.
    ///
    /// Runs a different number of times per tick on each machine, so it
    /// must not change simulation state: only what is drawn (D61).
    fn render(&mut self, ctx: &mut RenderCtx<'_>);

    /// The game's sound store, if it has one (`Assets::sounds_mut`, or
    /// its own [`Sounds`]): the runtime sends what changed in it (sounds
    /// loaded, reloaded, removed, their settings) to the audio thread at
    /// the start of each frame, before the ticks, so a sound loaded
    /// before tick 0 can be played on tick 0 (D130). The default has
    /// none.
    fn sounds(&mut self) -> Option<&mut Sounds> {
        None
    }
}

/// The two kinds of target a game draws into (D82). A renderer is built
/// for one and can only draw into passes of that kind.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Formats {
    /// The 3D scene: HDR colour with a depth buffer and (by default) 4×
    /// MSAA. [`RenderCtx::scene_pass`] draws into it.
    pub scene: TargetFormat,
    /// The window's image: 2D, HUDs, the overlay. [`RenderCtx::pass`]
    /// draws into it.
    pub screen: TargetFormat,
}

/// How to run a game. Start from `Config::default()` and change what you
/// need; [`with_env`](Config::with_env) adds the `KILN_*` overrides.
#[derive(Clone, Debug)]
pub struct Config {
    /// The window: title, size, vsync, frame cap.
    pub window: WindowConfig,
    /// Simulation ticks per second (D45). 60 by default.
    pub ticks_per_second: u32,
    /// The most ticks one frame runs; time owed beyond that is dropped
    /// (D45). 8 by default.
    pub max_ticks_per_frame: u32,
    /// The game's action bindings ([`UpdateCtx::actions`]).
    pub actions: ActionMap,
    /// Close after this many frames, for measurements and tests.
    pub max_frames: Option<u64>,
    /// Show the debug overlay's panels from the start (F1 toggles them).
    /// Off by default.
    pub overlay: bool,
    /// Smooth the scene's edges with 4× MSAA (D78). On by default; off
    /// saves 16–32% of the scene's GPU time.
    pub msaa: bool,
    /// The keys the runtime keeps for itself (F1, F2, F12).
    pub debug_keys: DebugKeys,
    /// The frame time the overlay's graph colours against. `None` (the
    /// default): one display refresh with vsync, otherwise 1/60 s (D52).
    pub frame_budget: Option<Duration>,
    /// The game's name, saved in its replays.
    pub name: String,
    /// The game's build, saved in its replays: its version, ideally with
    /// its commit. A replay recorded by another build plays with a
    /// warning (D60).
    pub build_id: String,
    /// The seed [`Game::reset`] gets before tick 0. `None` (the default):
    /// a different one each run, from the clock.
    pub seed: Option<u64>,
    /// A replay file to play from the start (`KILN_REPLAY`).
    pub replay: Option<PathBuf>,
    /// The job pool ([`UpdateCtx::jobs`]): workers, spin, scratch sizes
    /// (D66–D71). The runtime adds its debug-draw hooks.
    pub jobs: JobsConfig,
    /// The frame arena's size in bytes ([`UpdateCtx::arena`]): 4 MB. A
    /// frame that needs more takes another block from the heap, once
    /// (D70).
    pub frame_arena: usize,
    /// Ticks between [`Snapshot`]s (D113): 300 (5 s). 0 takes none.
    pub snapshot_every: u32,
    /// Snapshots kept: 24, so rewinding reaches 2 minutes back before it
    /// has to start from tick 0. Each holds a copy of the game's state:
    /// a world of 10 MB keeps 240 MB.
    pub snapshots: usize,
    /// Sound (D124–D130): voices, ring sizes, and whether to open the
    /// output device at all (`KILN_AUDIO=0` doesn't).
    pub audio: AudioConfig,
}

impl Default for Config {
    fn default() -> Config {
        Config {
            window: WindowConfig::default(),
            ticks_per_second: 60,
            max_ticks_per_frame: 8,
            actions: ActionMap::new(),
            max_frames: None,
            overlay: false,
            msaa: true,
            debug_keys: DebugKeys::default(),
            frame_budget: None,
            name: "kiln game".into(),
            build_id: String::new(),
            seed: None,
            replay: None,
            jobs: JobsConfig::default(),
            frame_arena: 4 << 20,
            snapshot_every: 300,
            snapshots: 24,
            audio: AudioConfig::default(),
        }
    }
}

/// The keys the runtime takes out of the game's input for its debug tools
/// (D52, D62). `None` turns one off.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DebugKeys {
    /// Shows or hides the overlay's panels. F1.
    pub overlay: Option<Key>,
    /// Freezes the flame chart. F2.
    pub freeze: Option<Key>,
    /// Writes a Perfetto trace of the last few seconds. F12.
    pub export: Option<Key>,
    /// Saves everything recorded since tick 0 to a `.replay` file. F5.
    pub save_replay: Option<Key>,
    /// Replays the recording from tick 0 in the window, or stops a replay.
    /// F6.
    pub replay: Option<Key>,
    /// Pauses or resumes the ticks (drawing goes on). F9.
    pub pause: Option<Key>,
    /// Runs one tick while paused. F10.
    pub step: Option<Key>,
    /// Goes back 5 seconds and replays from there (from the nearest
    /// snapshot, D113). F7.
    pub rewind: Option<Key>,
}

impl Default for DebugKeys {
    fn default() -> DebugKeys {
        DebugKeys {
            overlay: Some(Key::F1),
            freeze: Some(Key::F2),
            export: Some(Key::F12),
            save_replay: Some(Key::F5),
            replay: Some(Key::F6),
            pause: Some(Key::F9),
            step: Some(Key::F10),
            rewind: Some(Key::F7),
        }
    }
}

/// Which of the debug keys went down this frame.
#[derive(Clone, Copy, Debug, Default)]
struct Pressed {
    overlay: bool,
    freeze: bool,
    export: bool,
    save_replay: bool,
    replay: bool,
    pause: bool,
    step: bool,
    rewind: bool,
}

impl DebugKeys {
    /// The overlay's help line, e.g. "F1 hide  F2 freeze  F12 trace ...".
    fn help(self) -> String {
        let mut s = String::new();
        for (key, what) in [
            (self.overlay, "hide"),
            (self.freeze, "freeze"),
            (self.export, "trace"),
            (self.save_replay, "save replay"),
            (self.replay, "replay"),
            (self.rewind, "rewind"),
            (self.pause, "pause"),
            (self.step, "step"),
        ] {
            if let Some(k) = key {
                if !s.is_empty() {
                    s.push_str("  ");
                }
                s.push_str(k.name());
                s.push(' ');
                s.push_str(what);
            }
        }
        s
    }

    /// Removes the keys from `input`; returns which were pressed.
    fn take(self, input: &mut InputState) -> Pressed {
        let mut take = |key: Option<Key>| {
            key.is_some_and(|k| {
                let pressed = input.was_pressed(k);
                input.forget(k);
                pressed
            })
        };
        Pressed {
            overlay: take(self.overlay),
            freeze: take(self.freeze),
            export: take(self.export),
            save_replay: take(self.save_replay),
            replay: take(self.replay),
            pause: take(self.pause),
            step: take(self.step),
            rewind: take(self.rewind),
        }
    }
}

impl Config {
    /// Applies the environment variables every kiln program understands:
    /// - `KILN_FRAMES=n`: close after `n` frames;
    /// - `KILN_UNCAPPED=1`: no vsync, as many frames as the GPU can draw;
    /// - `KILN_MAX_FPS=n`: at most `n` frames a second;
    /// - `KILN_OVERLAY=1` (or `0`): show the debug overlay from the start
    ///   (or not);
    /// - `KILN_SEED=n`: the seed [`Game::reset`] gets;
    /// - `KILN_REPLAY=path`: play a replay file from the start;
    /// - `KILN_WORKERS=n`: `n` job workers (0: everything on the main
    ///   thread);
    /// - `KILN_AUDIO=0`: no sound device (everything else about sound
    ///   still runs, silently).
    #[must_use]
    pub fn with_env(mut self) -> Config {
        let number = |name| std::env::var(name).ok().and_then(|s| s.parse().ok());
        if let Some(n) = number("KILN_FRAMES") {
            self.max_frames = Some(n);
        }
        if std::env::var_os("KILN_UNCAPPED").is_some_and(|v| v != "0") {
            self.window.surface.present_mode = PresentMode::Uncapped;
        }
        if let Some(n) = number("KILN_MAX_FPS") {
            #[allow(clippy::cast_possible_truncation, reason = "a frame rate")]
            let n = n as u32;
            self.window.max_fps = Some(n);
        }
        if let Some(v) = std::env::var_os("KILN_OVERLAY") {
            self.overlay = v != "0";
        }
        if let Some(v) = std::env::var_os("KILN_MSAA") {
            self.msaa = v != "0";
        }
        if let Some(n) = number("KILN_SEED") {
            self.seed = Some(n);
        }
        if let Some(p) = std::env::var_os("KILN_REPLAY") {
            self.replay = Some(p.into());
        }
        if let Some(n) = number("KILN_WORKERS") {
            #[allow(clippy::cast_possible_truncation, reason = "a thread count")]
            let n = n as usize;
            self.jobs.workers = Some(n);
        }
        if std::env::var_os("KILN_AUDIO").is_some_and(|v| v == "0") {
            self.audio.device = false;
        }
        self
    }
}

/// What the game asked the engine to do.
#[derive(Clone, Copy, Debug, Default)]
struct Requests {
    quit: bool,
    capture: Option<bool>,
    /// Start a run: reset with this seed (`None`: a new one), D137.
    run: Option<Option<u64>>,
    /// Pause or resume the ticks.
    pause: Option<bool>,
    /// Play the run back from this tick.
    replay_from: Option<u64>,
    /// Finish the replay at once.
    skip_replay: bool,
}

/// The camera the debug shapes are seen through: view, projection.
type DebugCamera = Option<(Mat4, Mat4)>;

/// What one tick gets.
#[derive(Debug)]
pub struct UpdateCtx<'a> {
    /// The keyboard and mouse since the last tick.
    pub input: &'a InputState,
    /// This tick's actions, from [`Config::actions`].
    pub actions: &'a ActionState,
    /// The tick's length in seconds: always `1 / ticks_per_second`.
    pub dt: f32,
    /// Ticks run before this one since [`Game::reset`], from 0.
    pub tick: u64,
    /// The window: size, focus, minimized, mouse capture. Recorded, like
    /// the input (D58).
    pub window: WindowState,
    /// The tick is a replay's: its input comes from a recording, and the
    /// runtime ignores [`quit`](UpdateCtx::quit) and
    /// [`capture_mouse`](UpdateCtx::capture_mouse) (D57).
    pub replaying: bool,
    /// The job pool: spread work over every core with
    /// `ctx.jobs.for_each(&mut self.monsters, |m| ...)` (D66–D69). Results
    /// combined by chunk number come out the same on any machine.
    pub jobs: &'a Jobs,
    /// Scratch memory for this frame (D70): `ctx.arena.alloc(..)`,
    /// `ctx.arena.vec()`. Emptied at the start of the next frame, so
    /// nothing in it can be kept: the borrow checker refuses.
    pub arena: &'a Arena,
    /// Sound: `ctx.audio.play(sound, Play::at(position))`. A tick's sounds
    /// start at the tick's own time plus a steady delay, so a rhythm in
    /// the ticks stays a rhythm whatever the frame rate (D128, D130).
    /// Replays play them too; F9 pauses them; a rewind stops them.
    pub audio: &'a mut Audio,
    requests: &'a mut Requests,
}

impl UpdateCtx<'_> {
    /// Closes the game after this frame.
    pub fn quit(&mut self) {
        self.requests.quit = true;
    }

    /// Captures the mouse for mouse-look (`true`) or frees it (D47). See
    /// [`Frame::capture_mouse`].
    pub fn capture_mouse(&mut self, capture: bool) {
        self.requests.capture = Some(capture);
    }

    /// [`RenderCtx::start_run`], asked from a tick (ignored in a replay's
    /// ticks, so a replay can't restart itself).
    pub fn start_run(&mut self) {
        self.requests.run = Some(None);
    }

    /// [`RenderCtx::start_run_with_seed`], asked from a tick.
    pub fn start_run_with_seed(&mut self, seed: u64) {
        self.requests.run = Some(Some(seed));
    }

    /// [`RenderCtx::set_paused`], asked from a tick.
    pub fn set_paused(&mut self, paused: bool) {
        self.requests.pause = Some(paused);
    }

    /// [`RenderCtx::play_run_from`], asked from a tick.
    pub fn play_run_from(&mut self, tick: u64) {
        self.requests.replay_from = Some(tick);
    }
}

/// What one frame's drawing gets.
///
/// The frame's GPU work goes into one encoder that the runtime made and
/// submits after the overlay has drawn (D51). A frame is, in order:
/// 1. [`set_camera`](RenderCtx::set_camera), and anything that must be
///    recorded before the scene pass (a mesh renderer's `prepare`, through
///    [`encoder`](RenderCtx::encoder));
/// 2. one [`scene_pass`](RenderCtx::scene_pass): the 3D scene, in HDR with
///    a depth buffer;
/// 3. any number of [`pass`](RenderCtx::pass)es: 2D drawn on the finished
///    picture.
///
/// A 2D game skips 1 and 2.
#[derive(Debug)]
pub struct RenderCtx<'a> {
    /// The GPU.
    pub gpu: &'a Gpu,
    /// The window's buffer, in physical pixels: what the frame ends up in.
    pub target: Target<'a>,
    encoder: FrameEncoder<'a>,
    scene: &'a mut SceneTargets,
    scene_state: SceneState,
    overlay: &'a mut Overlay,
    camera: DebugCamera,
    /// How far real time has got into the next tick, 0 to 1: draw moving
    /// things at `previous.lerp(current, alpha)` (D45).
    pub alpha: f32,
    /// Real seconds since the previous frame (not a tick's length): for
    /// things that only affect the view, such as a mouse-look camera.
    pub dt: f32,
    /// The keyboard and mouse since the previous frame (each press is seen
    /// by one frame, and separately by one tick).
    pub input: &'a InputState,
    /// The window: size, DPI scale, focus, mouse capture.
    pub window: WindowState,
    /// Frame number, from 0.
    pub frame: u64,
    /// Ticks this frame ran.
    pub ticks: u32,
    /// Ticks run so far, and dropped so far by the per-frame cap (D45).
    pub total_ticks: (u64, u64),
    /// What the previous frame allocated, by scope.
    pub allocs: ScopedStats,
    /// The job pool, as in [`UpdateCtx::jobs`] (to build instance data on
    /// every core, say).
    pub jobs: &'a Jobs,
    /// The frame's scratch memory, as in [`UpdateCtx::arena`]: the same
    /// arena, so what the frame's ticks put there is still there.
    pub arena: &'a Arena,
    /// A replay in progress: (ticks played, ticks in the run). The ticks
    /// this frame were the replay's.
    pub replay: Option<(u64, u64)>,
    /// Sound, as in [`UpdateCtx::audio`], but what `render` plays starts
    /// at once: menus, the UI, anything not part of the simulation. The
    /// listener follows the camera given to
    /// [`set_camera`](RenderCtx::set_camera) unless the game sets one
    /// (`audio.set_listener`).
    pub audio: &'a mut Audio,
    requests: &'a mut Requests,
}

/// How far the frame's scene has got.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SceneState {
    /// No scene pass yet.
    None,
    /// Drawn in HDR, not yet on the screen.
    Drawn,
    /// Tonemapped onto the screen.
    OnScreen,
}

/// The frame's scene pass ([`RenderCtx::scene_pass`]): a [`Pass`] (give
/// `&mut pass` to renderers' `draw`) that, as it ends, lets the engine add
/// the debug shapes, so they are hidden behind whatever is in front of
/// them (D82).
#[derive(Debug)]
pub struct ScenePass<'p> {
    /// Always `Some` until dropped.
    pass: Option<Pass<'p>>,
    overlay: &'p mut Overlay,
    view_proj: Option<Mat4>,
}

impl<'p> std::ops::Deref for ScenePass<'p> {
    type Target = Pass<'p>;
    fn deref(&self) -> &Pass<'p> {
        self.pass.as_ref().expect("only emptied when dropped")
    }
}

impl std::ops::DerefMut for ScenePass<'_> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.pass.as_mut().expect("only emptied when dropped")
    }
}

impl Drop for ScenePass<'_> {
    fn drop(&mut self) {
        if let (Some(pass), Some(vp)) = (self.pass.as_mut(), &self.view_proj) {
            self.overlay.draw_shapes(pass, vp);
        }
        // The pass itself ends here.
        self.pass = None;
    }
}

impl<'a> RenderCtx<'a> {
    /// Starts the frame's scene pass: the 3D world, drawn in HDR (linear
    /// light, values above 1 allowed) with a depth buffer, so near things
    /// hide far ones whatever order they are drawn in, and with smoothed
    /// edges (MSAA, [`Config::msaa`]). It is cleared to `clear`. Renderers
    /// built for [`Formats::scene`] draw into it; dropping it ends it.
    ///
    /// Call [`set_camera`](RenderCtx::set_camera) first: the debug shapes
    /// are drawn at the end of this pass, through that camera. The
    /// picture reaches the window (tonemapped, D78) before the first
    /// [`pass`](RenderCtx::pass), or at the end of the frame.
    ///
    /// # Panics
    /// If called twice in a frame.
    pub fn scene_pass(&mut self, clear: LinearRgba, name: &'static str) -> ScenePass<'_> {
        assert!(
            self.scene_state == SceneState::None,
            "a frame has one scene pass"
        );
        self.scene_state = SceneState::Drawn;
        // Made (and remade) only here, so a game that never opens a scene
        // pass holds none of its textures: ~116 MB at 1080p with MSAA.
        // Does nothing while the window keeps its size (D82).
        let (width, height) = self.target.size();
        self.scene.resize(self.gpu, width, height);
        ScenePass {
            pass: Some(self.encoder.pass(self.scene.target(), Some(clear), name)),
            overlay: self.overlay,
            view_proj: self.camera.map(|(view, proj)| proj * view),
        }
    }

    /// Starts a render pass into the window ([`target`](RenderCtx::target)):
    /// 2D, drawn by renderers built for [`Formats::screen`]. `clear` clears
    /// it first; `None` keeps what is there. After a scene pass the scene's
    /// picture is there and is always kept. Dropping the pass ends it.
    /// `name` labels it in GPU debuggers and on the trace's GPU track.
    /// Passes run in the order they are started; the overlay's comes after
    /// them all.
    pub fn pass(&mut self, clear: Option<LinearRgba>, name: &'static str) -> Pass<'_> {
        self.scene_to_screen();
        let clear = match self.scene_state {
            SceneState::None => clear,
            SceneState::Drawn | SceneState::OnScreen => None,
        };
        self.encoder.pass(self.target, clear, name)
    }

    /// Tonemaps a drawn scene into the window, once (D78).
    fn scene_to_screen(&mut self) {
        if self.scene_state == SceneState::Drawn {
            self.scene_state = SceneState::OnScreen;
            let mut pass = self.encoder.pass(self.target, None, "tonemap");
            self.scene.tonemap(&mut pass);
        }
    }

    /// Picks the curve that maps the scene's HDR colours to the screen,
    /// and the exposure they are multiplied by first (D78). It stays set.
    pub fn set_tonemapping(&mut self, tonemap: Tonemap, exposure: f32) {
        self.scene.set_tonemapping(self.gpu, tonemap, exposure);
    }

    /// The frame's encoder: for work that goes before a pass (a mesh
    /// renderer's `prepare`), to draw into other targets (an offscreen
    /// picture), or to read the draw counts. The runtime submits it.
    pub fn encoder(&mut self) -> &mut FrameEncoder<'a> {
        &mut self.encoder
    }

    /// The camera this frame is seen through, for debug draw: 3D shapes,
    /// 3D text and the overlay's axis gizmo (D53). Call it each frame,
    /// before [`scene_pass`](RenderCtx::scene_pass); without it they are
    /// skipped.
    pub fn set_camera(&mut self, view: &Mat4, proj: &Mat4) {
        self.camera = Some((*view, *proj));
    }

    /// Sets the overlay's problems list: lines (`\n` between them) drawn
    /// in red at the bottom left even when the overlay is hidden, such as
    /// `Assets::problems` (D106). Empty for none. Copies only when the
    /// text changed.
    pub fn set_problems(&mut self, text: &str) {
        self.overlay.set_problems(text);
    }

    /// Closes the game after this frame.
    pub fn quit(&mut self) {
        self.requests.quit = true;
    }

    /// Captures the mouse (`true`) or frees it (D47).
    pub fn capture_mouse(&mut self, capture: bool) {
        self.requests.capture = Some(capture);
    }

    /// Starts a new run after this frame (D137): the game is reset
    /// ([`Game::reset`]) and recording starts again from tick 0, so the
    /// run is what a replay plays. The seed is [`Config::seed`] if one was
    /// given (tests), else a new one each run. A replay in progress ends.
    ///
    /// A menu between runs belongs in `render`, which no replay records;
    /// the ticks go on running meanwhile with the game idle.
    pub fn start_run(&mut self) {
        self.requests.run = Some(None);
    }

    /// [`start_run`](RenderCtx::start_run) with this seed.
    pub fn start_run_with_seed(&mut self, seed: u64) {
        self.requests.run = Some(Some(seed));
    }

    /// Pauses (`true`) or resumes the ticks after this frame, as F9 does:
    /// frames go on drawing, `alpha` holds still, the sounds that follow
    /// the ticks pause (D62, D129). For a pause menu.
    pub fn set_paused(&mut self, paused: bool) {
        self.requests.pause = Some(paused);
    }

    /// Plays the run back from tick `tick` after this frame (0: from its
    /// start), checking every tick against the recording (D57, D113): the
    /// state goes back to the nearest snapshot at or before `tick`, the
    /// ticks from there run at once in silence, and the replay goes on in
    /// real time to the run's end, where the game is as it was. For "watch
    /// how you died". [`replay`](RenderCtx::replay) says how far it is.
    pub fn play_run_from(&mut self, tick: u64) {
        self.requests.replay_from = Some(tick);
    }

    /// Runs the rest of a replay at once (in silence) after this frame,
    /// ending where the run had got to. Stopping halfway isn't offered: the
    /// run's later ticks exist only in the replay.
    pub fn skip_replay(&mut self) {
        self.requests.skip_replay = true;
    }
}

/// The loop: owns the clock and the input state and calls the game. It is
/// `kiln_platform`'s [`FrameHandler`]; [`run`] hands it to the platform, and
/// tests drive it with `Frame::headless`.
pub struct Runner<'g> {
    game: &'g mut dyn Game,
    clock: FixedClock,
    /// Input since the last tick: each frame's is folded in.
    input: InputState,
    map: ActionMap,
    actions: ActionState,
    max_frames: Option<u64>,
    frames: u64,
    /// Real time the frames covered.
    elapsed: Duration,
    /// The part of `elapsed` spent paused (F9): no ticks are owed for it.
    paused_time: Duration,
    keys: DebugKeys,
    overlay: Overlay,
    /// Times every frame's passes on the GPU (D41, D51).
    timer: Option<GpuTimer>,
    /// The scene's HDR, depth and MSAA targets and the tonemap (D82).
    /// Rebuilt with the GPU.
    scene: Option<SceneTargets>,
    msaa: bool,
    /// The previous frame's encoder id and draws, for the overlay.
    last_encoder: Option<u64>,
    last_draws: DrawCounts,
    /// The seed the game was last reset with.
    seed: u64,
    /// [`Config::seed`]: every run's seed when given.
    fixed_seed: Option<u64>,
    /// Ticks since the last reset: [`UpdateCtx::tick`].
    sim_tick: u64,
    hasher: StateHasher,
    /// Every tick since the last reset (D57).
    recording: Recording,
    replay: Option<Replay>,
    last_replay: Option<ReplayReport>,
    paused: bool,
    /// The pause is the game's own (its menu, D137), not F9's: no
    /// "PAUSED" status line over the game's screen.
    paused_by_game: bool,
    /// The build id replays are checked against.
    build_id: String,
    /// Some tick of this replay hashed some state: the replay was checked.
    /// Hashes are compared on every tick either way (an empty hash is
    /// still a hash), so a tick that hashes nothing (a level change)
    /// doesn't stop the checking (D90, R5).
    hashed_any: bool,
    denormals_warned: bool,
    /// The overlay's status line, rebuilt each frame.
    status: String,
    /// The job pool, and its counts at the last frame's start.
    jobs: Jobs,
    last_jobs: JobStats,
    /// The main thread's scratch for each frame (D70).
    arena: Arena,
    /// The snapshots kept, oldest first (D113). Each is the state after
    /// the first `tick` ticks of `recording`.
    kept: Vec<Kept>,
    /// Snapshots no longer kept, for reuse.
    spare: Vec<Snapshot>,
    snapshot_every: u64,
    snapshot_count: usize,
    /// The game saves no snapshots.
    snapshots_off: bool,
    /// Sound: the game's side ([`UpdateCtx::audio`]).
    audio: Audio,
    /// The trace time the frame started (its ticks' times count back
    /// from it, D130), and trace ticks per simulation tick.
    frame_start: u64,
    tick_length: f64,
}

/// A snapshot and what the runtime needs to carry on from it.
#[derive(Debug)]
struct Kept {
    /// Ticks run before it was taken.
    tick: u64,
    /// Where in the recording the next tick's input is.
    at: ReplayCursor,
    /// The actions as that tick left them (presses are edges).
    actions: ActionState,
    snap: Snapshot,
}

/// A replay in progress.
#[derive(Debug)]
struct Replay {
    source: Recording,
    cursor: ReplayCursor,
    diverged: Option<u64>,
}

/// How a replay went: [`Runner::last_replay`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ReplayReport {
    /// Ticks the replay ran.
    pub ticks: u64,
    /// Ticks the recording held.
    pub recorded: u64,
    /// The first tick whose state hash differed from the recording's.
    pub diverged: Option<u64>,
    /// The game hashed its state, so divergence could be seen.
    pub checked: bool,
    /// It ran to the recording's end (not stopped by F6).
    pub finished: bool,
}

/// What a tick sees of the window, for its record.
fn tick_window(w: &WindowState) -> TickWindow {
    TickWindow {
        size: w.size,
        scale_factor: w.scale_factor,
        focused: w.focused,
        minimized: w.minimized,
        mouse_captured: w.mouse_captured,
    }
}

/// A recorded window, as the tick sees it.
fn window_state(w: &TickWindow) -> WindowState {
    WindowState {
        size: w.size,
        scale_factor: w.scale_factor,
        focused: w.focused,
        minimized: w.minimized,
        mouse_captured: w.mouse_captured,
    }
}

/// A seed that differs each run, for games that don't set one (the
/// runtime may read the clock; the simulation may not, D61).
#[allow(clippy::disallowed_methods, reason = "the seed, not the simulation")]
fn clock_seed() -> u64 {
    let ns = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    #[allow(clippy::cast_possible_truncation, reason = "any bits will do")]
    kiln_math::hash64(ns as u64 ^ u64::from(std::process::id()))
}

impl std::fmt::Debug for Runner<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Runner")
            .field("clock", &self.clock)
            .field("frames", &self.frames)
            .finish_non_exhaustive()
    }
}

impl<'g> Runner<'g> {
    /// A loop for `game`, set up from `config` (it keeps a copy of the
    /// action bindings).
    ///
    /// # Panics
    /// If `config` asks for 0 ticks a second or 0 ticks per frame.
    #[must_use]
    pub fn new(config: &Config, game: &'g mut dyn Game) -> Runner<'g> {
        let seed = config.seed.unwrap_or_else(clock_seed);
        let header = Header {
            game: config.name.clone(),
            build_id: config.build_id.clone(),
            kiln_version: env!("CARGO_PKG_VERSION").into(),
            ticks_per_second: config.ticks_per_second,
            seed,
            actions: config.actions.clone(),
        };
        game.reset(seed);
        let mut runner = Runner::reserve(Runner {
            game,
            clock: FixedClock::new(config.ticks_per_second, config.max_ticks_per_frame),
            input: InputState::default(),
            map: config.actions.clone(),
            actions: ActionState::default(),
            max_frames: config.max_frames,
            frames: 0,
            elapsed: Duration::ZERO,
            paused_time: Duration::ZERO,
            keys: config.debug_keys,
            overlay: {
                let mut o = Overlay::new(config.overlay, &config.debug_keys.help());
                o.set_budget(config.frame_budget);
                o
            },
            timer: None,
            scene: None,
            msaa: config.msaa,
            last_encoder: None,
            last_draws: DrawCounts::default(),
            seed,
            fixed_seed: config.seed,
            sim_tick: 0,
            hasher: StateHasher::new(),
            recording: Recording::new(header),
            replay: None,
            last_replay: None,
            paused: false,
            paused_by_game: false,
            build_id: config.build_id.clone(),
            hashed_any: false,
            denormals_warned: false,
            status: String::with_capacity(128),
            jobs: Jobs::new(&JobsConfig {
                // Workers queue debug shapes like any thread; they reserve
                // their queue at start and hand it over when idle (D71).
                on_start: Some(kiln_debug::reserve_thread),
                on_idle: Some(kiln_debug::flush_thread),
                ..config.jobs
            }),
            last_jobs: JobStats::default(),
            arena: Arena::new(config.frame_arena),
            kept: Vec::with_capacity(config.snapshots),
            spare: Vec::with_capacity(config.snapshots),
            snapshot_every: u64::from(config.snapshot_every),
            snapshot_count: config.snapshots,
            snapshots_off: config.snapshot_every == 0 || config.snapshots == 0,
            audio: Audio::new(&config.audio),
            frame_start: 0,
            tick_length: 0.0,
        });
        runner.sync_sounds();
        if let Some(path) = &config.replay {
            let played = std::fs::read(path)
                .map_err(|e| e.to_string())
                .and_then(|b| Recording::read(&b).map_err(|e| e.to_string()))
                .and_then(|rec| runner.play(rec));
            match played {
                Ok(()) => eprintln!("kiln: playing {}", path.display()),
                Err(e) => eprintln!("kiln: can't play {}: {e}", path.display()),
            }
        }
        runner
    }

    /// Starts replaying `rec` from its tick 0: the game is reset with its
    /// seed, and each tick reads the recording's input (with its action
    /// bindings, which stay in use afterwards) instead of the player's,
    /// and checks its state hash against the recording's (D57, D59). At
    /// the recording's end the player takes over; recording goes on
    /// throughout.
    ///
    /// # Errors
    /// If it was recorded at another tick rate.
    pub fn play(&mut self, rec: Recording) -> Result<(), String> {
        let h = &rec.header;
        if h.ticks_per_second != self.clock.ticks_per_second() {
            return Err(format!(
                "recorded at {} ticks a second, the game runs {}",
                h.ticks_per_second,
                self.clock.ticks_per_second()
            ));
        }
        let _dev = kiln_alloc::enter(kiln_alloc::Scope::Dev);
        if h.build_id != self.build_id {
            self.overlay.show_message(&format!(
                "the replay is from build \"{}\", this is \"{}\": it may play out differently",
                h.build_id, self.build_id
            ));
        }
        self.seed = h.seed;
        self.map = h.actions.clone();
        self.recording.header.actions = h.actions.clone();
        self.recording.restart(self.seed);
        self.actions = ActionState::default();
        self.sim_tick = 0;
        self.hashed_any = false;
        self.drop_snapshots_after(0);
        self.game.reset(self.seed);
        // The simulation starts over: its sounds stop (D129).
        self.audio.stop_ticks();
        self.replay = Some(Replay {
            source: rec,
            cursor: ReplayCursor::new(),
            diverged: None,
        });
        Ok(())
    }

    /// Replays from tick `tick`: the game's state is put back to the
    /// nearest [`Snapshot`] at or before it (or reset, for tick 0 or a game
    /// without snapshots), the ticks from there to `tick` run at once
    /// from the recording, and the replay goes on from `tick` in real time
    /// until the recording's end, where the player takes over (D113).
    /// Seeks within the replay running now, or else within everything
    /// recorded; a tick past the end means the end. Every tick replayed
    /// is checked against the recording's hashes, as [`play`] does.
    ///
    /// Returns the tick it restored from (the snapshot's, or 0). The
    /// ticks from there to `tick` run in this call: up to
    /// [`Config::snapshot_every`] of them, or all of them from tick 0 if
    /// `tick` is older than the oldest snapshot kept.
    ///
    /// [`play`]: Runner::play
    pub fn seek(&mut self, tick: u64) -> u64 {
        zone!("runtime::seek");
        let _dev = kiln_alloc::enter(kiln_alloc::Scope::Dev);
        let (source, diverged) = match self.replay.take() {
            Some(r) => (r.source, r.diverged),
            None => (self.recording.clone(), None),
        };
        let target = tick.min(source.ticks());
        let from = self.kept.iter().rposition(|k| k.tick <= target);
        let cursor = match from {
            Some(i) => {
                let k = &self.kept[i];
                k.snap.rewind();
                self.game.load_snapshot(&k.snap);
                self.actions = k.actions;
                self.sim_tick = k.tick;
                let here = self
                    .recording
                    .cursor_at(&k.at)
                    .expect("a kept snapshot is inside the recording");
                self.recording.truncate(&here);
                source
                    .cursor_at(&k.at)
                    .expect("the replay holds every tick recorded")
            }
            None => {
                self.seed = source.header.seed;
                self.recording.restart(self.seed);
                self.actions = ActionState::default();
                self.sim_tick = 0;
                self.game.reset(self.seed);
                ReplayCursor::new()
            }
        };
        let from = self.sim_tick;
        self.drop_snapshots_after(from);
        self.replay = Some(Replay {
            source,
            cursor,
            diverged: diverged.filter(|&d| d < from),
        });
        // The ticks between run now, from the recording, in silence: their
        // sounds would all start at once (D129).
        self.audio.stop_ticks();
        self.audio.set_muted(true);
        let window = window_state(&TickWindow::default());
        let mut ignored = Requests::default();
        while self.sim_tick < target && self.replay.is_some() {
            self.tick(window, &mut ignored, 0);
        }
        self.audio.set_muted(false);
        from
    }

    /// Starts a new run with `seed` (D137): a replay in progress ends, the
    /// game is reset and recording starts again from tick 0.
    pub fn start_run(&mut self, seed: u64) {
        zone!("runtime::start_run");
        self.end_replay();
        let _dev = kiln_alloc::enter(kiln_alloc::Scope::Dev);
        self.seed = seed;
        self.recording.restart(seed);
        self.actions = ActionState::default();
        self.sim_tick = 0;
        self.hashed_any = false;
        self.drop_snapshots_after(0);
        self.game.reset(seed);
        self.audio.stop_ticks();
    }

    /// Carries out what the game asked for this frame, in order: a new
    /// run, pause, a replay, skipping one (D137).
    fn apply(&mut self, r: &Requests) {
        if let Some(seed) = r.run {
            let seed = seed.or(self.fixed_seed).unwrap_or_else(clock_seed);
            self.start_run(seed);
        }
        if let Some(p) = r.pause {
            self.set_paused(p);
            self.paused_by_game = p;
        }
        if let Some(t) = r.replay_from {
            self.seek(t);
        }
        if r.skip_replay {
            self.skip_replay();
        }
    }

    /// Runs the rest of the replay in progress at once, in silence, so the
    /// game ends where the run had got to (D137). Nothing without one.
    pub fn skip_replay(&mut self) {
        if let Some((_, end)) = self.replay_progress() {
            self.seek(end);
        }
    }

    /// F7: back 5 seconds.
    fn rewind(&mut self) {
        let back = 5 * u64::from(self.clock.ticks_per_second());
        let to = self.sim_tick.saturating_sub(back);
        let from = self.seek(to);
        let _dev = kiln_alloc::enter(kiln_alloc::Scope::Dev);
        let how = if from == 0 && to > 0 {
            "from tick 0: the game saves no snapshots".to_owned()
        } else {
            format!("from the snapshot at tick {from}")
        };
        self.overlay
            .show_message(&format!("rewound to tick {to} ({how})"));
    }

    /// Keeps a snapshot of the state after `sim_tick` ticks, in place of
    /// the oldest if the ring is full (D113). Its memory is `Scope::Dev`.
    fn take_snapshot(&mut self) {
        zone!("snapshot");
        let _dev = kiln_alloc::enter(kiln_alloc::Scope::Dev);
        let snap = if self.kept.len() >= self.snapshot_count {
            self.kept.remove(0).snap
        } else {
            self.spare.pop().unwrap_or_default()
        };
        snap.rewind();
        let mut snap = snap;
        if !self.game.save_snapshot(&mut snap) {
            self.snapshots_off = true;
            self.spare.push(snap);
            return;
        }
        snap.trim();
        self.kept.push(Kept {
            tick: self.sim_tick,
            at: self.recording.end(),
            actions: self.actions,
            snap,
        });
    }

    /// Forgets the snapshots after tick `tick` (they are of ticks about
    /// to run differently, or again), keeping their memory.
    fn drop_snapshots_after(&mut self, tick: u64) {
        while self.kept.last().is_some_and(|k| k.tick > tick) {
            let k = self.kept.pop().expect("just checked");
            self.spare.push(k.snap);
        }
    }

    /// The ticks of the snapshots kept now, oldest first.
    pub fn snapshot_ticks(&self) -> impl Iterator<Item = u64> + '_ {
        self.kept.iter().map(|k| k.tick)
    }

    /// Ticks run since the last reset (or the tick a seek landed on): the
    /// next tick's [`UpdateCtx::tick`].
    #[must_use]
    pub fn sim_tick(&self) -> u64 {
        self.sim_tick
    }

    /// Ends the replay now (or when it ran out); the player takes over.
    fn end_replay(&mut self) {
        let Some(r) = self.replay.take() else {
            return;
        };
        let report = ReplayReport {
            ticks: r.cursor.tick(),
            recorded: r.source.ticks(),
            diverged: r.diverged,
            checked: self.hashed_any,
            finished: r.cursor.tick() == r.source.ticks(),
        };
        self.last_replay = Some(report);
        let _dev = kiln_alloc::enter(kiln_alloc::Scope::Dev);
        let how = if report.finished {
            "finished"
        } else {
            "stopped"
        };
        let verdict = match (report.diverged, report.checked) {
            (Some(t), _) => format!("it DIVERGED at tick {t}"),
            (None, false) => "the game hashes no state, so it couldn't be checked".to_owned(),
            (None, true) => "every tick matched the recording".to_owned(),
        };
        self.overlay.show_message(&format!(
            "replay {how} after {} of {} ticks: {verdict}",
            report.ticks, report.recorded
        ));
        // A replay ends in `Scope::Dev`, so its recording is freed there.
        drop(r);
    }

    /// The replay running now: (ticks played, ticks recorded).
    #[must_use]
    pub fn replay_progress(&self) -> Option<(u64, u64)> {
        self.replay
            .as_ref()
            .map(|r| (r.cursor.tick(), r.source.ticks()))
    }

    /// How the last replay to end went.
    #[must_use]
    pub fn last_replay(&self) -> Option<ReplayReport> {
        self.last_replay
    }

    /// Everything recorded since the last reset.
    #[must_use]
    pub fn recording(&self) -> &Recording {
        &self.recording
    }

    /// The seed the game was last reset with.
    #[must_use]
    pub fn seed(&self) -> u64 {
        self.seed
    }

    /// Whether the ticks are paused (F9).
    #[must_use]
    pub fn paused(&self) -> bool {
        self.paused
    }

    /// Pauses or resumes the ticks; frames go on drawing (D62).
    pub fn set_paused(&mut self, paused: bool) {
        self.paused = paused;
        self.audio.pause_ticks(paused);
        self.audio.flush();
    }

    /// Sound: the game's side, as the ticks and `render` get it.
    #[must_use]
    pub fn audio(&self) -> &Audio {
        &self.audio
    }

    /// Sound, to change: [`audio`](Runner::audio).
    pub fn audio_mut(&mut self) -> &mut Audio {
        &mut self.audio
    }

    /// Sends what changed in the game's sound store to the audio thread.
    fn sync_sounds(&mut self) {
        if let Some(sounds) = self.game.sounds() {
            self.audio.sync(sounds);
        }
    }

    /// F5: hands the recording to the export thread to write.
    fn save_recording(&mut self) {
        let _dev = kiln_alloc::enter(kiln_alloc::Scope::Dev);
        let ticks = usize::try_from(self.recording.ticks()).unwrap_or(0);
        let mut bytes = Vec::with_capacity(self.recording.input_bytes() + 8 * ticks + 256);
        self.recording.write(&mut bytes);
        if !self.overlay.write_file("replay", bytes) {
            self.overlay
                .show_message("a file is still being written: try F5 again");
        }
    }

    /// One tick: its input (the player's or the replay's), the game's
    /// update and state hash, the record, the replay's check. Its sounds
    /// are stamped with `at`, the tick's trace time (0: at once, D130).
    fn tick(&mut self, window: WindowState, requests: &mut Requests, at: u64) {
        zone!("update");
        let mut tick = TickInput {
            input: self.input,
            window: tick_window(&window),
        };
        let mut replaying = false;
        if let Some(r) = &mut self.replay
            && let Some(t) = r.cursor.next(&r.source)
        {
            tick = t;
            replaying = true;
        }
        if self.replay.is_some() && !replaying {
            self.end_replay();
        }
        self.map.evaluate(&tick.input, &mut self.actions);
        let mut ignored = Requests::default();
        let mut ctx = UpdateCtx {
            input: &tick.input,
            actions: &self.actions,
            dt: self.clock.dt(),
            tick: self.sim_tick,
            window: if replaying {
                window_state(&tick.window)
            } else {
                window
            },
            replaying,
            jobs: &self.jobs,
            arena: &self.arena,
            audio: &mut self.audio,
            requests: if replaying { &mut ignored } else { requests },
        };
        ctx.audio.set_time(if at == 0 { None } else { Some(at) });
        // Debug shapes queued in a tick last until the next (D53).
        kiln_debug::begin_tick();
        self.game.update(&mut ctx);
        kiln_debug::end_tick();
        self.audio.flush();
        let hash = {
            zone!("hash_state");
            self.hasher.reset();
            self.game.hash_state(&mut self.hasher);
            self.hashed_any |= self.hasher.bytes_written() != 0;
            self.hasher.finish()
        };
        self.recording.push(&tick, hash);
        if let Some(r) = &mut self.replay
            && replaying
            && r.diverged.is_none()
        {
            let at = self.sim_tick;
            let wanted = r.source.hash(at);
            if wanted != Some(hash) {
                r.diverged = Some(at);
                let _dev = kiln_alloc::enter(kiln_alloc::Scope::Dev);
                self.overlay.show_message(&format!(
                    "replay DIVERGED at tick {at}: its state hash differs from the recording's"
                ));
            }
        }
        // The replay's last tick ends it now, not at the next tick.
        if self
            .replay
            .as_ref()
            .is_some_and(|r| r.cursor.tick() == r.source.ticks())
        {
            self.end_replay();
        }
        self.sim_tick += 1;
        self.input.end_tick();
        if !self.snapshots_off && self.sim_tick.is_multiple_of(self.snapshot_every) {
            self.take_snapshot();
        }
    }

    /// The overlay's status line: paused, replaying, diverged.
    fn update_status(&mut self) {
        let s = &mut self.status;
        s.clear();
        if let Some(r) = &self.replay {
            let _ = write!(s, "REPLAY tick {} / {}", r.cursor.tick(), r.source.ticks());
            if let Some(t) = r.diverged {
                let _ = write!(s, "  DIVERGED at tick {t}");
            }
        }
        if self.paused && !self.paused_by_game {
            if !s.is_empty() {
                s.push_str("   ");
            }
            let _ = write!(s, "PAUSED at tick {}", self.sim_tick);
        }
        self.overlay.set_status(&self.status);
    }

    /// Reserves the main thread's debug-draw queues, here at setup rather
    /// than in the first frame that draws a shape (D53, D55).
    fn reserve(self) -> Self {
        kiln_debug::reserve_main_thread();
        self
    }

    /// The draw calls and instances the last drawn frame recorded (the
    /// game's and the overlay's).
    #[must_use]
    pub fn last_draws(&self) -> DrawCounts {
        self.last_draws
    }

    /// The debug overlay.
    #[must_use]
    pub fn overlay(&self) -> &Overlay {
        &self.overlay
    }

    /// The debug overlay, to show it or change its budget.
    pub fn overlay_mut(&mut self) -> &mut Overlay {
        &mut self.overlay
    }

    /// The job pool the game's contexts lend.
    #[must_use]
    pub fn jobs(&self) -> &Jobs {
        &self.jobs
    }

    /// The frame arena the game's contexts lend.
    #[must_use]
    pub fn arena(&self) -> &Arena {
        &self.arena
    }

    /// Resets the frame arena and records the last frame's use of it and
    /// of the job pool as trace counters (D70, D71).
    fn start_frame(&mut self) {
        counter!("frame arena KB", self.arena.used() / 1024);
        self.arena.reset();
        let now = self.jobs.stats();
        let d = now.since(self.last_jobs);
        self.last_jobs = now;
        counter!("jobs", d.jobs + d.inline);
        counter!("job chunks", d.chunks);
        counter!("job chunks on workers", d.worker_chunks);
        counter!("workers spinning us", d.spin_ns / 1000);
        counter!("workers asleep us", d.sleep_ns / 1000);
        // A library may have switched on flush-to-zero (D61), here or in a
        // worker (D69).
        if !self.denormals_warned {
            let place = if !kiln_math::denormals_work() {
                Some("the main thread")
            } else if !self.jobs.denormals_work() {
                Some("a job worker")
            } else {
                None
            };
            if let Some(place) = place {
                self.denormals_warned = true;
                eprintln!(
                    "kiln: denormal floats are flushed to zero on {place}: a library \
                     (an audio plugin or an injected overlay?) changed the CPU's float mode, \
                     so replays will play out differently"
                );
            }
        }
    }

    /// The clock: ticks run and dropped.
    #[must_use]
    pub fn clock(&self) -> &FixedClock {
        &self.clock
    }

    /// Frames run.
    #[must_use]
    pub fn frames(&self) -> u64 {
        self.frames
    }

    /// The real time the frames covered (the sum of their `dt`).
    #[must_use]
    pub fn elapsed(&self) -> Duration {
        self.elapsed
    }

    /// The part of [`elapsed`](Runner::elapsed) spent paused (F9): frames
    /// whose time the clock never got, so no ticks are owed for it.
    #[must_use]
    pub fn paused_time(&self) -> Duration {
        self.paused_time
    }
}

impl FrameHandler for Runner<'_> {
    fn start(&mut self, gpu: &Gpu, format: TargetFormat) {
        zone!("runtime::setup_gpu");
        // Everything made from an older GPU is replaced (D46).
        self.timer = Some(GpuTimer::new(gpu));
        self.last_encoder = None;
        let scene = SceneTargets::new(gpu, format, self.msaa);
        let formats = Formats {
            scene: scene.format(),
            screen: format,
        };
        self.scene = Some(scene);
        self.overlay
            .setup_gpu(gpu, formats.screen, Some(formats.scene));
        self.game.setup_gpu(gpu, formats);
    }

    fn frame(&mut self, frame: &mut Frame<'_>) {
        self.frame_start = kiln_trace::now();
        self.start_frame();
        {
            zone!("audio::begin_frame");
            self.audio.begin_frame();
            self.sync_sounds();
        }
        let mut requests = Requests::default();
        // The debug keys are the runtime's: the game never sees them.
        let mut input = *frame.input;
        let keys = self.keys.take(&mut input);
        if keys.overlay {
            self.overlay.toggle();
        }
        if keys.freeze {
            self.overlay.toggle_freeze();
        }
        if keys.export && !self.overlay.export_trace() {
            eprintln!("kiln: a trace export is still running");
        }
        if keys.save_replay {
            self.save_recording();
        }
        if keys.replay {
            if self.replay.is_some() {
                self.end_replay();
            } else {
                let rec = {
                    let _dev = kiln_alloc::enter(kiln_alloc::Scope::Dev);
                    self.recording.clone()
                };
                // Same tick rate: it can't fail.
                let _ = self.play(rec);
            }
        }
        if keys.rewind {
            self.rewind();
        }
        if keys.pause {
            self.set_paused(!self.paused);
            self.paused_by_game = false;
        }
        self.input.accumulate(&input);
        self.elapsed += frame.dt;
        // Paused: no time passes for the ticks, so `alpha` holds still;
        // F10 runs one (D62).
        let n = if self.paused {
            self.paused_time += frame.dt;
            let step = u32::from(keys.step);
            self.clock.step(step);
            step
        } else {
            self.clock.advance(frame.dt)
        };
        // Each tick's time (D130): the last ends `alpha` ticks before the
        // frame's start, the others one tick apart before it. A step while
        // paused plays at once.
        self.tick_length =
            1e9 / f64::from(self.clock.ticks_per_second()) / kiln_trace::ns_per_tick();
        let alpha = f64::from(self.clock.alpha());
        for i in 0..n {
            let at = if self.paused {
                0
            } else {
                let back = (alpha + f64::from(n - 1 - i)) * self.tick_length;
                #[allow(
                    clippy::cast_possible_truncation,
                    clippy::cast_sign_loss,
                    reason = "trace ticks, positive"
                )]
                let back = back as u64;
                self.frame_start.saturating_sub(back).max(1)
            };
            self.tick(frame.window, &mut requests, at);
        }
        if self.paused && n == 0 {
            // Keys pressed or released while paused reach the next tick
            // that runs, once each, the same for the raw keys and the
            // actions (D90, R25). Motion and the wheel are dropped: they
            // would all land in that one tick (D62).
            self.input.motion = Vec2::ZERO;
            self.input.wheel = Vec2::ZERO;
        }
        self.update_status();
        counter!("ticks this frame", n);
        counter!("ticks dropped", self.clock.dropped());
        self.overlay.record(&FrameInfo {
            dt: frame.dt,
            allocs: frame.allocs,
            draws: self.last_draws,
            ticks: n,
            ticks_dropped: self.clock.dropped(),
            refresh: frame.refresh,
            encoder: self.last_encoder,
        });
        self.last_encoder = None;
        if let (Some(gpu), Some(target), Some(scene)) =
            (frame.gpu, frame.target, self.scene.as_mut())
        {
            zone!("render");
            if let Some(t) = &mut self.timer {
                t.poll();
                self.overlay.gpu_arrived(t.arrived());
                t.clear_arrived();
            }
            // One encoder for the game and the overlay, submitted once
            // (D51).
            let mut encoder = FrameEncoder::new(gpu, self.timer.as_mut());
            // Renderers that interpolate on the GPU read it (D112).
            encoder.set_blend(Blend {
                alpha: self.clock.alpha(),
                tick: self.clock.ticks(),
            });
            let id = encoder.id();
            let mut ctx = RenderCtx {
                gpu,
                target,
                encoder,
                scene,
                scene_state: SceneState::None,
                overlay: &mut self.overlay,
                camera: None,
                alpha: self.clock.alpha(),
                dt: frame.dt.as_secs_f32(),
                input: &input,
                window: frame.window,
                frame: frame.index,
                ticks: n,
                total_ticks: (self.clock.ticks(), self.clock.dropped()),
                allocs: frame.allocs,
                jobs: &self.jobs,
                arena: &self.arena,
                replay: self
                    .replay
                    .as_ref()
                    .map(|r| (r.cursor.tick(), r.source.ticks())),
                audio: &mut self.audio,
                requests: &mut requests,
            };
            ctx.audio.set_time(None);
            self.game.render(&mut ctx);
            // A scene no screen pass followed still has to reach the
            // window.
            ctx.scene_to_screen();
            let RenderCtx {
                mut encoder,
                camera,
                overlay,
                audio,
                ..
            } = ctx;
            if let Some((view, proj)) = &camera {
                overlay.set_camera(view, proj);
                audio.follow_camera(view);
            }
            overlay.draw(&mut encoder, target, frame.window.scale_factor);
            self.last_draws = encoder.submit();
            self.last_encoder = Some(id);
        } else {
            self.overlay.end_frame();
        }
        self.audio.flush();
        self.apply(&requests);
        self.frames += 1;
        if requests.quit || self.max_frames.is_some_and(|m| self.frames >= m) {
            frame.quit();
        }
        if let Some(c) = requests.capture {
            frame.capture_mouse(c);
        }
    }
}

/// What a run did, for the program to report.
#[derive(Clone, Debug)]
pub struct RunInfo {
    /// The window and GPU side: the GPU, the format, frames, GPU rebuilds.
    pub platform: kiln_platform::RunInfo,
    /// Ticks run.
    pub ticks: u64,
    /// Ticks owed but dropped by the per-frame cap (D45).
    pub ticks_dropped: u64,
    /// Ticks run one at a time while paused (F10), which no time paid for;
    /// included in `ticks`.
    pub ticks_stepped: u64,
    /// Real time from the first frame to the last.
    pub elapsed: Duration,
    /// The part of `elapsed` spent paused (F9). The clock owes
    /// `(elapsed - paused) × rate` ticks: `ticks - ticks_stepped +
    /// ticks_dropped`, the whole ones (D90, R20).
    pub paused: Duration,
}

/// Opens the window and runs `game` until it quits, the window closes or
/// [`Config::max_frames`] is reached.
///
/// Must be called on the main thread.
///
/// # Errors
/// If the window or the GPU can't be set up, or the GPU is lost and can't
/// be opened again (D46).
pub fn run(config: Config, game: &mut dyn Game) -> Result<RunInfo, PlatformError> {
    let mut runner = Runner::new(&config, game);
    let platform = kiln_platform::run(config.window, &mut runner)?;
    Ok(RunInfo {
        platform,
        ticks: runner.clock.ticks(),
        ticks_dropped: runner.clock.dropped(),
        ticks_stepped: runner.clock.stepped(),
        elapsed: runner.elapsed,
        paused: runner.paused_time,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use kiln_input::{Action, Key};

    /// A game that moves at 1 unit a tick, and records what it saw.
    #[derive(Default)]
    struct Mover {
        pos: f32,
        updates: u64,
        presses: u32,
        jumps: u32,
        quit_at: Option<u64>,
        setups: u32,
        /// Saw one of the runtime's keys in a tick or a frame (it never
        /// should).
        saw_debug_key: bool,
        resets: u32,
        seed: u64,
    }

    /// Whether `input` shows any of the runtime's keys.
    fn has_debug_key(input: &InputState) -> bool {
        [
            Key::F1,
            Key::F2,
            Key::F12,
            Key::F5,
            Key::F6,
            Key::F7,
            Key::F9,
            Key::F10,
        ]
        .iter()
        .any(|&k| input.is_down(k) || input.was_pressed(k) || input.was_released(k))
    }

    const JUMP: Action = Action(0);

    impl Game for Mover {
        fn setup_gpu(&mut self, _gpu: &Gpu, _formats: Formats) {
            self.setups += 1;
        }
        fn reset(&mut self, seed: u64) {
            self.pos = 0.0;
            self.updates = 0;
            self.resets += 1;
            self.seed = seed;
        }
        fn update(&mut self, ctx: &mut UpdateCtx<'_>) {
            assert_eq!(ctx.tick, self.updates, "ticks are numbered in order");
            assert_eq!(ctx.dt, 1.0 / 60.0);
            self.pos += 1.0;
            self.updates += 1;
            if ctx.input.was_pressed(Key::Space) {
                self.presses += 1;
            }
            if ctx.actions.was_pressed(JUMP) {
                self.jumps += 1;
            }
            if self.quit_at == Some(self.updates) {
                ctx.quit();
                ctx.capture_mouse(true);
            }
            self.saw_debug_key |= has_debug_key(ctx.input);
        }
        fn render(&mut self, ctx: &mut RenderCtx<'_>) {
            self.saw_debug_key |= has_debug_key(ctx.input);
        }
    }

    fn config() -> Config {
        let mut c = Config::default();
        c.actions.bind(JUMP, Key::Space);
        c
    }

    /// Runs `frames` frames of `dt` each; returns the last frame's
    /// requests (quit, capture).
    fn drive(
        runner: &mut Runner<'_>,
        frames: u64,
        dt: Duration,
        input: &mut InputState,
    ) -> (bool, Option<bool>) {
        let mut last = (false, None);
        for i in 0..frames {
            let mut f = Frame::headless(input, None, None, WindowState::new(640, 360), dt, i);
            runner.frame(&mut f);
            last = (f.quit_requested(), f.capture_requested());
            input.end_tick();
        }
        last
    }

    /// The Phase 6 "done when": the game moves the same distance in the
    /// same time at any frame rate.
    #[test]
    fn same_speed_at_any_frame_rate() {
        // 30, 60 and 144 Hz and uncapped (~1,400 fps), for 10 seconds.
        for (frame_ns, frames) in [
            (33_333_334u64, 300u64),
            (16_666_667, 600),
            (6_944_445, 1440),
            (694_445, 14_400),
        ] {
            let mut game = Mover::default();
            let mut runner = Runner::new(&config(), &mut game);
            let mut input = InputState::default();
            drive(
                &mut runner,
                frames,
                Duration::from_nanos(frame_ns),
                &mut input,
            );
            assert_eq!(runner.clock().ticks(), 600, "{frame_ns} ns frames");
            drop(runner);
            assert_eq!(game.pos, 600.0);
        }
    }

    /// A press during a frame that runs no tick (a fast screen) is seen by
    /// the next tick, exactly once, as a key and as an action.
    #[test]
    fn a_press_between_ticks_is_seen_once() {
        let mut game = Mover::default();
        let mut runner = Runner::new(&config(), &mut game);
        let mut input = InputState::default();
        // 4 ms frames: a tick every ~4 frames.
        let dt = Duration::from_millis(4);
        input.key_event(Key::Space, true);
        input.key_event(Key::Space, false);
        drive(&mut runner, 1, dt, &mut input); // no tick yet
        drive(&mut runner, 20, dt, &mut input);
        drop(runner);
        assert!(game.updates >= 4);
        assert_eq!((game.presses, game.jumps), (1, 1));
    }

    #[test]
    fn quit_and_capture_requests_reach_the_frame() {
        let mut game = Mover {
            quit_at: Some(3),
            ..Mover::default()
        };
        let mut runner = Runner::new(&config(), &mut game);
        let mut input = InputState::default();
        let dt = Duration::from_nanos(16_666_667);
        assert_eq!(drive(&mut runner, 2, dt, &mut input), (false, None));
        assert_eq!(drive(&mut runner, 1, dt, &mut input), (true, Some(true)));
    }

    #[test]
    fn max_frames_quits() {
        let mut game = Mover::default();
        let mut c = config();
        c.max_frames = Some(5);
        let mut runner = Runner::new(&c, &mut game);
        let mut input = InputState::default();
        let dt = Duration::from_millis(1);
        assert!(!drive(&mut runner, 4, dt, &mut input).0);
        assert!(drive(&mut runner, 1, dt, &mut input).0);
        assert_eq!(runner.frames(), 5);
        assert_eq!(runner.elapsed(), Duration::from_millis(5));
    }

    /// F1 and F2 reach the overlay, never the game; other keys pass.
    #[test]
    fn the_debug_keys_are_the_runtimes() {
        let mut game = Mover::default();
        let mut runner = Runner::new(&config(), &mut game);
        assert!(!runner.overlay().visible());
        let mut input = InputState::default();
        let dt = Duration::from_millis(20);
        input.key_event(Key::F1, true);
        input.key_event(Key::F2, true);
        input.key_event(Key::Space, true);
        drive(&mut runner, 1, dt, &mut input);
        assert!(runner.overlay().visible() && runner.overlay().frozen());
        // Held: not pressed again, so no second toggle.
        drive(&mut runner, 3, dt, &mut input);
        assert!(runner.overlay().visible());
        input.key_event(Key::F1, false);
        input.key_event(Key::F1, true);
        drive(&mut runner, 1, dt, &mut input);
        assert!(!runner.overlay().visible());
        drop(runner);
        assert!(!game.saw_debug_key, "the game saw a debug key");
        assert_eq!(game.presses, 1, "Space still reaches the game");
    }

    #[test]
    fn debug_keys_can_be_changed_or_turned_off() {
        let mut c = config();
        c.overlay = true;
        c.debug_keys = DebugKeys {
            overlay: Some(Key::F3),
            freeze: None,
            export: None,
            save_replay: None,
            replay: None,
            pause: None,
            step: None,
            rewind: None,
        };
        assert_eq!(c.debug_keys.help(), "F3 hide");
        assert_eq!(
            DebugKeys::default().help(),
            "F1 hide  F2 freeze  F12 trace  F5 save replay  F6 replay  F7 rewind  F9 pause  F10 step"
        );
        let mut game = Mover::default();
        let mut runner = Runner::new(&c, &mut game);
        assert!(runner.overlay().visible());
        let mut input = InputState::default();
        input.key_event(Key::F1, true);
        drive(&mut runner, 1, Duration::from_millis(20), &mut input);
        assert!(runner.overlay().visible(), "F1 is the game's now");
        input.key_event(Key::F3, true);
        drive(&mut runner, 1, Duration::from_millis(20), &mut input);
        assert!(!runner.overlay().visible());
        drop(runner);
        assert!(game.saw_debug_key, "F1 reached the game");
    }

    #[test]
    fn a_stall_runs_eight_ticks_and_drops_the_rest() {
        let mut game = Mover::default();
        let mut runner = Runner::new(&config(), &mut game);
        let mut input = InputState::default();
        drive(&mut runner, 1, Duration::from_secs(2), &mut input);
        assert_eq!((runner.clock().ticks(), runner.clock().dropped()), (8, 112));
    }

    /// Walks with W (and turns with the mouse), plus a random wobble from
    /// its seed: everything the ticks change is hashed.
    struct Walker {
        pos: f32,
        heading: f32,
        rng: kiln_math::Rng,
        jumps: u32,
        /// Adds a glitch at this tick, as a nondeterministic bug would.
        glitch_at: Option<u64>,
        quits: u32,
        /// Saves snapshots (D113).
        snapshots: bool,
        /// Snapshots loaded.
        loads: u32,
    }

    impl Walker {
        fn new() -> Walker {
            Walker {
                pos: 0.0,
                heading: 0.0,
                rng: kiln_math::Rng::new(0),
                jumps: 0,
                glitch_at: None,
                quits: 0,
                snapshots: false,
                loads: 0,
            }
        }
    }

    impl Game for Walker {
        fn setup_gpu(&mut self, _gpu: &Gpu, _formats: Formats) {}
        fn reset(&mut self, seed: u64) {
            self.pos = 0.0;
            self.heading = 0.0;
            self.jumps = 0;
            self.rng = kiln_math::Rng::new(seed);
        }
        fn update(&mut self, ctx: &mut UpdateCtx<'_>) {
            if ctx.input.is_down(Key::W) {
                self.pos += ctx.dt * (1.0 + self.rng.next_f32());
            }
            self.heading += ctx.input.motion.x * 0.01;
            if ctx.actions.was_pressed(JUMP) {
                self.jumps += 1;
            }
            if ctx.input.was_pressed(Key::Escape) {
                self.quits += 1;
                ctx.quit();
                ctx.capture_mouse(true);
            }
            if self.glitch_at == Some(ctx.tick) {
                self.pos += 1e-6;
            }
        }
        fn hash_state(&self, h: &mut StateHasher) {
            h.write_f32s(&[self.pos, self.heading]);
            h.write_u32(self.jumps);
            h.write_u64(self.rng.clone().next_u64());
        }
        fn save_snapshot(&self, s: &mut Snapshot) -> bool {
            if self.snapshots {
                s.save(&(self.pos, self.heading, self.jumps));
                s.save(&self.rng);
            }
            self.snapshots
        }
        fn load_snapshot(&mut self, s: &Snapshot) {
            let mut v = (0.0, 0.0, 0);
            s.load(&mut v);
            (self.pos, self.heading, self.jumps) = v;
            s.load(&mut self.rng);
            self.loads += 1;
        }
        fn render(&mut self, _ctx: &mut RenderCtx<'_>) {}
    }

    /// Frames of random length (2–40 ms) with random input: W, Space,
    /// Escape now and then, and mouse motion.
    fn random_frames(runner: &mut Runner<'_>, frames: u64, seed: u64) -> (bool, bool) {
        let mut rng = kiln_math::Rng::new(seed);
        let mut input = InputState::default();
        let (mut quit, mut capture) = (false, false);
        for i in 0..frames {
            if rng.chance(0.1) {
                input.key_event(Key::W, rng.chance(0.6));
            }
            if rng.chance(0.05) {
                input.key_event(Key::Space, true);
                input.key_event(Key::Space, false);
            }
            if rng.chance(0.02) {
                input.key_event(Key::Escape, true);
                input.key_event(Key::Escape, false);
            }
            input.add_motion(kiln_math::Vec2::new(rng.range_f32(-5.0, 5.0), 0.0));
            let dt = Duration::from_micros(2_000 + u64::from(rng.below(38_000)));
            let mut f = Frame::headless(&input, None, None, WindowState::new(640, 360), dt, i);
            runner.frame(&mut f);
            quit |= f.quit_requested();
            capture |= f.capture_requested().is_some();
            input.end_tick();
        }
        (quit, capture)
    }

    #[test]
    fn reset_comes_before_tick_0_with_the_seed() {
        let mut game = Mover::default();
        let mut c = config();
        c.seed = Some(42);
        let runner = Runner::new(&c, &mut game);
        assert_eq!((runner.seed(), runner.recording().header.seed), (42, 42));
        drop(runner);
        assert_eq!((game.resets, game.seed), (1, 42));
        // Without a seed, each run gets its own.
        let (mut a, mut b) = (Mover::default(), Mover::default());
        let ra = Runner::new(&config(), &mut a).seed();
        let rb = Runner::new(&config(), &mut b).seed();
        assert_ne!(ra, rb);
    }

    /// The Phase 8 idea: replaying the recorded input from a reset gives
    /// the same state at every tick, whatever the frame times; then the
    /// player takes over and recording carries on.
    #[test]
    fn a_replay_plays_out_the_same_then_the_player_takes_over() {
        let mut game = Walker::new();
        let mut c = config();
        c.seed = Some(7);
        let mut runner = Runner::new(&c, &mut game);
        random_frames(&mut runner, 400, 1);
        let rec = runner.recording().clone();
        assert!(rec.ticks() > 100);
        runner.play(rec.clone()).expect("plays");
        assert_eq!(runner.replay_progress(), Some((0, rec.ticks())));
        // Different frame times and different live input while it plays.
        let (quit, capture) = random_frames(&mut runner, 2_000, 99);
        assert!(runner.replay_progress().is_none(), "it ran to the end");
        let report = runner.last_replay().expect("a report");
        assert_eq!(
            report,
            ReplayReport {
                ticks: rec.ticks(),
                recorded: rec.ticks(),
                diverged: None,
                checked: true,
                finished: true,
            }
        );
        assert!(
            runner
                .recording()
                .hashes()
                .zip(rec.hashes())
                .all(|(a, b)| a == b),
            "the new recording repeats the old one"
        );
        assert!(runner.recording().ticks() > rec.ticks(), "and carries on");
        let _ = (quit, capture);
    }

    thread_local! {
        static GLITCH: std::cell::Cell<Option<u64>> = const { std::cell::Cell::new(None) };
    }

    /// A game whose tick 37 differs on replay: the replay names tick 37.
    #[test]
    fn a_divergence_names_its_tick() {
        struct Glitchy(Walker);
        impl Game for Glitchy {
            fn setup_gpu(&mut self, g: &Gpu, f: Formats) {
                self.0.setup_gpu(g, f);
            }
            fn reset(&mut self, seed: u64) {
                self.0.reset(seed);
                self.0.glitch_at = GLITCH.get();
            }
            fn update(&mut self, ctx: &mut UpdateCtx<'_>) {
                self.0.update(ctx);
            }
            fn hash_state(&self, h: &mut StateHasher) {
                self.0.hash_state(h);
            }
            fn render(&mut self, ctx: &mut RenderCtx<'_>) {
                self.0.render(ctx);
            }
        }
        let mut game = Glitchy(Walker::new());
        let mut runner = Runner::new(&config(), &mut game);
        random_frames(&mut runner, 300, 3);
        let rec = runner.recording().clone();
        GLITCH.set(Some(37));
        runner.play(rec).expect("plays");
        random_frames(&mut runner, 2_000, 4);
        let report = runner.last_replay().expect("a report");
        assert_eq!(report.diverged, Some(37));
        assert!(report.finished, "it plays on after diverging");
        GLITCH.set(None);
    }

    /// R5: a game that hashes nothing on some ticks (tick 0, a level
    /// change) is still checked on the others, and a divergence found
    /// before such a tick is still reported.
    #[test]
    fn ticks_that_hash_nothing_dont_stop_the_checking() {
        /// Hashes its position except on ticks 0 and 60..70; on replay,
        /// its tick 80 (or 40) is off by one.
        struct Patchy {
            inner: Mover,
            glitch_at: Option<u64>,
        }
        impl Game for Patchy {
            fn setup_gpu(&mut self, g: &Gpu, f: Formats) {
                self.inner.setup_gpu(g, f);
            }
            fn reset(&mut self, seed: u64) {
                self.inner.reset(seed);
            }
            fn update(&mut self, ctx: &mut UpdateCtx<'_>) {
                self.inner.update(ctx);
                if ctx.replaying && Some(ctx.tick) == self.glitch_at {
                    self.inner.pos += 1.0;
                }
            }
            fn hash_state(&self, h: &mut StateHasher) {
                let t = self.inner.updates - 1;
                if t != 0 && !(60..70).contains(&t) {
                    h.write_f32(self.inner.pos);
                }
            }
            fn render(&mut self, ctx: &mut RenderCtx<'_>) {
                self.inner.render(ctx);
            }
        }
        for (glitch, want) in [(None, None), (Some(80), Some(80)), (Some(40), Some(40))] {
            let mut game = Patchy {
                inner: Mover::default(),
                glitch_at: None,
            };
            let mut runner = Runner::new(&config(), &mut game);
            drive(
                &mut runner,
                100,
                Duration::from_millis(16),
                &mut InputState::default(),
            );
            let rec = runner.recording().clone();
            assert!(rec.ticks() > 90);
            drop(runner);
            game.glitch_at = glitch;
            let mut runner = Runner::new(&config(), &mut game);
            runner.play(rec).expect("plays");
            drive(
                &mut runner,
                200,
                Duration::from_millis(16),
                &mut InputState::default(),
            );
            let report = runner.last_replay().expect("a report");
            assert!(report.checked && report.finished, "{glitch:?}");
            assert_eq!(report.diverged, want, "{glitch:?}");
        }
    }

    /// A request the [`Arcade`] test game makes from `render`.
    #[derive(Clone, Copy, Debug)]
    enum Ask {
        Run,
        Pause(bool),
        ReplayFrom(u64),
    }

    /// The walker plus a request made from `render` when the test sets one
    /// (D137), and what `render` saw of replays.
    struct Arcade {
        walker: Walker,
        ask: std::rc::Rc<std::cell::Cell<Option<Ask>>>,
        replay_seen: Option<(u64, u64)>,
        resets: u32,
    }

    impl Game for Arcade {
        fn setup_gpu(&mut self, _gpu: &Gpu, _formats: Formats) {}
        fn reset(&mut self, seed: u64) {
            self.resets += 1;
            self.walker.reset(seed);
        }
        fn update(&mut self, ctx: &mut UpdateCtx<'_>) {
            self.walker.update(ctx);
            // No GPU here, so `render` never runs: the requests come from
            // a tick, the way a headless game's would.
            match self.ask.take() {
                Some(Ask::Run) => ctx.start_run(),
                Some(Ask::Pause(p)) => ctx.set_paused(p),
                Some(Ask::ReplayFrom(t)) => ctx.play_run_from(t),
                None => {}
            }
        }
        fn hash_state(&self, h: &mut StateHasher) {
            self.walker.hash_state(h);
        }
        fn save_snapshot(&self, s: &mut Snapshot) -> bool {
            self.walker.save_snapshot(s)
        }
        fn load_snapshot(&mut self, s: &Snapshot) {
            self.walker.load_snapshot(s);
        }
        fn render(&mut self, ctx: &mut RenderCtx<'_>) {
            self.replay_seen = ctx.replay;
        }
    }

    /// Frames of `ms` each with no input.
    fn idle(runner: &mut Runner<'_>, frames: u64, ms: u64) {
        let input = InputState::default();
        for i in 0..frames {
            let dt = Duration::from_millis(ms);
            let mut f = Frame::headless(&input, None, None, WindowState::new(64, 64), dt, i);
            runner.frame(&mut f);
        }
    }

    /// D137: a game starts a run (reset, recording from tick 0, the
    /// configured seed), pauses it, plays it back from a tick (from a
    /// snapshot, every tick checked, ending where the run was), and skips
    /// a replay to its end.
    #[test]
    fn the_game_starts_pauses_and_replays_runs() {
        let ask = std::rc::Rc::new(std::cell::Cell::new(None));
        let mut walker = Walker::new();
        walker.snapshots = true;
        let mut game = Arcade {
            walker,
            ask: ask.clone(),
            replay_seen: None,
            resets: 0,
        };
        let mut c = config();
        c.seed = Some(5);
        c.snapshot_every = 60;
        let mut runner = Runner::new(&c, &mut game);
        // Ticks before the run don't count.
        idle(&mut runner, 10, 20);
        assert!(runner.sim_tick() > 0);
        ask.set(Some(Ask::Run));
        idle(&mut runner, 1, 17);
        assert_eq!((runner.sim_tick(), runner.seed()), (0, 5));
        assert_eq!(runner.recording().ticks(), 0);
        random_frames(&mut runner, 600, 3);
        let ticks = runner.sim_tick();
        assert!(ticks > 600, "{ticks}");
        assert_eq!(runner.recording().ticks(), ticks);
        let run = runner.recording().clone();
        let end_hash = run.hash(ticks - 1);

        // Paused: frames go on, ticks don't.
        // (The frame that asks runs its own tick first.)
        ask.set(Some(Ask::Pause(true)));
        idle(&mut runner, 1, 17);
        let paused_at = runner.sim_tick();
        idle(&mut runner, 30, 17);
        assert!(runner.paused());
        assert_eq!(runner.sim_tick(), paused_at);
        assert_eq!(
            runner.overlay().status(),
            "",
            "the game's own pause has no banner"
        );
        // Resuming comes from `render` (no ticks run to ask from).
        runner.set_paused(false);
        assert!(!runner.paused());

        // The last 2 seconds again: from a snapshot (60-tick spacing), so
        // at most 59 ticks run at once, then the rest in real time. (The
        // asking frame runs its own ticks first: the run is a bit longer.)
        let from = runner.sim_tick() - 120;
        ask.set(Some(Ask::ReplayFrom(from)));
        idle(&mut runner, 1, 17);
        let ticks = runner.recording().ticks().max(runner.sim_tick());
        assert_eq!(runner.sim_tick(), from, "the seek ran to the tick");
        let (played, total) = runner.replay_progress().expect("replaying");
        assert_eq!(played, from);
        assert!(total > from + 120 && total <= from + 123, "{total}");
        idle(&mut runner, 30, 17);
        assert!(matches!(runner.replay_progress(), Some((p, t)) if p > from && t == total));
        idle(&mut runner, 200, 17);
        assert!(runner.replay_progress().is_none(), "it ended");
        let r = runner.last_replay().expect("a report");
        assert!(r.finished && r.checked && r.diverged.is_none(), "{r:?}");
        assert!(runner.recording().ticks() >= total);
        assert!(
            runner
                .recording()
                .hashes()
                .zip(run.hashes())
                .all(|(a, b)| a == b),
            "the replay repeated the run"
        );
        let _ = (ticks, end_hash);

        // From the start, skipped at once to the end.
        let ticks = runner.sim_tick();
        ask.set(Some(Ask::ReplayFrom(0)));
        idle(&mut runner, 1, 17);
        assert_eq!(runner.replay_progress().map(|p| p.0), Some(0));
        // A replay's ticks can't ask (they'd restart it): `render` does.
        runner.skip_replay();
        assert!(runner.replay_progress().is_none());
        assert!(
            runner
                .last_replay()
                .is_some_and(|r| r.finished && r.diverged.is_none())
        );
        assert!(runner.sim_tick() >= ticks);
        assert!(
            runner
                .recording()
                .hashes()
                .zip(run.hashes())
                .all(|(a, b)| a == b),
            "the run is still the run"
        );
        drop(runner);
        assert!(game.walker.loads >= 1, "the replay started from a snapshot");
        // Runner::new, the run, the replay from 0, and the skip: replaying
        // from 0 dropped the later snapshots, so the skip starts at 0 too.
        assert_eq!(game.resets, 4);
    }

    /// A game that hashes nothing can be replayed but not checked.
    #[test]
    fn a_game_that_hashes_nothing_is_not_checked() {
        let mut game = Mover::default();
        let mut runner = Runner::new(&config(), &mut game);
        random_frames(&mut runner, 50, 5);
        let rec = runner.recording().clone();
        runner.play(rec).expect("plays");
        random_frames(&mut runner, 500, 6);
        let report = runner.last_replay().expect("a report");
        assert!(!report.checked && report.diverged.is_none() && report.finished);
    }

    /// While replaying, the game's quit and capture requests don't reach
    /// the window: the recording, not the player, is driving.
    #[test]
    fn a_replay_ignores_quit_and_capture() {
        let mut game = Walker::new();
        let mut runner = Runner::new(&config(), &mut game);
        let (quit, capture) = random_frames(&mut runner, 400, 8);
        assert!(quit && capture, "the recording quit and captured");
        let rec = runner.recording().clone();
        runner.play(rec.clone()).expect("plays");
        // Short frames, no Escape from the player: only the replay's.
        let mut input = InputState::default();
        let dt = Duration::from_millis(5);
        let mut asked = false;
        while runner.replay_progress().is_some() {
            let mut f = Frame::headless(&input, None, None, WindowState::new(640, 360), dt, 0);
            runner.frame(&mut f);
            asked |= f.quit_requested() || f.capture_requested().is_some();
            input.end_tick();
        }
        assert!(!asked);
        drop(runner);
        assert!(game.quits >= 2, "the game did ask, in the replay too");
    }

    #[test]
    fn a_recording_from_another_tick_rate_is_refused() {
        let mut game = Walker::new();
        let mut c = config();
        c.ticks_per_second = 30;
        let mut runner = Runner::new(&c, &mut game);
        random_frames(&mut runner, 20, 1);
        let rec = runner.recording().clone();
        let mut other = Mover::default();
        let mut runner = Runner::new(&config(), &mut other);
        assert!(runner.play(rec).is_err());
        assert!(runner.replay_progress().is_none());
    }

    /// F9 stops the ticks (and `alpha`); F10 runs exactly one, with the
    /// held keys. A key pressed while paused reaches the next tick once,
    /// as a raw press and as its action's press (D90, R25).
    #[test]
    fn pause_and_step() {
        let mut game = Mover::default();
        let mut runner = Runner::new(&config(), &mut game);
        let mut input = InputState::default();
        let dt = Duration::from_millis(7);
        drive(&mut runner, 10, dt, &mut input);
        input.key_event(Key::F9, true);
        drive(&mut runner, 1, dt, &mut input);
        assert!(runner.paused());
        let (ticks, alpha) = (runner.clock().ticks(), runner.clock().alpha());
        input.key_event(Key::Space, true);
        drive(&mut runner, 30, dt, &mut input);
        assert_eq!(runner.clock().ticks(), ticks, "no ticks while paused");
        assert_eq!(runner.clock().alpha(), alpha, "the picture holds still");
        assert_eq!(runner.overlay().status(), format!("PAUSED at tick {ticks}"));
        input.key_event(Key::F10, true);
        drive(&mut runner, 1, dt, &mut input);
        assert_eq!(runner.clock().ticks(), ticks + 1, "F10: one tick");

        input.key_event(Key::F10, false);
        drive(&mut runner, 10, dt, &mut input);
        assert_eq!(runner.clock().ticks(), ticks + 1, "held F10: still one");
        input.key_event(Key::F9, false);
        input.key_event(Key::F9, true);
        drive(&mut runner, 10, dt, &mut input);
        assert!(!runner.paused() && runner.clock().ticks() > ticks + 1);
        assert_eq!(runner.overlay().status(), "");
        // R20: the paused frames' time isn't owed ticks; the step is
        // counted apart. 7 ms × 60/s: 0.42 of a tick a frame.
        let clock = runner.clock();
        let owed = (runner.elapsed() - runner.paused_time()).as_nanos() * 60 / 1_000_000_000;
        assert_eq!(runner.paused_time(), dt * 42, "F9's frame up to F9 again");
        assert_eq!(clock.stepped(), 1);
        assert_eq!(
            u128::from(clock.ticks() - clock.stepped() + clock.dropped()),
            owed
        );
        let recorded = runner.recording().ticks();
        assert_eq!(recorded, runner.clock().ticks(), "every tick recorded");
        drop(runner);
        assert_eq!((game.presses, game.jumps), (1, 1), "exactly once");
        assert!(!game.saw_debug_key);
    }

    /// R25: a key tapped while paused (pressed and released, never seen by
    /// a tick) reaches the stepped tick once, raw and as its action; the
    /// mouse motion made while paused doesn't.
    #[test]
    fn a_tap_while_paused_reaches_the_stepped_tick() {
        let mut game = Mover::default();
        let mut runner = Runner::new(&config(), &mut game);
        let mut input = InputState::default();
        let dt = Duration::from_millis(7);
        input.key_event(Key::F9, true);
        drive(&mut runner, 1, dt, &mut input);
        input.key_event(Key::F9, false);
        input.key_event(Key::Space, true);
        input.add_motion(Vec2::new(50.0, 0.0));
        drive(&mut runner, 3, dt, &mut input);
        input.key_event(Key::Space, false);
        drive(&mut runner, 3, dt, &mut input);
        let ticks = runner.clock().ticks();
        input.key_event(Key::F10, true);
        drive(&mut runner, 1, dt, &mut input);
        assert_eq!(runner.clock().ticks(), ticks + 1);
        let rec = runner.recording().clone();
        drop(runner);
        assert_eq!((game.presses, game.jumps), (1, 1));
        let mut cursor = ReplayCursor::new();
        let mut last = None;
        while let Some(t) = cursor.next(&rec) {
            last = Some(t);
        }
        let last = last.expect("ticks were recorded");
        assert!(last.input.was_pressed(Key::Space) && last.input.was_released(Key::Space));
        assert_eq!(last.input.motion, Vec2::ZERO, "paused motion is dropped");
    }

    /// Ticks get the job pool and the frame arena (D68, D70): a frame's
    /// first tick finds the arena empty, its later ticks see what the
    /// earlier ones put there.
    #[test]
    fn the_game_gets_the_pool_and_the_frame_arena() {
        struct Crowd {
            hp: Vec<f32>,
            /// The arena's use as each tick starts.
            seen: Vec<usize>,
        }
        impl Game for Crowd {
            fn setup_gpu(&mut self, _gpu: &Gpu, _formats: Formats) {}
            fn reset(&mut self, _seed: u64) {
                self.hp.fill(100.0);
            }
            fn update(&mut self, ctx: &mut UpdateCtx<'_>) {
                ctx.jobs.for_each(&mut self.hp, |h| *h -= 1.0);
                self.seen.push(ctx.arena.used());
                let near = ctx.arena.alloc_slice_fill(1000, 0u32);
                near[999] = 7;
            }
            fn render(&mut self, _ctx: &mut RenderCtx<'_>) {}
        }
        let mut game = Crowd {
            hp: vec![0.0; 50_000],
            seen: Vec::new(),
        };
        let mut c = config();
        c.jobs.workers = Some(3);
        let mut runner = Runner::new(&c, &mut game);
        assert_eq!(runner.jobs().threads(), 4);
        let mut input = InputState::default();
        let mut per_frame = Vec::new();
        // Frames of 0 to 3 ticks.
        for (i, ms) in [17u64, 34, 50, 5, 17].into_iter().enumerate() {
            let before = runner.clock().ticks();
            let dt = Duration::from_millis(ms);
            let mut f = Frame::headless(&input, None, None, WindowState::new(64, 64), dt, i as u64);
            runner.frame(&mut f);
            input.end_tick();
            per_frame.push(runner.clock().ticks() - before);
        }
        assert!(
            per_frame.contains(&0) && per_frame.contains(&3),
            "{per_frame:?}"
        );
        let ticks = runner.clock().ticks();
        assert!(runner.jobs().stats().jobs >= ticks, "a job per tick");
        drop(runner);
        let want: Vec<usize> = per_frame
            .iter()
            .flat_map(|&n| (0..n as usize).map(|k| 4000 * k))
            .collect();
        assert_eq!(game.seen, want);
        #[allow(clippy::cast_precision_loss, reason = "a few ticks")]
        let hp = 100.0 - ticks as f32;
        assert!(game.hp.iter().all(|&h| h == hp));
    }

    /// F6 replays in the session (the status line says so) and F6 again
    /// stops; F5 writes a file that reads back as the recording.
    #[test]
    fn f5_saves_and_f6_replays() {
        let mut game = Walker::new();
        let mut runner = Runner::new(&config(), &mut game);
        let dir = std::env::temp_dir().join(format!("kiln-f5-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("temp dir");
        runner.overlay_mut().set_export_dir(&dir);
        random_frames(&mut runner, 100, 2);
        let recorded = runner.recording().ticks();
        let mut input = InputState::default();
        let dt = Duration::from_millis(10);
        input.key_event(Key::F5, true);
        drive(&mut runner, 1, dt, &mut input);
        input.key_event(Key::F5, false);
        let mut written = None;
        for _ in 0..500 {
            drive(&mut runner, 1, dt, &mut input);
            if let Some(p) = runner.overlay().last_export() {
                written = Some(p.to_owned());
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        let path = written.expect("F5 wrote a file");
        assert!(path.extension().is_some_and(|e| e == "replay"));
        let back = Recording::read(&std::fs::read(&path).expect("reads")).expect("parses");
        // F5 was pressed after `recorded` ticks, in a frame that ran one.
        assert!(back.ticks() >= recorded && back.ticks() <= recorded + 1);
        assert!(
            back.hashes()
                .eq(runner.recording().hashes().take(back.hashes().count()))
        );
        let _ = std::fs::remove_dir_all(&dir);

        input.key_event(Key::F6, true);
        drive(&mut runner, 1, dt, &mut input);
        assert!(runner.replay_progress().is_some());
        assert!(runner.overlay().status().starts_with("REPLAY tick "));
        input.key_event(Key::F6, false);
        input.key_event(Key::F6, true);
        drive(&mut runner, 1, dt, &mut input);
        assert!(runner.replay_progress().is_none());
        assert!(!runner.last_replay().expect("a report").finished);
    }

    /// D113: seeking restores the nearest snapshot at or before the tick,
    /// runs the ticks between, and replays on from there: every tick's
    /// hash matches the first run's, and the new recording repeats it.
    /// Without snapshots it starts from tick 0, with the same result.
    #[test]
    fn seeking_replays_from_the_nearest_snapshot() {
        for snapshots in [true, false] {
            let mut game = Walker::new();
            game.snapshots = snapshots;
            let mut c = config();
            c.seed = Some(3);
            c.snapshot_every = 30;
            c.snapshots = 4;
            let mut runner = Runner::new(&c, &mut game);
            random_frames(&mut runner, 1_000, 5);
            let first = runner.recording().clone();
            let end = first.ticks();
            assert!(end > 300, "{end} ticks");
            let kept: Vec<u64> = runner.snapshot_ticks().collect();
            let last = end / 30 * 30;
            if snapshots {
                assert_eq!(kept, [last - 90, last - 60, last - 30, last]);
            } else {
                assert!(kept.is_empty());
            }

            // Between two snapshots: from the earlier one.
            let to = last - 45;
            let from = runner.seek(to);
            assert_eq!(from, if snapshots { last - 60 } else { 0 });
            assert_eq!(runner.sim_tick(), to);
            assert_eq!(runner.recording().ticks(), to);
            assert!(
                runner
                    .recording()
                    .hashes()
                    .eq(first.hashes().take(to as usize))
            );
            assert_eq!(runner.replay_progress(), Some((to, end)));
            let later: Vec<u64> = runner.snapshot_ticks().collect();
            if snapshots {
                assert_eq!(later, [last - 90, last - 60], "the rest were after");
            }
            // Forward, within the replay.
            assert_eq!(runner.seek(to + 20), if snapshots { last - 60 } else { 0 });
            assert_eq!(runner.sim_tick(), to + 20);
            // Older than the oldest kept: from tick 0.
            assert_eq!(runner.seek(10), 0);
            assert_eq!(runner.sim_tick(), 10);
            // Plays to the end, every tick checked; the player takes over.
            random_frames(&mut runner, 3_000, 77);
            let report = runner.last_replay().expect("a report");
            assert_eq!((report.diverged, report.finished), (None, true));
            assert!(
                runner
                    .recording()
                    .hashes()
                    .take(end as usize)
                    .eq(first.hashes())
            );
            assert!(runner.recording().ticks() > end);
            drop(runner);
            assert_eq!(game.loads, if snapshots { 2 } else { 0 });
        }
    }

    /// F7 goes back 5 seconds and replays; a snapshot loaded that forgets
    /// part of the state shows as a divergence.
    #[test]
    fn f7_rewinds_and_bad_snapshots_diverge() {
        let mut game = Walker::new();
        game.snapshots = true;
        let mut c = config();
        c.snapshot_every = 60;
        let mut runner = Runner::new(&c, &mut game);
        random_frames(&mut runner, 1_200, 8);
        let now = runner.sim_tick();
        let mut input = InputState::default();
        input.key_event(Key::F7, true);
        // A frame too short to run a tick.
        drive(&mut runner, 1, Duration::from_micros(10), &mut input);
        assert_eq!(runner.sim_tick(), now - 300);
        assert!(runner.overlay().status().starts_with("REPLAY tick "));
        input.key_event(Key::F7, false);
        random_frames(&mut runner, 1_000, 9);
        let report = runner.last_replay().expect("a report");
        assert_eq!((report.diverged, report.finished), (None, true));
        drop(runner);

        // A game that forgets its random sequence in snapshots.
        struct Forgetful(Walker);
        impl Game for Forgetful {
            fn setup_gpu(&mut self, _: &Gpu, _: Formats) {}
            fn reset(&mut self, seed: u64) {
                self.0.reset(seed);
            }
            fn update(&mut self, ctx: &mut UpdateCtx<'_>) {
                self.0.update(ctx);
            }
            fn hash_state(&self, h: &mut StateHasher) {
                self.0.hash_state(h);
            }
            fn save_snapshot(&self, s: &mut Snapshot) -> bool {
                s.save(&(self.0.pos, self.0.heading, self.0.jumps));
                true
            }
            fn load_snapshot(&mut self, s: &Snapshot) {
                let mut v = (0.0, 0.0, 0);
                s.load(&mut v);
                (self.0.pos, self.0.heading, self.0.jumps) = v;
            }
            fn render(&mut self, _: &mut RenderCtx<'_>) {}
        }
        let mut game = Forgetful(Walker::new());
        let mut runner = Runner::new(&c, &mut game);
        random_frames(&mut runner, 1_200, 8);
        let to = runner.sim_tick() - 100;
        let from = runner.seek(to);
        assert!(from > 0);
        random_frames(&mut runner, 1_000, 9);
        let report = runner.last_replay().expect("a report");
        assert_eq!(
            report.diverged,
            Some(from),
            "the first tick after the snapshot"
        );
    }

    /// D130: each tick's sounds carry the tick's own time, one tick
    /// apart within a frame; a step while paused plays at once; a seek's
    /// catch-up ticks are silent; sounds loaded before tick 0 play on it.
    #[test]
    fn ticks_stamp_their_sounds_with_their_own_time() {
        use kiln_audio::{Play, SoundData};
        struct Drummer {
            sounds: Sounds,
            click: kiln_core::Handle<kiln_audio::Sound>,
            /// Per tick: (tick, time stamped, played).
            times: Vec<(u64, Option<u64>, bool)>,
        }
        impl Game for Drummer {
            fn setup_gpu(&mut self, _gpu: &Gpu, _formats: Formats) {}
            fn reset(&mut self, _seed: u64) {}
            fn update(&mut self, ctx: &mut UpdateCtx<'_>) {
                let v = ctx.audio.play(self.click, Play::default());
                self.times.push((ctx.tick, ctx.audio.time(), !v.is_none()));
            }
            fn render(&mut self, ctx: &mut RenderCtx<'_>) {
                assert_eq!(ctx.audio.time(), None, "render plays at once");
            }
            fn hash_state(&self, h: &mut StateHasher) {
                h.write_u64(self.times.len() as u64);
            }
            fn sounds(&mut self) -> Option<&mut Sounds> {
                Some(&mut self.sounds)
            }
        }
        let mut sounds = Sounds::new();
        let click = sounds.add(SoundData::pcm(1, vec![1_000; 48]));
        let mut game = Drummer {
            sounds,
            click,
            times: Vec::new(),
        };
        let mut c = config();
        c.audio.device = false;
        c.snapshot_every = 0;
        let mut runner = Runner::new(&c, &mut game);
        let mut input = InputState::default();
        // 50 ms frames: three ticks each.
        for i in 0..20 {
            let mut f = Frame::headless(
                &input,
                None,
                None,
                WindowState::new(640, 360),
                Duration::from_millis(50),
                i,
            );
            runner.frame(&mut f);
            input.end_tick();
        }
        assert_eq!(
            runner.audio().stats().silent_plays,
            0,
            "the click was loaded before tick 0"
        );
        let length = 1e9 / 60.0 / kiln_trace::ns_per_tick();
        drop(runner);
        let times = std::mem::take(&mut game.times);
        assert!(times.len() >= 57, "{} ticks", times.len());
        assert!(times.iter().all(|t| t.1.is_some() && t.2));
        // 50 ms is exactly three ticks: each frame runs three. (Across
        // frames nothing holds here: these frames run microseconds apart
        // while each says 50 ms passed.)
        for (i, w) in times.windows(2).enumerate() {
            if i % 3 != 2 {
                let gap = (w[1].1.unwrap() - w[0].1.unwrap()) as f64;
                assert!(
                    (gap - length).abs() <= 2.0,
                    "one tick apart: {gap} vs {length}"
                );
            }
        }
        // Paused, F10 plays at once; a seek's ticks are silent.
        let mut runner = Runner::new(&c, &mut game);
        drive(&mut runner, 10, Duration::from_millis(50), &mut input);
        runner.set_paused(true);
        input.key_event(Key::F10, true);
        drive(&mut runner, 1, Duration::from_millis(50), &mut input);
        let tick = runner.sim_tick();
        runner.seek(tick - 10);
        drop(runner);
        let n = game.times.len();
        assert_eq!(
            game.times[n - 10..].iter().filter(|t| t.2).count(),
            0,
            "the seek's ticks are muted"
        );
        assert_eq!(game.times[n - 11].1, None, "the step plays at once");
    }
}
