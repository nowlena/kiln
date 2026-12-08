//! # kiln-platform (Phase 4, the window and the OS)
//!
//! The only crate allowed to touch operating-system and windowing APIs. It
//! uses `winit` to open a window and receive keyboard and resize events
//! (docs/DECISIONS.md D24, D27).
//!
//! ## What is here
//! - [`run`]: opens the window and the GPU, then runs the frame loop until
//!   the window closes (or Escape, or [`Frame::quit`]).
//! - [`FrameHandler`]: what the loop calls. winit owns the main loop (as a
//!   browser owns the event loop and calls your listeners), so the platform
//!   calls the runtime, not the other way round.
//! - Key events translated into [`kiln_input`]'s [`Key`]s.
//! - [`AllocCounters`]: per-frame allocation counts, by scope, as trace
//!   counters.
//!
//! ## The frame order (D25)
//! ```text
//! (a screen buffer was acquired at the end of the previous frame)
//! winit delivers OS events  → InputState
//! handler.frame(...)        the game updates and draws into the buffer
//! present                   zone "platform::present"
//! acquire the next buffer   zone "platform::acquire": the vsync wait is HERE,
//!                           between frames, so the next frame's input is fresh
//! allocation counters, trace::end_frame()
//! ```
//!
//! ## Rules for this crate
//! - It doesn't know how to draw: it asks `kiln-render` to acquire and
//!   present.
//! - No winit type appears in the public API, so games never compile
//!   against winit (D28).
//! - winit's own allocations (between kiln's callbacks) are counted in
//!   `kiln_alloc::Scope::Platform`, apart from kiln's (D22, D34).

use kiln_alloc::{Scope, ScopedStats};
use kiln_input::{InputState, Key};
use kiln_render::{
    Acquired, Gpu, GpuInfo, PresentMode, RenderError, Surface, SurfaceSettings, Target,
    TargetFormat,
};
use kiln_trace::{counter, zone};
use std::fmt;
use std::sync::Arc;
use std::time::{Duration, Instant};
use winit::application::ApplicationHandler;
use winit::dpi::PhysicalSize;
use winit::event::{ElementState, StartCause, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop};
use winit::keyboard::{KeyCode, PhysicalKey};
use winit::window::{Window, WindowId};

/// The window to open.
#[derive(Clone, Debug)]
pub struct WindowConfig {
    /// The title bar text.
    pub title: String,
    /// Inner width in physical pixels.
    pub width: u32,
    /// Inner height in physical pixels.
    pub height: u32,
    /// Vsync or uncapped, and the frame latency.
    pub surface: SurfaceSettings,
    /// Close the window when Escape is pressed. On by default.
    pub quit_on_escape: bool,
}

impl Default for WindowConfig {
    fn default() -> WindowConfig {
        WindowConfig {
            title: "kiln".into(),
            width: 1280,
            height: 720,
            surface: SurfaceSettings::default(),
            quit_on_escape: true,
        }
    }
}

/// What the frame loop calls. The runtime implements it (Phase 6); for now,
/// the sandbox does.
pub trait FrameHandler {
    /// Called once, when the window and GPU exist: create pipelines here.
    fn start(&mut self, gpu: &Gpu, format: TargetFormat);

    /// One frame: read input, update, draw into `frame.target`. Presenting
    /// and acquiring the next buffer happen after this returns.
    fn frame(&mut self, frame: &mut Frame<'_>);
}

/// Everything one frame gets. Borrowed for the length of the call.
#[derive(Debug)]
pub struct Frame<'a> {
    /// The keyboard.
    pub input: &'a InputState,
    /// The GPU.
    pub gpu: &'a Gpu,
    /// The screen buffer to draw into. `None` if none could be acquired
    /// (the window is hidden or the GPU timed out): update, but skip drawing.
    pub target: Option<Target<'a>>,
    /// The window's DPI scale: 1.0 at 100%, 1.5 at 150% (Windows display
    /// settings). Targets are in physical pixels; multiply sizes by this to
    /// keep text and UI the same physical size on every screen (D37).
    pub scale_factor: f32,
    /// Seconds since the previous frame started.
    pub dt: f32,
    /// Frame number, from 0.
    pub index: u64,
    /// What the previous frame allocated, by scope.
    pub allocs: ScopedStats,
    quit: bool,
}

