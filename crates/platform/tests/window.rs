//! The failure policy (D46) through a real window and the real loop:
//! a resize every frame, a lost GPU rebuilt, mouse capture on and off, and
//! (on Windows) minimize and restore.
//!
//! It opens a window on the desktop for a few seconds, so it only runs when
//! asked: `KILN_WINDOW_TEST=1 cargo wtest -p kiln-platform --test window`
//! (Windows, the real GPU) or with `cargo test` in WSLg. Otherwise it
//! prints a note and passes. Runs without the test harness: winit's event
//! loop must own the main thread.

use kiln_math::LinearRgba;
use kiln_platform::{Frame, FrameHandler, WindowConfig};
use kiln_render::{FrameEncoder, Gpu, TargetFormat};
use std::time::{Duration, Instant};

/// Where the script is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Step {
    WarmUp,
    Resizing,
    LoseGpu,
    AwaitRebuild,
    Capture,
    Release,
    Minimize,
    AwaitMinimized,
    AwaitRestored,
    Done,
}

struct Script {
    step: Step,
    /// When the current step started (frame index, time).
    since: (u64, Instant),
    starts: u32,
    /// Frame times while resizing every frame.
    resize_dts: Vec<Duration>,
    /// Frames run while minimized, and how many of them had a target.
    minimized_frames: (u32, u32),
    /// Frames between the loss and the rebuilt GPU drawing again.
    rebuild: Option<(u64, Duration)>,
    /// What capturing did, if the window had focus.
    captured: Option<bool>,
    released: Option<bool>,
    log: Vec<String>,
}

impl Script {
    #[allow(clippy::disallowed_methods, reason = "a test times itself")]
    fn next(&mut self, f: &Frame<'_>, step: Step) {
        let line = format!("frame {}: {:?} -> {step:?}", f.index, self.step);
        eprintln!("  {line}");
        self.log.push(line);
        self.step = step;
        self.since = (f.index, Instant::now());
    }

    fn frames_in_step(&self, f: &Frame<'_>) -> u64 {
        f.index - self.since.0
    }
}

impl FrameHandler for Script {
    fn start(&mut self, _gpu: &Gpu, _format: TargetFormat) {
        self.starts += 1;
    }

    fn frame(&mut self, f: &mut Frame<'_>) {
        // Draw something (a clear), so the GPU really works each frame.
        if let (Some(gpu), Some(target)) = (f.gpu, f.target) {
            let mut e = FrameEncoder::new(gpu, None);
            drop(e.pass(target, Some(LinearRgba::rgb(0.1, 0.2, 0.3)), "clear"));
            e.submit();
        }
        let n = self.frames_in_step(f);
        if f.index.is_multiple_of(100) {
            eprintln!(
                "  frame {} {:?} size {:?} target {} gpu {}",
                f.index,
                self.step,
                f.window.size,
                f.target.is_some(),
                f.gpu.is_some()
            );
        }
        match self.step {
            Step::WarmUp if n >= 20 => self.next(f, Step::Resizing),
            Step::Resizing => {
                self.resize_dts.push(f.dt);
                let (w, h) = if n.is_multiple_of(2) {
                    (900, 500)
                } else {
                    (1000, 560)
                };
                f.request_size(w, h);
                if n >= 60 {
                    f.request_size(800, 450);
                    self.next(f, Step::LoseGpu);
                }
            }
            Step::LoseGpu if n >= 10 => {
                // After this frame's drawing, as a driver reset would.
                f.gpu.expect("a GPU").simulate_loss();
                self.next(f, Step::AwaitRebuild);
            }
            Step::AwaitRebuild => {
                if self.starts == 2 && f.target.is_some() {
                    self.rebuild = Some((n, self.since.1.elapsed()));
                    f.capture_mouse(true);
                    self.next(f, Step::Capture);
                } else if n > 600 {
                    self.next(f, Step::Done);
                }
            }
            Step::Capture if n >= 10 => {
                if f.window.focused {
                    self.captured = Some(f.window.mouse_captured);
                }
                f.capture_mouse(false);
                self.next(f, Step::Release);
            }
            Step::Release if n >= 10 => {
                if self.captured.is_some() {
                    self.released = Some(!f.window.mouse_captured);
                }
                // Wayland can't restore a minimized window (D46).
                let next = if cfg!(windows) {
                    Step::Minimize
                } else {
                    Step::Done
                };
                self.next(f, next);
            }
            Step::Minimize => {
                f.set_minimized(true);
                self.next(f, Step::AwaitMinimized);
            }
            Step::AwaitMinimized => {
                if f.window.minimized {
                    self.minimized_frames.0 += 1;
                    self.minimized_frames.1 += u32::from(f.target.is_some());
                    if self.since.1.elapsed() > Duration::from_millis(500) {
                        f.set_minimized(false);
                        self.next(f, Step::AwaitRestored);
                    }
                } else if self.since.1.elapsed() > Duration::from_secs(3) {
                    self.log.push("never minimized".into());
                    self.next(f, Step::Done);
                }
            }
            Step::AwaitRestored => {
                if !f.window.minimized && f.target.is_some() {
                    self.next(f, Step::Done);
                } else if self.since.1.elapsed() > Duration::from_secs(3) {
                    self.log.push("never restored".into());
                    self.next(f, Step::Done);
                }
            }
            Step::Done => f.quit(),
            _ => {}
        }
        if f.index > 3000 {
            self.log.push("gave up: frame 3000".into());
            f.quit();
        }
    }
}

