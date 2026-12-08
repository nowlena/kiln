//! End-to-end: the sandbox's real frames (both threads, profiling,
//! allocation counters, and GPU drawing into an offscreen target) make zero
//! heap allocations of kiln's own once warmed up (docs/DECISIONS.md D19),
//! and wgpu's own allocations stay steady (D22): no leak, no growth.
//!
//! A change that makes frame code allocate fails `cargo test` here, with the
//! frame and the counts.
//!
//! Needs a GPU, but a software one is enough (llvmpipe, WARP). With none at
//! all it checks the frames without drawing, unless `KILN_REQUIRE_GPU=1`.

use kiln::alloc::{CountingAlloc, Scope};
use kiln::input::InputState;
use kiln::platform::AllocCounters;
use kiln::render::{Gpu, Offscreen};
use sandbox::{AllocSummary, Sandbox};

#[global_allocator]
static GLOBAL: CountingAlloc = CountingAlloc;

const CHECKED: u64 = 200;
/// wgpu's own allocations per frame must stay under this (D22 measured
/// 36–104 in a window; offscreen with one draw it is fewer).
const RENDERER_BUDGET: u64 = 150;

fn main() {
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
    if let (Some(g), Some(t)) = (&gpu, &target) {
        sandbox.start(g, t.format());
    }
    let input = InputState::default();
    let mut counters = AllocCounters::new();
    let mut summary = AllocSummary::default();
    let mut warm_up = 0;

    for i in 0..AllocSummary::WARM_UP + CHECKED {
        sandbox.update(&input, 1.0 / 60.0);
        if let (Some(g), Some(t)) = (&gpu, &target) {
            sandbox.draw(g, t.target());
            // Stands in for the vsync wait: the GPU finishes the frame.
            g.wait_idle();
        }
        let d = counters.end_frame();
        summary.add(i, &d);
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
    assert!(warm_up > 0, "nothing counted: is CountingAlloc installed?");
    let (low, high) = summary.renderer;
    if gpu.is_some() {
        assert!(
            high <= RENDERER_BUDGET,
            "wgpu made up to {high} allocations in a frame, over the budget of {RENDERER_BUDGET}"
        );
        // Steady: the same few allocations every frame. A leak or a
        // per-frame growth would widen this.
        assert!(
            high - low <= 2,
            "wgpu's allocations per frame vary from {low} to {high}"
        );
    }
    println!(
        "zero_alloc: ok ({CHECKED} frames: kiln 0 allocations, renderer {low}-{high} per frame; \
         warm-up made {warm_up}){}",
        gpu.as_ref()
            .map_or(String::new(), |g| format!(" on {}", g.info()))
    );
}
