//! End-to-end: the sandbox's real frames, run by the engine's real loop
//! (`kiln_runtime::Runner`: fixed ticks, input, actions), with both
//! threads, profiling, allocation counters, and GPU drawing into an
//! offscreen target, make zero heap allocations of kiln's own once warmed
//! up (docs/DECISIONS.md D19),
//! and wgpu's own allocations stay steady (D22): no leak, no growth, only
//! the odd blip.
//!
//! A change that makes frame code allocate fails `cargo test` here, with the
//! frame and the counts.
//!
//! Needs a GPU, but a software one is enough (llvmpipe, WARP). With none at
//! all it checks the frames without drawing, unless `KILN_REQUIRE_GPU=1`.

use kiln::alloc::{CountingAlloc, Scope};
use kiln::input::{InputState, Key};
use kiln::math::Vec2;
use kiln::platform::{AllocCounters, Frame, FrameHandler, WindowState};
use kiln::render::{Gpu, Offscreen};
use kiln::runtime::Runner;
use sandbox::{AllocSummary, Sandbox};
use std::time::Duration;

#[global_allocator]
static GLOBAL: CountingAlloc = CountingAlloc;

const CHECKED: u64 = 200;
/// wgpu's own allocations per frame must stay under this (D22 measured
/// 36–104 in a window; offscreen with one draw it is fewer).
const RENDERER_BUDGET: u64 = 150;

fn main() {
    let before = kiln::alloc::stats().allocs;
    std::hint::black_box(Box::new(1u8));
    assert!(
        kiln::alloc::stats().allocs > before,
        "nothing counted: is CountingAlloc installed?"
    );
    let gpu = match Gpu::headless() {
        Ok(g) => Some(g),
        Err(e) if std::env::var_os("KILN_REQUIRE_GPU").is_none() => {
            println!("zero_alloc: no GPU ({e}); checking the frames without drawing");
            None
        }
        Err(e) => panic!("KILN_REQUIRE_GPU is set, but {e}"),
    };
    let target = gpu.as_ref().map(|g| Offscreen::new(g, 1280, 720));
    let mut sandbox = Sandbox::new();
    // The swarm too, so every renderer draws.
    sandbox.show_triangles(true);
    let config = sandbox::config();
    let mut runner = Runner::new(&config, &mut sandbox);
    if let (Some(g), Some(t)) = (&gpu, &target) {
        runner.start(g, t.format());
    }
    // Flying forward and looking around, with the mouse captured.
    let mut input = InputState::default();
    input.key_event(Key::W, true);
    input.key_event(Key::ShiftLeft, true);
    let mut window = WindowState::new(1280, 720);
    window.mouse_captured = true;
    // A 144 Hz screen: frames run 0 or 1 ticks.
    let dt = Duration::from_nanos(6_944_444);
    let mut counters = AllocCounters::new();
    let mut summary = AllocSummary::default();
    let mut warm_up = 0;
    let mut last = kiln::alloc::ScopedStats::default();
    // wgpu's allocations in each checked frame (an array: no allocation).
    let mut renderer = [0u64; CHECKED as usize];

    for i in 0..AllocSummary::WARM_UP + CHECKED {
        // Looking up and down only, so the level path stays straight.
        input.add_motion(Vec2::new(0.0, -1.0));
        {
            let t = target.as_ref().map(Offscreen::target);
            let mut frame = Frame::headless(&input, gpu.as_ref(), t, window, dt, i);
            // The overlay prints the counts, as in the real loop.
            frame.allocs = last;
            runner.frame(&mut frame);
        }
        input.end_tick();
        if let Some(g) = &gpu {
            // Stands in for the vsync wait: the GPU finishes the frame.
            g.wait_idle();
        }
        let d = counters.end_frame();
        last = d;
        summary.add(i + 1, &d);
        if let Some(slot) = i
            .checked_sub(AllocSummary::WARM_UP)
            .and_then(|j| renderer.get_mut(j as usize))
        {
            *slot = d.scope(Scope::Renderer).heap_requests();
        }
        if i < AllocSummary::WARM_UP {
            warm_up += d.scope(Scope::Kiln).heap_requests();
            continue;
        }
        let kiln = d.scope(Scope::Kiln);
        assert!(
            kiln.heap_requests() == 0 && kiln.frees == 0,
            "frame {i}: kiln's own code touched the heap: {kiln:?}\n\
             rerun the sandbox with `--features backtraces` to see who"
        );
    }
    let ticks = runner.clock().ticks();
    drop(runner);
    // Exactly the whole ticks in the frames' total time (D45).
    let frames = AllocSummary::WARM_UP + CHECKED;
    let expected = u128::from(frames) * dt.as_nanos() * 60 / 1_000_000_000;
    assert_eq!(u128::from(ticks), expected);
    // Each tick flew 24 m/s × 1/60 s on the level, whichever way it faced.
    let start = kiln::math::Vec3::new(0.0, 3.0, 28.0);
    let flown = (sandbox.camera().position - start).length();
    #[allow(clippy::cast_precision_loss, reason = "a small count")]
    let want = ticks as f32 * 24.0 / 60.0;
    assert!(
        (flown - want).abs() < 0.01,
        "flew {flown} m in {ticks} ticks, expected {want}"
    );
    let (low, high) = summary.renderer;
    if gpu.is_some() {
        assert!(
            high <= RENDERER_BUDGET,
            "wgpu made up to {high} allocations in a frame, over the budget of {RENDERER_BUDGET}"
        );
        // Steady: no growth from the first half of the run to the second
        // (a leak or a per-frame growth would show), and almost every frame
        // makes the usual number. wgpu's housekeeping adds the odd blip:
        // measured on Windows, one extra allocation every 31 frames and a
        // one-off +4 around frame 30.
        let mut sorted = renderer;
        let (first, second) = sorted.split_at_mut(renderer.len() / 2);
        first.sort_unstable();
        second.sort_unstable();
        let (m1, m2) = (first[first.len() / 2], second[second.len() / 2]);
        assert!(
            m2 <= m1,
            "wgpu's typical allocations per frame grew from {m1} to {m2}"
        );
        let unusual = renderer.iter().filter(|&&n| n.abs_diff(m1) > 2).count();
        assert!(
            unusual * 20 <= renderer.len(),
            "{unusual} of {CHECKED} frames made an unusual number of wgpu allocations \
             (typical {m1}, range {low}-{high})"
        );
    }
    println!(
        "zero_alloc: ok ({CHECKED} frames, {ticks} ticks: kiln 0 allocations, renderer \
         {low}-{high} per frame; warm-up made {warm_up}){}",
        gpu.as_ref()
            .map_or(String::new(), |g| format!(" on {}", g.info()))
    );
}