#[allow(clippy::disallowed_methods, reason = "a test times itself")]
fn main() {
    if std::env::var_os("KILN_WINDOW_TEST").is_none() {
        println!("window: skipped (opens a window; set KILN_WINDOW_TEST=1 to run it)");
        return;
    }
    let mut script = Script {
        step: Step::WarmUp,
        since: (0, Instant::now()),
        starts: 0,
        resize_dts: Vec::with_capacity(64),
        minimized_frames: (0, 0),
        rebuild: None,
        captured: None,
        released: None,
        log: Vec::new(),
    };
    let config = WindowConfig {
        title: "kiln window test (closes by itself)".into(),
        ..WindowConfig::default()
    };
    let info = kiln_platform::run(config, &mut script).expect("the loop ran");
    for line in &script.log {
        println!("  {line}");
    }

    let mut dts = script.resize_dts.clone();
    dts.sort_unstable();
    let ms = |d: Duration| d.as_secs_f64() * 1e3;
    println!(
        "window: {} on {} ({})",
        info.frames, info.gpu, info.present_mode
    );
    println!(
        "  a resize every frame: {} frames, frame time p50 {:.2} ms, worst {:.2} ms",
        dts.len(),
        ms(dts[dts.len() / 2]),
        ms(dts[dts.len() - 1])
    );
    if let Some((frames, took)) = script.rebuild {
        println!(
            "  GPU lost and rebuilt: drawing again {frames} frames ({:.0} ms) later",
            ms(took)
        );
    }
    println!(
        "  mouse capture: {:?}, freed: {:?} (None: the window had no focus)",
        script.captured, script.released
    );
    if cfg!(windows) {
        println!(
            "  minimized: {} frames ran, {} of them with a target",
            script.minimized_frames.0, script.minimized_frames.1
        );
    }

    assert_eq!(script.step, Step::Done, "the script didn't finish");
    assert!(
        !script
            .log
            .iter()
            .any(|l| l.starts_with("never") || l.starts_with("gave up")),
        "{:#?}",
        script.log
    );
    assert_eq!(script.starts, 2, "start() once, then once after the loss");
    assert_eq!(info.gpu_rebuilds, 1);
    assert!(script.rebuild.is_some(), "the GPU wasn't rebuilt");
    assert_ne!(script.captured, Some(false), "capture failed with focus");
    assert_ne!(script.released, Some(false), "capture wasn't freed");
    if cfg!(windows) {
        assert!(
            script.minimized_frames.0 > 5,
            "frames stopped while minimized"
        );
        assert_eq!(script.minimized_frames.1, 0, "drew while minimized");
    }
    println!("window: ok");
}
