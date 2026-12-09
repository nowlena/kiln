//! # kiln-platform (Phases 4 and 6: the window and the OS)
//!
//! The only crate allowed to touch operating-system and windowing APIs. It
//! uses `winit` to open a window and receive keyboard, mouse and window
//! events (docs/DECISIONS.md D24, D27, D47).
//!
//! ## What is here
//! - [`run`]: opens the window and the GPU, then runs the frame loop until
//!   the window closes (or Escape, or [`Frame::quit`]).
//! - [`FrameHandler`]: what the loop calls. winit owns the main loop (as a
//!   browser owns the event loop and calls your listeners), so the platform
//!   calls the runtime, not the other way round.
//! - Keyboard and mouse events translated into [`kiln_input`]'s types, a
//!   fresh [`InputState`] each frame. Mouse capture for mouse-look
//!   ([`Frame::capture_mouse`], D47).
//! - The failure policy (D46): merged resizes, minimized windows, a lost
//!   GPU device rebuilt.
//! - [`AllocCounters`]: per-frame allocation counts, by scope, as trace
//!   counters.
//!
//! ## The frame order (D25, D46)
//! ```text
//! (a screen buffer was acquired at the end of the previous frame)
//! winit delivers OS events  → InputState; a resize is only noted
//! GPU device lost?          → drop the surface and GPU, make new ones,
//!                             handler.start() again (D46)
//! a resize was noted?       → reconfigure the surface once, for the last size
//! handler.frame(...)        the game updates and draws into the buffer
//! present                   zone "platform::present"
//! acquire the next buffer   zone "platform::acquire": the vsync wait is HERE,
//!                           between frames, so the next frame's input is fresh
//! frame limiter             only if vsync stopped pacing (D35) or max_fps
//! allocation counters, trace::end_frame()
//! ```
//! Both acquires and the limiters' sleeps are reported to kiln-trace as
//! waits (`kiln_trace::add_wait`), so the overlay can show the CPU's own
//! time apart from the frame's (D52).
//!
//! ## Rules for this crate
//! - It doesn't know how to draw: it asks `kiln-render` to acquire and
//!   present.
//! - No winit type appears in the public API, so games never compile
//!   against winit (D28).
//! - winit's own allocations (between kiln's callbacks) are counted in
//!   `kiln_alloc::Scope::Platform`, apart from kiln's (D22, D34).

mod keymap;

use kiln_alloc::{Scope, ScopedStats};
use kiln_input::{InputState, Key, MouseButton};
use kiln_math::Vec2;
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
use winit::event::{DeviceEvent, DeviceId, ElementState, MouseScrollDelta, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop};
use winit::keyboard::PhysicalKey;
use winit::window::{CursorGrabMode, Window, WindowId};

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
    /// At most this many frames a second: the loop sleeps out the rest of
    /// each frame. `None` (the default) leaves pacing to vsync. For
    /// testing a game at a low frame rate, or saving power in menus.
    pub max_fps: Option<u32>,
}

impl Default for WindowConfig {
    fn default() -> WindowConfig {
        WindowConfig {
            title: "kiln".into(),
            width: 1280,
            height: 720,
            surface: SurfaceSettings::default(),
            quit_on_escape: true,
            max_fps: None,
        }
    }
}

/// What the frame loop calls. The runtime implements it.
pub trait FrameHandler {
    /// Called when the GPU is ready: create pipelines and every other GPU
    /// object here. Called **again** each time the GPU was rebuilt after a
    /// lost device (D46): everything made from the old [`Gpu`] is useless
    /// by then and must be replaced.
    fn start(&mut self, gpu: &Gpu, format: TargetFormat);