impl Frame<'_> {
    /// Asks the loop to close the window after this frame.
    pub fn quit(&mut self) {
        self.quit = true;
    }
}

/// Why the window couldn't be opened.
#[derive(Debug)]
pub enum PlatformError {
    /// The OS's event loop couldn't start (no display, for example).
    EventLoop(String),
    /// The window couldn't be created.
    Window(String),
    /// The GPU couldn't be set up for the window.
    Render(RenderError),
}

impl fmt::Display for PlatformError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            PlatformError::EventLoop(e) => write!(f, "couldn't start the event loop: {e}"),
            PlatformError::Window(e) => write!(f, "couldn't open a window: {e}"),
            PlatformError::Render(e) => e.fmt(f),
        }
    }
}

impl std::error::Error for PlatformError {}

impl From<RenderError> for PlatformError {
    fn from(e: RenderError) -> PlatformError {
        PlatformError::Render(e)
    }
}

/// What [`run`] ended up using, for the program to report.
#[derive(Clone, Debug)]
pub struct RunInfo {
    /// The GPU.
    pub gpu: GpuInfo,
    /// The screen buffers' format, e.g. "Bgra8UnormSrgb".
    pub format: String,
    /// The pacing in use, e.g. "Fifo (vsync)".
    pub present_mode: &'static str,
    /// Frames run.
    pub frames: u64,
}

/// Opens a window and runs the frame loop until it closes. Returns once the
/// window is gone; `handler` keeps whatever it collected.
///
/// Must be called on the main thread (macOS and some Linux setups insist).
///
/// # Errors
/// If the window or the GPU can't be set up.
pub fn run(config: WindowConfig, handler: &mut dyn FrameHandler) -> Result<RunInfo, PlatformError> {
    // Everything winit does from here on counts as "platform", except inside
    // kiln's callbacks, which switch back to kiln's scope.
    let _platform = kiln_alloc::enter(Scope::Platform);
    let event_loop = EventLoop::new().map_err(|e| PlatformError::EventLoop(e.to_string()))?;
    event_loop.set_control_flow(ControlFlow::Poll);
    let mut app = App {
        config,
        handler,
        state: None,
        error: None,
        input: InputState::default(),
        counters: AllocCounters::new(),
        last_allocs: ScopedStats::default(),
        frame_index: 0,
        last_frame: None,
        paused: false,
        refresh: DEFAULT_REFRESH,
        unpaced_streak: 0,
    };
    event_loop
        .run_app(&mut app)
        .map_err(|e| PlatformError::EventLoop(e.to_string()))?;
    if let Some(e) = app.error {
        return Err(e);
    }
    let run = app
        .state
        .as_ref()
        .ok_or_else(|| PlatformError::Window("the OS never opened the window".into()))?;
    Ok(RunInfo {
        gpu: run.gpu.info().clone(),
        format: run.surface.format_name(),
        present_mode: run.surface.present_mode_name(),
        frames: app.frame_index,
    })
}

/// The window and GPU, once created.
struct Running {
    window: Arc<Window>,
    gpu: Gpu,
    surface: Surface,
}

struct App<'h> {
    config: WindowConfig,
    handler: &'h mut dyn FrameHandler,
    state: Option<Running>,
    error: Option<PlatformError>,
    input: InputState,
    counters: AllocCounters,
    last_allocs: ScopedStats,
    frame_index: u64,
    last_frame: Option<Instant>,
    /// No buffer could be acquired: wait instead of spinning.
    paused: bool,
    /// One refresh of the monitor the window is on.
    refresh: Duration,
    /// Frames in a row that vsync didn't pace (see [`pace`]).
    unpaced_streak: u32,
}

/// How often to retry while paused (minimized or hidden).
const PAUSED_RETRY: Duration = Duration::from_millis(16);
/// Assumed when the OS doesn't say how fast the monitor refreshes.
const DEFAULT_REFRESH: Duration = Duration::from_micros(16_667);
/// Frames in a row vsync must fail to pace before the fallback limiter
/// steps in.
const UNPACED_FRAMES: u32 = 3;

