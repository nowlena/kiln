//! What the loop itself costs per frame, with a game that does nothing.
//! Run with `cargo bench -p kiln-runtime`.
//!
//! Each case runs many frames through `Runner` (as the platform would,
//! with no window and no GPU) and reports the best time per frame. It is
//! the engine's overhead around a game: folding input, the clock, the
//! action bindings, and the `dyn Game` calls (D44, D45, D47).

use kiln_input::{Action, Axis, InputState, Key};
use kiln_platform::{Frame, FrameHandler, WindowState};
use kiln_render::{Gpu, TargetFormat};
use kiln_runtime::{Config, FixedClock, Game, RenderCtx, Runner, UpdateCtx};
use std::hint::black_box;
use std::time::{Duration, Instant};

fn bench(name: &str, ops: usize, mut f: impl FnMut()) {
    let mut best = f64::MAX;
    for _ in 0..25 {
        #[allow(clippy::disallowed_methods, reason = "a benchmark times itself")]
        let t = Instant::now();
        f();
        best = best.min(t.elapsed().as_secs_f64());
    }
    #[allow(clippy::cast_precision_loss, reason = "op counts are small")]
    let ns = best * 1e9 / ops as f64;
    println!("  {name:<52} {ns:>8.1} ns/op");
}

/// Reads its input and actions, nothing more.
struct Idle(u64);

impl Game for Idle {
    fn setup_gpu(&mut self, _gpu: &Gpu, _format: TargetFormat) {}
    fn reset(&mut self, _seed: u64) {
        self.0 = 0;
    }
    fn update(&mut self, ctx: &mut UpdateCtx<'_>) {
        self.0 += u64::from(ctx.actions.is_down(Action(0)));
        self.0 += u64::from(ctx.input.is_down(Key::W));
    }
    fn render(&mut self, _ctx: &mut RenderCtx<'_>) {}
}

fn main() {
    const FRAMES: usize = 10_000;
    println!("kiln-runtime benchmarks (release, this machine's CPU)");

    let mut clock = FixedClock::new(60, 8);
    bench("FixedClock::advance (144 Hz frames)", FRAMES, || {
        for _ in 0..FRAMES {
            black_box(clock.advance(black_box(Duration::from_nanos(6_944_444))));
        }
    });

    // 24 bindings: about what a game has.
    let mut config = Config::default();
    for i in 0..18u8 {
        config.actions.bind(Action(i), Key::ALL[usize::from(i) * 3]);
    }
    for i in 0..6u8 {
        config.actions.bind_axis(
            Axis(i),
            Key::ALL[usize::from(i) * 2 + 1],
            Key::ALL[usize::from(i) * 2 + 60],
        );
    }
    let mut input = InputState::default();
    input.key_event(Key::W, true);
    let window = WindowState::new(1280, 720);
    for (label, dt) in [
        ("Runner::frame, 60 Hz (one tick a frame)", 16_666_667u64),
        ("Runner::frame, 144 Hz (0 or 1 ticks)", 6_944_444),
        ("Runner::frame, 30 Hz (two ticks a frame)", 33_333_334),
    ] {
        let mut game = Idle(0);
        let mut runner = Runner::new(&config, &mut game);
        let mut i = 0;
        bench(label, FRAMES, || {
            for _ in 0..FRAMES {
                let mut f = Frame::headless(
                    black_box(&input),
                    None,
                    None,
                    window,
                    Duration::from_nanos(dt),
                    i,
                );
                runner.frame(&mut f);
                i += 1;
            }
        });
        drop(runner);
        black_box(game.0);
    }
}