    /// One frame: read input, update, draw into `frame.target`. Presenting
    /// and acquiring the next buffer happen after this returns.
    fn frame(&mut self, frame: &mut Frame<'_>);
}

/// The window, as one frame sees it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WindowState {
    /// Inner width and height in physical pixels; (0, 0) while minimized.
    pub size: (u32, u32),
    /// The DPI scale: 1.0 at 100%, 1.5 at 150% (Windows display settings).
    /// Targets are in physical pixels; multiply sizes by this to keep text
    /// and UI the same physical size on every screen (D37).
    pub scale_factor: f32,
    /// The window has keyboard focus.
    pub focused: bool,
    /// The window is minimized (or has no area): frames still run, but
    /// nothing is drawn (D46).
    pub minimized: bool,
    /// The mouse is captured: the cursor is hidden and held in the window,
    /// and [`InputState::motion`] is the mouse's raw motion (D47).
    pub mouse_captured: bool,
}

impl WindowState {
    /// A focused, uncaptured window of `width` × `height` at 100% scale:
    /// what a headless frame ([`Frame::headless`]) usually wants.
    #[must_use]
    pub fn new(width: u32, height: u32) -> WindowState {
        WindowState {
            size: (width, height),
            scale_factor: 1.0,
            focused: true,
            minimized: width == 0 || height == 0,
            mouse_captured: false,
        }
    }
}

/// What a frame asked the loop to do once it returns.
#[derive(Clone, Copy, Debug, Default)]
struct Requests {
    quit: bool,
    capture: Option<bool>,
    size: Option<(u32, u32)>,
    minimize: Option<bool>,
}

/// Everything one frame gets. Borrowed for the length of the call.
#[derive(Debug)]
pub struct Frame<'a> {
    /// The keyboard and mouse: what happened **since the last frame**
    /// ("pressed" means pressed during the previous frame). The runtime
    /// folds these into what its ticks see.
    pub input: &'a InputState,
    /// The GPU. `None` only while it is being rebuilt after a loss (D46),
    /// which is also when `target` is `None`.
    pub gpu: Option<&'a Gpu>,
    /// The screen buffer to draw into. `None` if there is none this frame
    /// (minimized, hidden, the GPU timed out or is being rebuilt): update,
    /// but skip drawing.
    pub target: Option<Target<'a>>,
    /// The window's size, scale, focus and capture.
    pub window: WindowState,
    /// Time since the previous frame started, measured right after the
    /// vsync wait (D45). Zero for the first frame.
    pub dt: Duration,
    /// Frame number, from 0.
    pub index: u64,
    /// What the previous frame allocated, by scope.
    pub allocs: ScopedStats,
    /// One refresh of the display the window is on, when vsync paces the
    /// frames; `None` when uncapped (and in headless frames). The overlay
    /// colours frame times against it (D52).
    pub refresh: Option<Duration>,
    requests: Requests,
}

impl<'a> Frame<'a> {
    /// A frame made by hand, to run a [`FrameHandler`] with no window:
    /// tests, tools, a headless server. Read back what it asked for with
    /// [`quit_requested`](Frame::quit_requested) and
    /// [`capture_requested`](Frame::capture_requested).
    #[must_use]
    pub fn headless(
        input: &'a InputState,
        gpu: Option<&'a Gpu>,
        target: Option<Target<'a>>,
        window: WindowState,
        dt: Duration,
        index: u64,
    ) -> Frame<'a> {
        Frame {
            input,
            gpu,
            target,
            window,
            dt,
            index,
            allocs: ScopedStats::default(),
            refresh: None,
            requests: Requests::default(),
        }
    }

    /// Whether [`quit`](Frame::quit) was called.
    #[must_use]
    pub fn quit_requested(&self) -> bool {
        self.requests.quit
    }

    /// The last [`capture_mouse`](Frame::capture_mouse) asked for, if any.
    #[must_use]
    pub fn capture_requested(&self) -> Option<bool> {
        self.requests.capture
    }

    /// Asks the loop to close the window after this frame.
    pub fn quit(&mut self) {
        self.requests.quit = true;
    }

    /// Asks for the mouse to be captured (`true`) for mouse-look, or freed.
    /// Captured, the cursor is hidden and locked in place (`Locked`, or
    /// `Confined` where the OS has no lock) and motion is the mouse's raw
    /// movement. Losing focus (Alt+Tab) frees it; the first click back in
    /// the window captures it again, and that click isn't passed on (D47).
    pub fn capture_mouse(&mut self, capture: bool) {
        self.requests.capture = Some(capture);
    }

    /// Asks the OS to resize the window's inner area to `width` × `height`
    /// physical pixels. The OS may refuse or adjust it; the new size arrives
    /// in a later frame's [`WindowState::size`].
    pub fn request_size(&mut self, width: u32, height: u32) {
        self.requests.size = Some((width, height));
    }

    /// Minimizes the window (`true`) or restores it. Some systems
    /// (Wayland) can't restore a window from the program.
    pub fn set_minimized(&mut self, minimized: bool) {
        self.requests.minimize = Some(minimized);
    }
}