/// The fallback frame limiter's decision (D35). With vsync on, acquiring
/// the next buffer normally waits for the screen, so a frame lasts a whole
/// refresh. But when nothing is shown (the display is asleep, the window is
/// hidden on some systems, a remote desktop) the driver may stop waiting,
/// and the loop would run at thousands of frames per second for nothing.
///
/// Given how long this frame took up to now (`elapsed`, measured after the
/// acquire) and the streak of unpaced frames so far, returns the new streak
/// and how long to sleep. A frame shorter than half a refresh counts as
/// unpaced; after [`UNPACED_FRAMES`] in a row, the loop sleeps out the rest
/// of the refresh. The first frame vsync paces again ends the streak.
fn pace(elapsed: Duration, refresh: Duration, streak: u32) -> (u32, Option<Duration>) {
    if elapsed >= refresh / 2 {
        return (0, None);
    }
    let streak = streak.saturating_add(1);
    if streak >= UNPACED_FRAMES {
        (streak, Some(refresh - elapsed))
    } else {
        (streak, None)
    }
}

/// One refresh of the monitor `window` is on.
fn refresh_of(window: &Window) -> Duration {
    let _p = kiln_alloc::enter(Scope::Platform);
    window
        .current_monitor()
        .and_then(|m| m.refresh_rate_millihertz())
        .filter(|&mhz| mhz >= 1_000)
        .map_or(DEFAULT_REFRESH, |mhz| {
            Duration::from_nanos(1_000_000_000_000 / u64::from(mhz))
        })
}

impl App<'_> {
    fn open(&mut self, event_loop: &ActiveEventLoop) -> Result<(), PlatformError> {
        let attributes = Window::default_attributes()
            .with_title(self.config.title.clone())
            .with_inner_size(PhysicalSize::new(self.config.width, self.config.height));
        let window = {
            let _p = kiln_alloc::enter(Scope::Platform);
            Arc::new(
                event_loop
                    .create_window(attributes)
                    .map_err(|e| PlatformError::Window(e.to_string()))?,
            )
        };
        let size = window.inner_size();
        self.refresh = refresh_of(&window);
        let (gpu, mut surface) =
            Gpu::with_window(window.clone(), size.width, size.height, self.config.surface)?;
        self.handler.start(&gpu, surface.format());
        // The very first buffer; from now on each is acquired after a present.
        self.paused = surface.acquire(&gpu) == Acquired::Skipped;
        self.state = Some(Running {
            window,
            gpu,
            surface,
        });
        Ok(())
    }

    /// One frame, in D25's order.
    fn frame(&mut self, event_loop: &ActiveEventLoop) {
        let Some(run) = &mut self.state else { return };
        let start = Instant::now();
        let dt = self
            .last_frame
            .map_or(0.0, |t| start.duration_since(t).as_secs_f32());
        self.last_frame = Some(start);

        // Normally already held: acquired right after the last present.
        let acquired = run.surface.acquire(&run.gpu);
        #[allow(clippy::cast_possible_truncation, reason = "a DPI scale such as 1.5")]
        let scale_factor = run.window.scale_factor() as f32;
        let mut frame = Frame {
            input: &self.input,
            gpu: &run.gpu,
            target: run.surface.target(),
            scale_factor,
            dt,
            index: self.frame_index,
            allocs: self.last_allocs,
            quit: false,
        };
        self.handler.frame(&mut frame);
        let quit = frame.quit;

        if acquired == Acquired::Ready {
            {
                zone!("platform::present");
                {
                    let _p = kiln_alloc::enter(Scope::Platform);
                    run.window.pre_present_notify();
                }
                run.surface.present(&run.gpu);
            }
            // From the frame's start (its input already delivered) to the
            // picture being handed to the display (D25).
            counter!("input age ms", start.elapsed().as_secs_f64() * 1e3);
            {
                zone!("platform::acquire");
                self.paused = run.surface.acquire(&run.gpu) == Acquired::Skipped;
            }
            if run.surface.settings().present_mode == PresentMode::Vsync {
                let (streak, sleep) = pace(start.elapsed(), self.refresh, self.unpaced_streak);
                self.unpaced_streak = streak;
                counter!("vsync fallback limiter", u8::from(sleep.is_some()));
                if let Some(d) = sleep {
                    zone!("platform::limit");
                    std::thread::sleep(d);
                }
            }
        } else {
            self.paused = true;
        }
        self.input.end_tick();
        self.last_allocs = self.counters.end_frame();
        self.frame_index += 1;

        let _p = kiln_alloc::enter(Scope::Platform);
        if quit {
            event_loop.exit();
        } else if self.paused {
            event_loop.set_control_flow(ControlFlow::WaitUntil(Instant::now() + PAUSED_RETRY));
        } else {
            run.window.request_redraw();
        }
    }
}

