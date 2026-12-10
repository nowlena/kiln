//! Sandbox: a scratch program for trying each engine piece as it is built.
//!
//! Right now (Phase 7) it:
//! 1. shows which everyday Rust lines allocate and which don't;
//! 2. runs the sandbox game through `kiln::run`: fly through a 10×10 grid
//!    of spinning wireframe cubes (WASD, Q/E, Shift; click for mouse-look,
//!    Escape to free the mouse or quit; T for Phase 4's triangle swarm).
//!    The simulation runs 60 ticks a second at any frame rate, and frames
//!    draw between ticks (see `lib.rs`);
//! 3. shows the engine's debug overlay (F1): a frame-time graph with CPU
//!    and GPU lines, p50 / p99 / worst, a flame chart of the slowest frame
//!    of each second (F2 freezes it), allocations per frame by scope
//!    (kiln's own must be 0), draws and counters; and debug-draws boxes,
//!    labels and arrows round the cubes near the camera. F12 writes a
//!    Perfetto trace while it runs;
//! 4. reloads its shaders when you edit them: change a file in
//!    `crates/render/src/shaders/` while it runs;
//! 5. prints the GPU, ticks, frame timings and allocations at the end, and
//!    exports a Perfetto trace, with the GPU's own timings on a "GPU" track.
//!
//! Run it on Windows with `cargo win -p sandbox --profile fast` (or
//! `--release` for numbers you record). Open `sandbox.pftrace` at
//! <https://ui.perfetto.dev>.
//!
//! Environment variables:
//! - `KILN_UNCAPPED=1`: no vsync, as many frames as the GPU can draw;
//! - `KILN_MAX_FPS=30`: at most that many frames a second;
//! - `KILN_FRAMES=600`: close by itself after that many frames;
//! - `KILN_LOSE_GPU_AT=300`: destroy the GPU device after that frame, to
//!   watch it be rebuilt (D46);
//! - `KILN_OVERLAY=0`: start with the overlay hidden;
//! - `KILN_MSAA=0`: draw the scene without MSAA 4× (D78);
//! - `KILN_NO_FIRST_INSTANCE=1`: draw meshes batch by batch, as a GPU
//!   without `INDIRECT_FIRST_INSTANCE` must (D85);
//! - `KILN_SHADER_RELOAD=0`: don't watch the shader files;
//! - `KILN_ASSETS=<folder or pack>`: show the demo models baked from
//!   `games/sandbox/assets/` (`kiln-bake games/sandbox/assets <folder>`;
//!   on Windows give a Windows path). With `kiln-bake --watch`, saving a
//!   source file changes the running sandbox (D105), and gives it its
//!   music (M);
//! - `KILN_AUDIO=0`: open no sound device (everything runs silently);
//! - `WGPU_BACKEND=vulkan` (or `dx12`, `gl`): pick the graphics API.
//!
//! With `--features backtraces`, it also prints which call stacks allocated
//! during the frames (kiln's own allocations only).

use kiln::alloc::{AllocStats, CountingAlloc};
use kiln::trace;
use sandbox::{AllocSummary, Sandbox};
use std::fmt::Write as _;
use std::hint::black_box;