/// Why the window couldn't be opened, or the loop stopped.
#[derive(Debug)]
pub enum PlatformError {
    /// The OS's event loop couldn't start (no display, for example).
    EventLoop(String),
    /// The window couldn't be created.
    Window(String),
    /// The GPU couldn't be set up for the window.
    Render(RenderError),
    /// The GPU device was lost and couldn't be rebuilt within
    /// [`GIVE_UP_AFTER`] (D46).
    DeviceLost(String),
}

impl fmt::Display for PlatformError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            PlatformError::EventLoop(e) => write!(f, "couldn't start the event loop: {e}"),
            PlatformError::Window(e) => write!(f, "couldn't open a window: {e}"),
            PlatformError::Render(e) => e.fmt(f),
            PlatformError::DeviceLost(e) => {
                write!(f, "the GPU was lost and couldn't be opened again: {e}")
            }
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
    /// How many times the GPU was rebuilt after a loss (D46).
    pub gpu_rebuilds: u32,
}

/// How often to retry opening the GPU after a loss (D46).
pub const RETRY_EVERY: Duration = Duration::from_secs(1);
/// How long to keep retrying before [`run`] returns
/// [`PlatformError::DeviceLost`] (D46).
pub const GIVE_UP_AFTER: Duration = Duration::from_secs(10);

/// Opens a window and runs the frame loop until it closes. Returns once the
/// window is gone; `handler` keeps whatever it collected.
///
/// Must be called on the main thread (macOS and some Linux setups insist).
///
/// # Errors
/// If the window or the GPU can't be set up, or the GPU is lost and can't
/// be opened again.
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
        info: None,
        input: InputState::default(),
        counters: AllocCounters::new(),
        last_allocs: ScopedStats::default(),
        frame_index: 0,
        last_frame: None,
        paused: false,
        refresh: DEFAULT_REFRESH,
        unpaced_streak: 0,
        pending_size: None,
        size: (0, 0),
        focused: true,
        want_capture: false,
        captured: false,
        gpu_rebuilds: 0,
    };
    event_loop
        .run_app(&mut app)
        .map_err(|e| PlatformError::EventLoop(e.to_string()))?;
    if let Some(e) = app.error {
        return Err(e);
    }
    let (gpu, format, present_mode) = app
        .info
        .ok_or_else(|| PlatformError::Window("the OS never opened the window".into()))?;
    Ok(RunInfo {
        gpu,
        format,
        present_mode,
        frames: app.frame_index,
        gpu_rebuilds: app.gpu_rebuilds,
    })
}

/// The GPU and the window's surface. Fields drop in order: the surface
/// before the GPU, as D46 requires.
struct Gfx {
    surface: Surface,
    gpu: Gpu,
}

/// The window, once created.
struct Running {
    window: Arc<Window>,
    /// `None` while the GPU is being rebuilt after a loss.
    gfx: Option<Gfx>,
    /// When the GPU was lost, while it is being rebuilt.
    lost_at: Option<Instant>,
    /// When to try opening it next.
    next_try: Instant,
}