impl ApplicationHandler for App<'_> {
    fn new_events(&mut self, event_loop: &ActiveEventLoop, cause: StartCause) {
        let _k = kiln_alloc::enter(Scope::Kiln);
        if let (StartCause::ResumeTimeReached { .. }, Some(run)) = (cause, &self.state) {
            // Paused: try again.
            let _p = kiln_alloc::enter(Scope::Platform);
            event_loop.set_control_flow(ControlFlow::Poll);
            run.window.request_redraw();
        }
    }

    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        let _k = kiln_alloc::enter(Scope::Kiln);
        if self.state.is_some() {
            return;
        }
        if let Err(e) = self.open(event_loop) {
            self.error = Some(e);
            let _p = kiln_alloc::enter(Scope::Platform);
            event_loop.exit();
            return;
        }
        if let Some(run) = &self.state {
            let _p = kiln_alloc::enter(Scope::Platform);
            run.window.request_redraw();
        }
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, _id: WindowId, event: WindowEvent) {
        let _k = kiln_alloc::enter(Scope::Kiln);
        // `event` is matched by reference, so it is dropped (and any memory
        // winit gave it freed) after `_k`, back in the platform's scope.
        match &event {
            WindowEvent::CloseRequested => {
                let _p = kiln_alloc::enter(Scope::Platform);
                event_loop.exit();
            }
            WindowEvent::Resized(size) => {
                if let Some(run) = &mut self.state {
                    run.surface.resize(&run.gpu, size.width, size.height);
                    self.paused = run.surface.acquire(&run.gpu) == Acquired::Skipped;
                    if !self.paused {
                        let _p = kiln_alloc::enter(Scope::Platform);
                        run.window.request_redraw();
                    }
                }
            }
            WindowEvent::KeyboardInput { event: key, .. } => {
                if let PhysicalKey::Code(code) = key.physical_key
                    && let Some(k) = translate(code)
                {
                    let down = key.state == ElementState::Pressed;
                    self.input.key_event(k, down);
                    if k == Key::Escape && down && self.config.quit_on_escape {
                        let _p = kiln_alloc::enter(Scope::Platform);
                        event_loop.exit();
                    }
                }
            }
            // Keys released while another window has focus never arrive.
            WindowEvent::Focused(false) => self.input.release_all(),
            // It may now be on a monitor with another refresh rate.
            WindowEvent::Moved(_) => {
                if let Some(run) = &self.state {
                    self.refresh = refresh_of(&run.window);
                }
            }
            WindowEvent::RedrawRequested => self.frame(event_loop),
            _ => {}
        }
    }

    fn exiting(&mut self, _event_loop: &ActiveEventLoop) {
        let _k = kiln_alloc::enter(Scope::Kiln);
        if let Some(run) = &self.state {
            run.gpu.wait_idle();
        }
    }
}

/// kiln's key for a physical key (its position on the keyboard, whatever
/// the layout), if kiln has one.
#[must_use]
fn translate(code: KeyCode) -> Option<Key> {
    Some(match code {
        KeyCode::Escape => Key::Escape,
        KeyCode::ArrowLeft => Key::Left,
        KeyCode::ArrowRight => Key::Right,
        KeyCode::ArrowUp => Key::Up,
        KeyCode::ArrowDown => Key::Down,
        _ => return None,
    })
}

/// Ends each frame's allocation accounting: reads the counts by scope,
/// records the frame's share as trace counters, and ends the trace frame.
/// The platform's loop uses one; a headless loop (a test) can too.
#[derive(Debug)]
pub struct AllocCounters {
    last: ScopedStats,
}

impl AllocCounters {
    /// Starts counting from now.
    #[must_use]
    pub fn new() -> AllocCounters {
        AllocCounters {
            last: kiln_alloc::scoped_stats(),
        }
    }

