//! End-to-end: the sandbox's real frames, run by the engine's real loop
//! (`kiln_runtime::Runner`: fixed ticks, input, actions), with the job
//! pool's workers running the crowd and the fake work (Phase 9),
//! profiling, allocation counters, the debug overlay shown and debug draw
//! from the main thread and the workers (Phase 7), an F12 trace export mid-run,
//! and GPU drawing into an offscreen target, make zero heap allocations of
//! kiln's own once warmed up (docs/DECISIONS.md D19, D55),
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
use std::path::PathBuf;
use std::time::Duration;

#[global_allocator]
static GLOBAL: CountingAlloc = CountingAlloc;

const CHECKED: u64 = 200;
/// The frame F12 is pressed in.
const EXPORT_AT: u64 = 100;
/// wgpu's own allocations per frame must stay under this (D22 measured
/// 36–104 in a window). They grow with the passes a frame has: Phase 10
/// added the cull pass, the scene's targets, the tonemap pass and wgpu's
/// own check of the indirect draws (measured 182 here on llvmpipe).
const RENDERER_BUDGET: u64 = 260;
/// The frames C is pressed in: the crowd is drawn between them.
const CROWD_FRAMES: (u64, u64) = (40, 52);
/// Cubes in the field for this test: llvmpipe is a CPU, and the
/// allocation counts don't depend on how many there are.
const FIELD: usize = 4_000;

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
    sandbox.set_field(FIELD);
    // The sandbox's own config: the overlay is shown.
    // A fixed seed: the same crowd round the walking character each run.
    let mut config = sandbox::config();
    config.seed = Some(0x5EED);
    assert!(config.overlay);
    let mut runner = Runner::new(&config, &mut sandbox);
    // Where there is a sound device (Windows) its callback runs too, and
    // is counted, but nothing is heard.
    runner.audio_mut().set_master_volume(0.0);
    let export_dir: PathBuf = std::env::temp_dir();
    runner.overlay_mut().set_export_dir(&export_dir);
    if let (Some(g), Some(t)) = (&gpu, &target) {
        runner.start(g, t.format());
    }
    // Flying forward and looking around, with the mouse captured; then
    // walking (V).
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
    let mut draws = [0u32; CHECKED as usize];

    for i in 0..AllocSummary::WARM_UP + CHECKED {
        // Looking up and down only, so the level path stays straight.
        input.add_motion(Vec2::new(0.0, -1.0));
        // F12: the runtime takes it (the game never sees it) and exports
        // the trace on a thread, allocating only in `Scope::Dev` (D54).
        input.key_event(Key::F12, i == EXPORT_AT);
        // C: the crowd is shown for a while, so 100,000 instances are
        // rewritten on the pool and re-sent every frame (D84), then hidden
        // again. (Not for the whole run: llvmpipe draws them slowly.)
        input.key_event(Key::C, i == CROWD_FRAMES.0 || i == CROWD_FRAMES.1);
        // V: the character walks (Phase 13: the mover against the course
        // and the crowd's grid, and their debug shapes) from early on.
        input.key_event(Key::V, i == 2);
        // Sound (Phase 14): B fires ten shots a second from early on;
        // Space jumps now and then (a chirp, then a thump); M toggles the
        // music. Every tick plays or moves something (the towers' hums).
        input.key_event(Key::B, i >= 3);
        input.key_event(Key::Space, i % 90 < 3);
        input.key_event(Key::M, i == 40);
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
            draws[(i - AllocSummary::WARM_UP) as usize] = runner.last_draws().draws;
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
    let audio = runner.audio().stats();
    assert_eq!(
        (audio.dropped, audio.silent_plays),
        (0, 0),
        "every sound command arrived: {audio:?}"
    );
    // The overlay's graph has every frame (each frame records the one
    // before it), and where the GPU can time itself, GPU times reached
    // their frames.
    let history: Vec<_> = runner.overlay().history().collect();
    let recorded = (AllocSummary::WARM_UP + CHECKED - 1) as usize;
    assert_eq!(history.len(), kiln::debug::GRAPH_FRAMES.min(recorded));
    if gpu.as_ref().is_some_and(Gpu::can_time_gpu) {
        let timed = history.iter().filter(|s| s.gpu_ms.is_some()).count();
        assert!(
            timed * 10 >= history.len() * 9,
            "{timed} of {} frames have GPU times",
            history.len()
        );
    }
    // The export finishes on its thread; the next frames take it in.
    let mut waited = 0;
    while runner.overlay().exporting() && waited < 500 {
        std::thread::sleep(Duration::from_millis(10));
        let mut frame = Frame::headless(&input, None, None, window, dt, 0);
        runner.frame(&mut frame);
        counters.end_frame();
        waited += 1;
    }
    let file = runner
        .overlay()
        .last_export()
        .expect("F12 wrote no trace")
        .to_owned();
    assert!(file.starts_with(std::path::absolute(&export_dir).unwrap()));
    let bytes = std::fs::metadata(&file).map_or(0, |m| m.len());
    assert!(bytes > 10_000, "{} is only {bytes} bytes", file.display());
    let _ = std::fs::remove_file(&file);
    drop(runner);
    if gpu.is_some() {
        // The meshes drew, and the GPU's counts came back (D74).
        let stats = sandbox.mesh_stats();
        // The ground, the field, the course's boxes, the character, the crowd.
        let blocks = sandbox::course::blocks().iter().filter(|b| b.drawn).count();
        assert_eq!(
            stats.instances as usize,
            1 + FIELD + blocks + 1 + sandbox::MONSTERS
        );
        assert!(stats.visible > 0 && stats.triangles > 0, "{stats:?}");
        assert_eq!(stats.batches, 3, "cubes, the crowd's balls, the ground");
    }
    // Exactly the whole ticks in the frames' total time (D45).
    let frames = AllocSummary::WARM_UP + CHECKED;
    let expected = u128::from(frames) * dt.as_nanos() * 60 / 1_000_000_000;
    assert_eq!(u128::from(ticks), expected);
    // From the third frame the character ran north (W + Shift: 9 m/s)
    // from the start; monsters in the way may slow it, never speed it.
    assert!(sandbox.walking());
    let walked = sandbox::course::START.z - sandbox.player().position.z;
    #[allow(clippy::cast_precision_loss, reason = "a small count")]
    let most = ticks as f32 * sandbox::course::SPEED.1 / 60.0;
    assert!(
        walked <= most + 0.01 && walked > most * 0.5,
        "walked {walked} m in {ticks} ticks, at most {most}"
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
        // Within the drift upload sizes make (below): the walking
        // character's debug shapes vary with what is near it. A leak would
        // grow every frame.
        assert!(
            m2 <= m1 + 4,
            "wgpu's typical allocations per frame grew from {m1} to {m2}"
        );
        // wgpu's count also moves with how much a frame uploads (its
        // buffer-range tracking): 3 fewer while the sandbox's debug boxes
        // and labels come and go as it flies past cubes (D55).
        let unusual = renderer.iter().filter(|&&n| n.abs_diff(m1) > 4).count();
        // Every frame drew the same: the game's 3 draws, the debug shapes
        // and the overlay's panels, counted by `Pass` (D52).
        assert!(
            draws[0] >= 6 && draws.iter().all(|&d| d == draws[0]),
            "{draws:?}"
        );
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