struct App<'h> {
    config: WindowConfig,
    handler: &'h mut dyn FrameHandler,
    state: Option<Running>,
    error: Option<PlatformError>,
    /// The GPU, surface format and pacing last opened, for [`RunInfo`].
    info: Option<(GpuInfo, String, &'static str)>,
    /// This frame's input; cleared at the end of each frame.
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
    /// The last size a `Resized` event gave, not yet applied (D46).
    pending_size: Option<(u32, u32)>,
    /// The window's inner size as last applied.
    size: (u32, u32),
    focused: bool,
    /// The game asked for the mouse to be captured.
    want_capture: bool,
    /// It is captured right now.
    captured: bool,
    gpu_rebuilds: u32,
}

/// How often to retry while paused (minimized, hidden, or no GPU).
const PAUSED_RETRY: Duration = Duration::from_millis(16);
/// A requested redraw that hasn't arrived after this long is run anyway.
const STALLED: Duration = Duration::from_millis(250);
/// Assumed when the OS doesn't say how fast the monitor refreshes.
const DEFAULT_REFRESH: Duration = Duration::from_micros(16_667);
/// Frames in a row vsync must fail to pace before the fallback limiter
/// steps in.
const UNPACED_FRAMES: u32 = 3;
/// Pixels of a touchpad's smooth scrolling that count as one wheel notch.
const PIXELS_PER_NOTCH: f32 = 40.0;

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

/// Sleeps for `d`, reported to the trace as waiting (D52).
fn sleep_as_wait(d: Duration) {
    let t = kiln_trace::now();
    std::thread::sleep(d);
    kiln_trace::add_wait(kiln_trace::now() - t);
}