    /// Ends the frame: returns what it allocated, by scope, after recording
    /// it as trace counters ("heap allocs per frame" is kiln's own, which
    /// must be 0), then calls `kiln_trace::end_frame`. Doesn't allocate.
    pub fn end_frame(&mut self) -> ScopedStats {
        let now = kiln_alloc::scoped_stats();
        let d = now.since(&self.last);
        self.last = now;
        counter!(
            "heap allocs per frame",
            d.scope(Scope::Kiln).heap_requests()
        );
        counter!(
            "renderer allocs per frame",
            d.scope(Scope::Renderer).heap_requests()
        );
        counter!(
            "platform allocs per frame",
            d.scope(Scope::Platform).heap_requests()
        );
        counter!("dev allocs per frame", d.scope(Scope::Dev).heap_requests());
        counter!("heap bytes per frame", d.total.bytes_allocated);
        #[allow(clippy::cast_precision_loss, reason = "a reading in MB")]
        let live_mb = d.total.live_bytes as f64 / 1e6;
        counter!("live heap MB", live_mb);
        kiln_trace::end_frame();
        d
    }
}

impl Default for AllocCounters {
    fn default() -> AllocCounters {
        AllocCounters::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn translates_the_keys_kiln_knows() {
        assert_eq!(translate(KeyCode::Escape), Some(Key::Escape));
        assert_eq!(translate(KeyCode::ArrowLeft), Some(Key::Left));
        assert_eq!(translate(KeyCode::ArrowRight), Some(Key::Right));
        assert_eq!(translate(KeyCode::ArrowUp), Some(Key::Up));
        assert_eq!(translate(KeyCode::ArrowDown), Some(Key::Down));
        assert_eq!(translate(KeyCode::KeyA), None);
    }

    #[test]
    fn every_kiln_key_has_a_physical_key() {
        let codes = [
            KeyCode::Escape,
            KeyCode::ArrowLeft,
            KeyCode::ArrowRight,
            KeyCode::ArrowUp,
            KeyCode::ArrowDown,
        ];
        for key in Key::ALL {
            assert!(codes.iter().any(|&c| translate(c) == Some(key)), "{key:?}");
        }
    }

    const R: Duration = Duration::from_micros(16_667);

    #[test]
    fn paced_frames_never_sleep() {
        let mut streak = 0;
        for _ in 0..10 {
            let (s, sleep) = pace(Duration::from_micros(16_600), R, streak);
            assert_eq!((s, sleep), (0, None));
            streak = s;
        }
    }

    #[test]
    fn unpaced_frames_sleep_out_the_refresh_after_a_streak() {
        let one_ms = Duration::from_millis(1);
        assert_eq!(pace(one_ms, R, 0), (1, None));
        assert_eq!(pace(one_ms, R, 1), (2, None));
        assert_eq!(pace(one_ms, R, 2), (3, Some(R - one_ms)));
        assert_eq!(pace(one_ms, R, 3), (4, Some(R - one_ms)));
        // Vsync paces again: the limiter stops at once.
        assert_eq!(pace(R, R, 4), (0, None));
        assert_eq!(pace(one_ms, R, u32::MAX).0, u32::MAX);
    }

    /// Random frame lengths: the limiter sleeps only after a streak of short
    /// frames, never makes a frame longer than a refresh, and a long frame
    /// always resets it.
    #[test]
    fn random_frame_lengths_follow_the_rules() {
        let mut x = 0x9E37_79B9_7F4A_7C15u64;
        let mut streak = 0;
        let mut short_run = 0;
        for _ in 0..100_000 {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            let elapsed = Duration::from_nanos(x % 40_000_000);
            let (s, sleep) = pace(elapsed, R, streak);
            short_run = if elapsed < R / 2 { short_run + 1 } else { 0 };
            assert_eq!(s, short_run);
            assert_eq!(sleep.is_some(), short_run >= UNPACED_FRAMES);
            if let Some(d) = sleep {
                assert_eq!(elapsed + d, R);
            }
            streak = s;
        }
    }

    #[test]
    fn alloc_counters_report_by_scope() {
        let mut c = AllocCounters::new();
        {
            let _r = kiln_alloc::enter(Scope::Renderer);
            std::hint::black_box(Box::new(1u8));
        }
        // Without CountingAlloc as the global allocator everything reads 0;
        // this checks the plumbing doesn't panic and differences are taken.
        let d = c.end_frame();
        assert_eq!(
            d.total.allocs,
            d.scopes.iter().map(|s| s.allocs).sum::<u64>()
        );
    }
}