// Every heap allocation in this program goes through kiln's counting
// allocator. This line belongs in the binary, never in a library.
#[global_allocator]
static GLOBAL: CountingAlloc = CountingAlloc;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    trace::set_thread_name("main");
    habits();

    let mut game = Sandbox::new();
    // The demo models (Phase 11), from a baked folder or pack.
    if let Some(path) = std::env::var_os("KILN_ASSETS")
        && let Err(e) = game.open_assets(std::path::Path::new(&path))
    {
        eprintln!("kiln: no demo models: {e}");
    }
    game.lose_gpu_at = std::env::var("KILN_LOSE_GPU_AT")
        .ok()
        .and_then(|s| s.parse().ok());
    #[cfg(feature = "backtraces")]
    kiln::alloc::backtraces::arm();
    let config = sandbox::config().with_env();
    let rate = u128::from(config.ticks_per_second);
    let run = kiln::run(config, &mut game)?;
    #[cfg(feature = "backtraces")]
    kiln::alloc::backtraces::disarm();

    let info = &run.platform;
    println!("\nkiln sandbox: {} frames", info.frames);
    println!("  GPU         {}", info.gpu);
    println!("  surface     {}, {}", info.format, info.present_mode);
    let secs = run.elapsed.as_secs_f64();
    // The clock owes `elapsed × rate` ticks; it runs the whole ones (D45).
    // Paused time owes nothing, and neither do F10's steps (D90).
    let owed = (run.elapsed - run.paused).as_nanos() * rate;
    let timed = run.ticks - run.ticks_stepped;
    println!(
        "  ticks       {} run ({} stepped) + {} dropped in {:.3} s; {rate}/s owes {}.{:02}: {}",
        run.ticks,
        run.ticks_stepped,
        run.ticks_dropped,
        secs,
        owed / 1_000_000_000,
        owed % 1_000_000_000 / 10_000_000,
        if u128::from(timed + run.ticks_dropped) == owed / 1_000_000_000 {
            "exact"
        } else {
            "MISMATCH"
        }
    );
    println!(
        "  frames      {:.1} a second; GPU rebuilt {} times",
        info.frames as f64 / secs,
        info.gpu_rebuilds
    );
    let cam = game.camera().position;
    println!(
        "  camera      ({:.2}, {:.2}, {:.2}) at the end",
        cam.x, cam.y, cam.z
    );
    let a = game.allocs;
    println!(
        "  heap allocations per frame, after {} warm-up frames (heap: {} under kiln-alloc):",
        AllocSummary::WARM_UP,
        kiln::alloc::BASE_NAME
    );
    println!(
        "    kiln       worst {}{}",
        a.kiln_worst,
        if info.gpu_rebuilds > 0 {
            "  (rebuilding the GPU allocates, D46)"
        } else {
            ""
        }
    );
    println!(
        "    renderer   {}-{}  (wgpu, D22)",
        a.renderer.0, a.renderer.1
    );
    println!("    platform   {}-{}  (winit)", a.platform.0, a.platform.1);
    let now = kiln::alloc::stats();
    println!(
        "  live heap {:.1} MB   peak {:.1} MB",
        now.live_bytes as f64 / 1e6,
        now.peak_live_bytes as f64 / 1e6
    );

    let s = trace::frame_stats();
    println!(
        "  frame time  p50 {:.3} ms   p99 {:.3} ms   worst {:.3} ms   (dropped zones: {}, counters: {})",
        s.p50_ms, s.p99_ms, s.worst_ms, s.dropped_zones, s.dropped_counters
    );
    println!(
        "  cpu time    p50 {:.3} ms   p99 {:.3} ms   worst {:.3} ms   (the frame without its waits)",
        s.cpu.p50_ms, s.cpu.p99_ms, s.cpu.worst_ms
    );
    if s.gpu_frames > 0 {
        println!(
            "  gpu time    p50 {:.3} ms   p99 {:.3} ms   worst {:.3} ms",
            s.gpu.p50_ms, s.gpu.p99_ms, s.gpu.worst_ms
        );
    }
    let mut zones = Vec::new();
    trace::last_frame_zones(&mut zones);
    // Grouped by thread, not sorted (D52): sort for a readable list.
    zones.sort_unstable_by_key(|z| (z.thread, z.start_ns, z.depth));
    println!("  last frame:");
    for z in &zones {
        println!(
            "    thread {}  {:indent$}{:<20} {:>9.1} µs",
            z.thread,
            "",
            z.name,
            z.dur_ns as f64 / 1000.0,
            indent = usize::from(z.depth) * 2
        );
    }

    #[cfg(feature = "backtraces")]
    print!(
        "\nWho allocated during the frames:\n{}",
        kiln::alloc::backtraces::report()
    );

    trace::export_perfetto("sandbox.pftrace")?;
    println!("  wrote sandbox.pftrace: open it at https://ui.perfetto.dev");
    Ok(())
}

/// Heap allocations and frees the calling thread makes while running `f`.
fn count(f: impl FnOnce()) -> AllocStats {
    let before = kiln::alloc::thread_stats();
    f();
    kiln::alloc::thread_stats().since(before)
}

/// Prints which everyday lines allocate: the habit Phase 3 is about.
fn habits() {
    const N: u32 = 1000;
    println!("Allocation habits ({N} loop iterations each):");
    let show = |what: &str, d: AllocStats| {
        println!(
            "  {what:<48} {:>5} allocations  {:>8} bytes",
            d.heap_requests(),
            d.bytes_allocated
        );
    };

    show(
        "a new Vec each time: (0..100).collect()",
        count(|| {
            for _ in 0..N {
                let v: Vec<i32> = (0..100).collect();
                black_box(v);
            }
        }),
    );
    let mut v: Vec<i32> = Vec::with_capacity(100);
    show(
        "one Vec, reused: v.clear(); v.extend(0..100)",
        count(|| {
            for _ in 0..N {
                v.clear();
                v.extend(0..100);
                black_box(&v);
            }
        }),
    );
    show(
        "format!(\"score: {n}\")",
        count(|| {
            for n in 0..N {
                black_box(format!("score: {n}"));
            }
        }),
    );
    let mut s = String::with_capacity(32);
    show(
        "one String, reused: s.clear(); write!(s, ...)",
        count(|| {
            for n in 0..N {
                s.clear();
                let _ = write!(s, "score: {n}");
                black_box(&s);
            }
        }),
    );
    let mut grown: Vec<u64> = Vec::new();
    show(
        "push onto an empty Vec (grows as it goes)",
        count(|| {
            for n in 0..N {
                grown.push(u64::from(n));
            }
        }),
    );
}