/// How long to sleep so a frame that has taken `elapsed` lasts at least
/// `1 / max_fps` seconds.
fn fps_cap_sleep(elapsed: Duration, max_fps: u32) -> Option<Duration> {
    let period = Duration::from_nanos(1_000_000_000 / u64::from(max_fps.max(1)));
    period.checked_sub(elapsed).filter(|d| !d.is_zero())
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

/// Feeds one key event into `input`; true if it is an Escape press (the
/// caller quits if the game asked for that).
///
/// winit invents a press for every key held when the window gets focus
/// back (`is_synthetic`, on Windows and X11). Those are dropped: a dialog
/// closed with Escape would otherwise quit the game, and any held key would
/// reach the game as a press it never made (D90, R2). The key then counts
/// as up until it is really pressed again; its real release is ignored as
/// an "up" for a key not held. Synthetic releases (focus lost) are dropped
/// too: `Focused(false)` already releases every key.
///
/// Windows also sends a held key's auto-repeats to whichever window has
/// focus, as ordinary key-downs marked `repeat`: a repeat of a key that
/// isn't down was pressed elsewhere, and is dropped the same way. Only a
/// fresh Escape press (not a repeat) asks to quit.
fn key_event(input: &mut InputState, key: Key, down: bool, synthetic: bool, repeat: bool) -> bool {
    // A repeat of a key that isn't down was pressed while another window
    // had focus: Windows sends its auto-repeats to the window that has
    // focus now, as ordinary (not synthetic) key-downs. Found by hand
    // after R2's first fix: a held Escape still quit, a held W still moved.
    if synthetic || (down && repeat && !input.is_down(key)) {
        return false;
    }
    input.key_event(key, down);
    key == Key::Escape && down && !repeat
}

/// kiln's button for winit's.
fn translate_button(b: winit::event::MouseButton) -> Option<MouseButton> {
    use winit::event::MouseButton as W;
    Some(match b {
        W::Left => MouseButton::Left,
        W::Right => MouseButton::Right,
        W::Middle => MouseButton::Middle,
        W::Back => MouseButton::Back,
        W::Forward => MouseButton::Forward,
        W::Other(_) => return None,
    })
}

/// A wheel event in notches.
fn wheel_notches(delta: MouseScrollDelta) -> Vec2 {
    match delta {
        MouseScrollDelta::LineDelta(x, y) => Vec2::new(x, y),
        #[allow(clippy::cast_possible_truncation, reason = "pixel amounts")]
        MouseScrollDelta::PixelDelta(p) => {
            Vec2::new(p.x as f32, p.y as f32) * (1.0 / PIXELS_PER_NOTCH)
        }
    }
}

impl App<'_> {
    #[allow(
        clippy::disallowed_methods,
        reason = "frame timing, not the simulation"
    )]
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
        self.size = (size.width, size.height);
        self.refresh = refresh_of(&window);
        let gfx = self.open_gpu(&window)?;
        self.state = Some(Running {
            window,
            gfx: Some(gfx),
            lost_at: None,
            next_try: Instant::now(),
        });
        Ok(())
    }

    /// Opens the GPU and the window's surface, lets the handler make its
    /// GPU objects, and acquires the first buffer.
    fn open_gpu(&mut self, window: &Arc<Window>) -> Result<Gfx, RenderError> {
        let (w, h) = self.size;
        let (gpu, mut surface) = Gpu::with_window(window.clone(), w, h, self.config.surface)?;
        self.info = Some((
            gpu.info().clone(),
            surface.format_name(),
            surface.present_mode_name(),
        ));
        self.handler.start(&gpu, surface.format());
        // The very first buffer; from now on each is acquired after a present.
        self.paused = surface.acquire(&gpu) == Acquired::Skipped;
        Ok(Gfx { surface, gpu })
    }

    /// D46: notices a lost GPU before anything touches it, and rebuilds it:
    /// at once, then once a second, giving up after [`GIVE_UP_AFTER`].
    fn check_device(&mut self, now: Instant, event_loop: &ActiveEventLoop) {
        let Some(run) = &mut self.state else { return };
        if run.gfx.as_ref().is_some_and(|g| g.gpu.is_lost()) {
            zone!("platform::device_lost");
            eprintln!("kiln: the GPU device was lost; opening it again");
            // The surface goes first (Gfx's field order), then the GPU.
            run.gfx = None;
            run.lost_at = Some(now);
            run.next_try = now;
        }
        let Some(lost_at) = run.lost_at else { return };
        if now < run.next_try {
            return;
        }
        zone!("platform::rebuild_gpu");
        let window = run.window.clone();
        match self.open_gpu(&window) {
            Ok(gfx) => {
                let run = self.state.as_mut().expect("checked above");
                run.gfx = Some(gfx);
                run.lost_at = None;
                self.gpu_rebuilds += 1;
                eprintln!(
                    "kiln: GPU open again after {:.0} ms",
                    lost_at.elapsed().as_secs_f64() * 1e3
                );
            }
            Err(e) if now.duration_since(lost_at) >= GIVE_UP_AFTER => {
                self.error = Some(PlatformError::DeviceLost(e.to_string()));
                let _p = kiln_alloc::enter(Scope::Platform);
                event_loop.exit();
            }
            Err(e) => {
                eprintln!("kiln: couldn't open the GPU yet ({e}); trying again");
                let run = self.state.as_mut().expect("checked above");
                run.next_try = now + RETRY_EVERY;
            }
        }
    }

    /// Captures or frees the mouse (D47); `self.captured` says whether it
    /// worked.
    fn set_capture(&mut self, on: bool) {
        let Some(run) = &self.state else { return };
        let _p = kiln_alloc::enter(Scope::Platform);
        if on {
            let grabbed = run
                .window
                .set_cursor_grab(CursorGrabMode::Locked)
                .or_else(|_| run.window.set_cursor_grab(CursorGrabMode::Confined))
                .is_ok();
            if grabbed {
                run.window.set_cursor_visible(false);
            }
            self.captured = grabbed;
        } else {
            let _ = run.window.set_cursor_grab(CursorGrabMode::None);
            run.window.set_cursor_visible(true);
            self.captured = false;
        }
    }

    /// One frame, in the order the crate docs give.
    fn frame(&mut self, event_loop: &ActiveEventLoop) {
        #[allow(
            clippy::disallowed_methods,
            reason = "frame timing, not the simulation"
        )]
        let start = Instant::now();
        let dt = self.last_frame.map_or(Duration::ZERO, |t| start - t);
        self.last_frame = Some(start);

        self.check_device(start, event_loop);
        let Some(run) = &mut self.state else { return };

        // D46: one reconfigure for however many resizes arrived.
        if let Some((w, h)) = self.pending_size.take() {
            self.size = (w, h);
            if let Some(g) = &mut run.gfx {
                zone!("platform::resize");
                g.surface.resize(&g.gpu, w, h);
            }
        }
        // Normally already held: acquired right after the last present.
        let t = kiln_trace::now();
        let acquired = run
            .gfx
            .as_mut()
            .map_or(Acquired::Skipped, |g| g.surface.acquire(&g.gpu));
        kiln_trace::add_wait(kiln_trace::now() - t);
        let scale_factor = {
            let _p = kiln_alloc::enter(Scope::Platform);
            #[allow(clippy::cast_possible_truncation, reason = "a DPI scale such as 1.5")]
            let s = run.window.scale_factor() as f32;
            s
        };
        let mut frame = Frame {
            input: &self.input,
            gpu: run.gfx.as_ref().map(|g| &g.gpu),
            target: run.gfx.as_ref().and_then(|g| g.surface.target()),
            window: WindowState {
                size: self.size,
                scale_factor,
                focused: self.focused,
                minimized: self.size.0 == 0 || self.size.1 == 0,
                mouse_captured: self.captured,
            },
            dt,
            index: self.frame_index,
            allocs: self.last_allocs,
            refresh: (self.config.surface.present_mode == PresentMode::Vsync)
                .then_some(self.refresh),
            requests: Requests::default(),
        };
        self.handler.frame(&mut frame);
        let requests = frame.requests;

        if acquired == Acquired::Ready
            && let Some(g) = &mut run.gfx
        {
            {
                zone!("platform::present");
                {
                    let _p = kiln_alloc::enter(Scope::Platform);
                    run.window.pre_present_notify();
                }
                g.surface.present(&g.gpu);
            }
            // From the frame's start (its input already delivered) to the
            // picture being handed to the display (D25).
            counter!("input age ms", start.elapsed().as_secs_f64() * 1e3);
            {
                // The vsync wait (D25): not the CPU's work (D52).
                zone!("platform::acquire");
                let t = kiln_trace::now();
                self.paused = g.surface.acquire(&g.gpu) == Acquired::Skipped;
                kiln_trace::add_wait(kiln_trace::now() - t);
            }
            if g.surface.settings().present_mode == PresentMode::Vsync {
                let (streak, sleep) = pace(start.elapsed(), self.refresh, self.unpaced_streak);
                self.unpaced_streak = streak;
                counter!("vsync fallback limiter", u8::from(sleep.is_some()));
                if let Some(d) = sleep {
                    zone!("platform::limit");
                    sleep_as_wait(d);
                }
            }
        } else {
            self.paused = true;
        }
        if let Some(d) = self
            .config
            .max_fps
            .and_then(|fps| fps_cap_sleep(start.elapsed(), fps))
        {
            zone!("platform::max_fps");
            sleep_as_wait(d);
        }
        self.input.end_tick();
        self.last_allocs = self.counters.end_frame();
        self.frame_index += 1;
        self.apply(requests, event_loop);
    }

    /// Carries out what the frame asked for, and schedules the next frame.
    fn apply(&mut self, r: Requests, event_loop: &ActiveEventLoop) {
        if let Some(on) = r.capture {
            self.want_capture = on;
            if on != self.captured && (!on || self.focused) {
                self.set_capture(on);
            }
        }
        let Some(run) = &self.state else { return };
        let _p = kiln_alloc::enter(Scope::Platform);
        if let Some((w, h)) = r.size {
            let _ = run.window.request_inner_size(PhysicalSize::new(w, h));
        }
        if let Some(m) = r.minimize {
            run.window.set_minimized(m);
        }
        if r.quit {
            event_loop.exit();
        } else if self.paused {
            // `about_to_wait` runs the retry, so it needs no redraw.
            #[allow(
                clippy::disallowed_methods,
                reason = "frame timing, not the simulation"
            )]
            let start = self.last_frame.unwrap_or_else(Instant::now);
            event_loop.set_control_flow(ControlFlow::WaitUntil(start + PAUSED_RETRY));
        } else {
            // The redraw request wakes the loop at once; the deadline is
            // only for a redraw Wayland never sends (`about_to_wait`).
            // `Poll` spun a core between frames while WSLg's compositor
            // held the redraw back (D90, P7).
            #[allow(
                clippy::disallowed_methods,
                reason = "frame timing, not the simulation"
            )]
            let start = self.last_frame.unwrap_or_else(Instant::now);
            event_loop.set_control_flow(ControlFlow::WaitUntil(start + STALLED));
            run.window.request_redraw();
        }
    }
}

