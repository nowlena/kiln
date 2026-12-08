//! Sandbox: a scratch program for trying each engine piece as it is built.
//!
//! Right now (Phase 5) it:
//! 1. shows which everyday Rust lines allocate and which don't;
//! 2. opens a window and runs frames until you press Escape: fake game work
//!    on two threads (see `lib.rs`), a drifting background, a few thousand
//!    spinning triangles (Up / Down: twice as many / half), and a spinning
//!    wireframe cube;
//! 3. draws an overlay with live numbers: frame time, GPU time, allocations
//!    per frame by scope (kiln's own must be 0) and a frame-time graph;
//! 4. reloads its shaders when you edit them: change a file in
//!    `crates/render/src/shaders/` while it runs;
//! 5. prints the GPU, the frame timings and the allocations at the end, and
//!    exports a Perfetto trace, with the GPU's own timings on a "GPU" track.
//!
//! Run it on Windows with `cargo win -p sandbox --profile fast` (or
//! `--release` for numbers you record). Open `sandbox.pftrace` at
//! <https://ui.perfetto.dev>.
//!
//! Environment variables:
//! - `KILN_UNCAPPED=1`: no vsync, as many frames as the GPU can draw;
//! - `KILN_FRAMES=600`: close by itself after that many frames;
//! - `KILN_SHADER_RELOAD=0`: don't watch the shader files;
//! - `WGPU_BACKEND=vulkan` (or `dx12`, `gl`): pick the graphics API.
//!
//! With `--features backtraces`, it also prints which call stacks allocated
//! during the frames (kiln's own allocations only).

use kiln::alloc::{AllocStats, CountingAlloc};
use kiln::platform::WindowConfig;
use kiln::render::{PresentMode, SurfaceSettings};
use kiln::trace;
use sandbox::{AllocSummary, Sandbox, Windowed};
use std::fmt::Write as _;
use std::hint::black_box;

// Every heap allocation in this program goes through kiln's counting
// allocator. This line belongs in the binary, never in a library.
#[global_allocator]
static GLOBAL: CountingAlloc = CountingAlloc;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    trace::set_thread_name("main");
    habits();

    let uncapped = std::env::var_os("KILN_UNCAPPED").is_some();
    let config = WindowConfig {
        title: "kiln sandbox (Up/Down: more/fewer triangles, Esc: quit)".into(),
        surface: SurfaceSettings {
            present_mode: if uncapped {
                PresentMode::Uncapped
            } else {
                PresentMode::Vsync
            },
            ..SurfaceSettings::default()
        },
        ..WindowConfig::default()
    };
    let mut app = Windowed {
        sandbox: Sandbox::new(),
        allocs: AllocSummary::default(),
    };
    app.sandbox.max_frames = std::env::var("KILN_FRAMES")
        .ok()
        .and_then(|s| s.parse().ok());
    #[cfg(feature = "backtraces")]
    kiln::alloc::backtraces::arm();
    let info = kiln::platform::run(config, &mut app)?;
    #[cfg(feature = "backtraces")]
    kiln::alloc::backtraces::disarm();

    println!("\nkiln sandbox: {} frames", info.frames);
    println!("  GPU         {}", info.gpu);
    println!("  surface     {}, {}", info.format, info.present_mode);
    println!(
        "  triangles   {} at the end (one instanced draw)",
        app.sandbox.triangle_count()
    );
    let a = app.allocs;
    println!(
        "  heap allocations per frame, after {} warm-up frames (heap: {} under kiln-alloc):",
        AllocSummary::WARM_UP,
        kiln::alloc::BASE_NAME
    );
    println!("    kiln       worst {}", a.kiln_worst);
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
        "  frame time  p50 {:.3} ms   p99 {:.3} ms   worst {:.3} ms   (dropped zones: {})",
        s.p50_ms, s.p99_ms, s.worst_ms, s.dropped_zones
    );
    let mut zones = Vec::new();
    trace::last_frame_zones(&mut zones);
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
