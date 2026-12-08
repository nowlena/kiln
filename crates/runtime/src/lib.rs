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
//!
//! ## One frame
//! ```text
//! fold the frame's input into the ticks' input
//! clock.advance(frame time)  → n ticks (0 to 8)
//! n times:  actions.evaluate → game.update(ctx) → input.end_tick()   zone "update"
//! if there is a target:      game.render(ctx), with alpha            zone "render"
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
//! The runtime owns the input state, the action state and the clock; the
//! game owns itself. They are lent out as `&` / `&mut` inside the context
//! structs for one call. No `Rc<RefCell<_>>`, no globals except the tracer
//! and the allocator.
//!
//! ## Still to come
//! - Phase 7: the debug overlay. Phase 8: F-key debug controls (record,
//!   replay, pause, step) and input recording.

mod clock;

pub use clock::FixedClock;

use kiln_alloc::ScopedStats;
use kiln_input::{ActionMap, ActionState, InputState};
use kiln_platform::{Frame, FrameHandler, PlatformError, WindowConfig, WindowState};
use kiln_render::{Gpu, PresentMode, Target, TargetFormat};
use kiln_trace::{counter, zone};
use std::time::Duration;

/// A game, as the engine sees it. The engine owns the loop and calls these;
/// the game never calls the engine's loop itself (as a web page's handlers
/// are called by the browser).
///
/// ```no_run
/// use kiln_runtime::{Config, Game, RenderCtx, UpdateCtx};
/// use kiln_render::{Gpu, TargetFormat};
///
/// struct Counter {
///     ticks: u64,
/// }
///
/// impl Game for Counter {
///     fn setup_gpu(&mut self, _gpu: &Gpu, _format: TargetFormat) {}
///     fn update(&mut self, ctx: &mut UpdateCtx<'_>) {
///         self.ticks += 1;
///         if self.ticks == 600 {
///             ctx.quit(); // after ten seconds
///         }
///     }
///     fn render(&mut self, _ctx: &mut RenderCtx<'_>) {}
/// }
///
/// kiln_runtime::run(Config::default(), &mut Counter { ticks: 0 })?;
/// # Ok::<(), kiln_platform::PlatformError>(())
/// ```
pub trait Game {
    /// Creates the game's GPU objects (renderers, pipelines, buffers).
    /// Called once the GPU is ready, and **again** after the GPU was lost
    /// and rebuilt (D46): replace everything made from an older [`Gpu`].
    fn setup_gpu(&mut self, gpu: &Gpu, format: TargetFormat);

    /// One simulation tick of exactly [`UpdateCtx::dt`] seconds. Runs 60
    /// times a second whatever the frame rate (0, 1 or several times a
    /// frame), so the same input gives the same result on every machine.
    fn update(&mut self, ctx: &mut UpdateCtx<'_>);

    /// Draws one frame into [`RenderCtx::target`], blending the last two
    /// ticks by [`RenderCtx::alpha`]. Not called while minimized.
    fn render(&mut self, ctx: &mut RenderCtx<'_>);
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
}

impl Default for Config {
    fn default() -> Config {
        Config {
            window: WindowConfig::default(),
            ticks_per_second: 60,
            max_ticks_per_frame: 8,
            actions: ActionMap::new(),
            max_frames: None,
        }
    }
}

impl Config {
    /// Applies the environment variables every kiln program understands:
    /// - `KILN_FRAMES=n`: close after `n` frames;
    /// - `KILN_UNCAPPED=1`: no vsync, as many frames as the GPU can draw;
    /// - `KILN_MAX_FPS=n`: at most `n` frames a second.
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
        self
    }
}

/// What the game asked the engine to do.
#[derive(Clone, Copy, Debug, Default)]
struct Requests {
    quit: bool,
    capture: Option<bool>,
}

/// What one tick gets.
#[derive(Debug)]
pub struct UpdateCtx<'a> {
    /// The keyboard and mouse since the last tick.
    pub input: &'a InputState,
    /// This tick's actions, from [`Config::actions`].
    pub actions: &'a ActionState,
    /// The tick's length in seconds: always `1 / ticks_per_second`.
    pub dt: f32,
    /// Ticks run before this one, from 0.
    pub tick: u64,
    /// The window: size, focus, minimized, mouse capture.
    pub window: WindowState,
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
}

/// What one frame's drawing gets.
#[derive(Debug)]
pub struct RenderCtx<'a> {
    /// The GPU.
    pub gpu: &'a Gpu,
    /// Where to draw: the window's buffer, in physical pixels.
    pub target: Target<'a>,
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
    requests: &'a mut Requests,
}

impl RenderCtx<'_> {
    /// Closes the game after this frame.
    pub fn quit(&mut self) {
        self.requests.quit = true;
    }

    /// Captures the mouse (`true`) or frees it (D47).
    pub fn capture_mouse(&mut self, capture: bool) {
        self.requests.capture = Some(capture);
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
        Runner {
            game,
            clock: FixedClock::new(config.ticks_per_second, config.max_ticks_per_frame),
            input: InputState::default(),
            map: config.actions.clone(),
            actions: ActionState::default(),
            max_frames: config.max_frames,
            frames: 0,
            elapsed: Duration::ZERO,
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
}

impl FrameHandler for Runner<'_> {
    fn start(&mut self, gpu: &Gpu, format: TargetFormat) {
        zone!("runtime::setup_gpu");
        self.game.setup_gpu(gpu, format);
    }

    fn frame(&mut self, frame: &mut Frame<'_>) {
        let mut requests = Requests::default();
        self.input.accumulate(frame.input);
        self.elapsed += frame.dt;
        let n = self.clock.advance(frame.dt);
        let dt = self.clock.dt();
        let first = self.clock.ticks() - u64::from(n);
        for i in 0..n {
            zone!("update");
            self.map.evaluate(&self.input, &mut self.actions);
            let mut ctx = UpdateCtx {
                input: &self.input,
                actions: &self.actions,
                dt,
                tick: first + u64::from(i),
                window: frame.window,
                requests: &mut requests,
            };
            self.game.update(&mut ctx);
            self.input.end_tick();
        }
        counter!("ticks this frame", n);
        counter!("ticks dropped", self.clock.dropped());
        if let (Some(gpu), Some(target)) = (frame.gpu, frame.target) {
            zone!("render");
            let mut ctx = RenderCtx {
                gpu,
                target,
                alpha: self.clock.alpha(),
                dt: frame.dt.as_secs_f32(),
                input: frame.input,
                window: frame.window,
                frame: frame.index,
                ticks: n,
                total_ticks: (self.clock.ticks(), self.clock.dropped()),
                allocs: frame.allocs,
                requests: &mut requests,
            };
            self.game.render(&mut ctx);
        }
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
    /// Real time from the first frame to the last.
    pub elapsed: Duration,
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
        elapsed: runner.elapsed,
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
    }

    const JUMP: Action = Action(0);

    impl Game for Mover {
        fn setup_gpu(&mut self, _gpu: &Gpu, _format: TargetFormat) {
            self.setups += 1;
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
        }
        fn render(&mut self, _ctx: &mut RenderCtx<'_>) {}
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

    #[test]
    fn a_stall_runs_eight_ticks_and_drops_the_rest() {
        let mut game = Mover::default();
        let mut runner = Runner::new(&config(), &mut game);
        let mut input = InputState::default();
        drive(&mut runner, 1, Duration::from_secs(2), &mut input);
        assert_eq!((runner.clock().ticks(), runner.clock().dropped()), (8, 112));
    }
}