impl ApplicationHandler for App<'_> {
    /// Runs a frame that a `RedrawRequested` didn't: a paused frame whose
    /// retry time has come, or one winit failed to deliver. On Wayland a
    /// redraw waits for the compositor's "frame done", which never comes
    /// after a frame that presented nothing (a lost GPU, minimized).
    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        let _k = kiln_alloc::enter(Scope::Kiln);
        let (Some(_), Some(last)) = (&self.state, self.last_frame) else {
            return;
        };
        let wait = if self.paused { PAUSED_RETRY } else { STALLED };
        if last.elapsed() >= wait {
            self.frame(event_loop);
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
            // D46: only noted here; the next frame reconfigures once.
            WindowEvent::Resized(size) => {
                self.pending_size = Some((size.width, size.height));
                if let Some(run) = &self.state {
                    let _p = kiln_alloc::enter(Scope::Platform);
                    run.window.request_redraw();
                }
            }
            WindowEvent::KeyboardInput {
                event: key,
                is_synthetic,
                ..
            } => {
                if let PhysicalKey::Code(code) = key.physical_key
                    && let Some(k) = keymap::translate(code)
                {
                    let down = key.state == ElementState::Pressed;
                    if key_event(&mut self.input, k, down, *is_synthetic, key.repeat)
                        && self.config.quit_on_escape
                    {
                        let _p = kiln_alloc::enter(Scope::Platform);
                        event_loop.exit();
                    }
                }
            }
            WindowEvent::MouseInput { state, button, .. } => {
                let down = *state == ElementState::Pressed;
                // D47: the click that recaptures the mouse isn't the game's.
                if down && self.want_capture && !self.captured && self.focused {
                    self.set_capture(true);
                    if self.captured {
                        return;
                    }
                }
                if let Some(b) = translate_button(*button) {
                    self.input.button_event(b, down);
                }
            }
            WindowEvent::CursorMoved { position, .. } => {
                #[allow(clippy::cast_possible_truncation, reason = "pixel positions")]
                let p = Vec2::new(position.x as f32, position.y as f32);
                // Captured, motion comes from the raw device events (D47).
                self.input.cursor_moved(p, !self.captured);
            }
            WindowEvent::CursorLeft { .. } => self.input.cursor_left(),
            WindowEvent::MouseWheel { delta, .. } => self.input.add_wheel(wheel_notches(*delta)),
            WindowEvent::Focused(focused) => {
                self.focused = *focused;
                if !focused {
                    // Keys released while another window has focus never
                    // arrive; the OS frees the cursor anyway (D47).
                    self.input.release_all();
                    if self.captured {
                        self.set_capture(false);
                    }
                }
            }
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

    fn device_event(&mut self, _el: &ActiveEventLoop, _id: DeviceId, event: DeviceEvent) {
        let _k = kiln_alloc::enter(Scope::Kiln);
        // Raw motion counts only while captured: winit mistakes absolute
        // devices (remote desktop, tablets) for motion (D47).
        if let DeviceEvent::MouseMotion { delta: (x, y) } = event
            && self.captured
        {
            #[allow(clippy::cast_possible_truncation, reason = "pixel amounts")]
            self.input.add_motion(Vec2::new(x as f32, y as f32));
        }
    }

    fn exiting(&mut self, _event_loop: &ActiveEventLoop) {
        let _k = kiln_alloc::enter(Scope::Kiln);
        if let Some(g) = self.state.as_ref().and_then(|r| r.gfx.as_ref()) {
            g.gpu.wait_idle();
        }
    }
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

    const R: Duration = Duration::from_micros(16_667);

    /// R2: Escape held while a dialog closes comes back as a synthetic
    /// press: no quit, no press; the real release afterwards is harmless,
    /// and a real press after that counts.
    #[test]
    fn synthetic_key_presses_are_dropped() {
        let mut input = InputState::default();
        assert!(
            !key_event(&mut input, Key::Escape, true, true, false),
            "no quit"
        );
        assert_eq!(input, InputState::default(), "no press, not held");
        assert!(!key_event(&mut input, Key::Escape, false, false, false));
        assert_eq!(input, InputState::default(), "its release is ignored");
        assert!(
            key_event(&mut input, Key::Escape, true, false, false),
            "a real press"
        );
        assert!(input.was_pressed(Key::Escape));
        assert!(!key_event(&mut input, Key::Space, true, false, false));
        assert!(!key_event(&mut input, Key::Space, false, true, false));
        assert!(
            input.is_down(Key::Space),
            "a synthetic release is dropped too"
        );
    }

    /// A key held before the window got focus arrives as Windows'
    /// auto-repeats: neither a press nor held, and Escape doesn't quit.
    /// Its first real press counts; repeats of a key seen going down are
    /// ignored as before (it is already down).
    #[test]
    fn repeats_of_a_key_pressed_elsewhere_are_dropped() {
        let mut input = InputState::default();
        for _ in 0..5 {
            assert!(
                !key_event(&mut input, Key::Escape, true, false, true),
                "no quit"
            );
            assert!(!key_event(&mut input, Key::W, true, false, true));
        }
        assert_eq!(input, InputState::default(), "nothing pressed or held");
        // Its release after that: nothing to release.
        assert!(!key_event(&mut input, Key::W, false, false, false));
        assert_eq!(input, InputState::default());
        // Pressed here, then held: down once, repeats change nothing.
        assert!(!key_event(&mut input, Key::W, true, false, false));
        assert!(input.was_pressed(Key::W) && input.is_down(Key::W));
        input.end_tick();
        assert!(!key_event(&mut input, Key::W, true, false, true));
        assert!(input.is_down(Key::W) && !input.was_pressed(Key::W));
        // Escape pressed here quits once, not on its repeats.
        assert!(key_event(&mut input, Key::Escape, true, false, false));
        assert!(!key_event(&mut input, Key::Escape, true, false, true));
    }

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
    fn the_fps_cap_sleeps_out_the_period() {
        let ms = Duration::from_millis;
        assert_eq!(
            fps_cap_sleep(ms(10), 30),
            Some(Duration::from_nanos(33_333_333) - ms(10))
        );
        assert_eq!(fps_cap_sleep(ms(40), 30), None);
        assert_eq!(fps_cap_sleep(Duration::from_nanos(33_333_333), 30), None);
        assert!(
            fps_cap_sleep(ms(0), 0).is_some(),
            "0 means 1 fps, not a panic"
        );
    }

    #[test]
    fn mouse_buttons_and_wheel_translate() {
        use winit::event::MouseButton as W;
        assert_eq!(translate_button(W::Left), Some(MouseButton::Left));
        assert_eq!(translate_button(W::Forward), Some(MouseButton::Forward));
        assert_eq!(translate_button(W::Other(9)), None);
        assert_eq!(
            wheel_notches(MouseScrollDelta::LineDelta(0.0, -1.0)),
            Vec2::new(0.0, -1.0)
        );
        let px = winit::dpi::PhysicalPosition::new(0.0, 80.0);
        assert_eq!(
            wheel_notches(MouseScrollDelta::PixelDelta(px)),
            Vec2::new(0.0, 2.0)
        );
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
