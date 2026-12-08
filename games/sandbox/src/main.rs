//! Sandbox: a scratch program for trying each engine piece as it is built.
//!
//! Right now (Phase 3) it:
//! 1. shows which everyday Rust lines allocate and which don't;
//! 2. runs 300 frames of fake game work on two threads (see `lib.rs`),
//!    counting heap allocations per frame: frame 0 sets things up, every
//!    later frame should make zero;
//! 3. prints frame statistics and exports a Perfetto trace, where the
//!    allocation counts appear as graphs next to the zones.
//!
//! Open `sandbox.pftrace` at <https://ui.perfetto.dev>.
//!
//! With `--features backtraces`, it also prints which call stacks allocated
//! during the frames.

use kiln::alloc::{AllocStats, CountingAlloc};
use kiln::trace;
use sandbox::Sandbox;
use std::fmt::Write as _;
use std::hint::black_box;

// Every heap allocation in this program goes through kiln's counting
// allocator. This line belongs in the binary, never in a library.
#[global_allocator]
static GLOBAL: CountingAlloc = CountingAlloc;

const FRAMES: usize = 300;

fn main() -> std::io::Result<()> {
    trace::set_thread_name("main");
    habits();

    let mut sandbox = Sandbox::new();
    // Room for every frame's counts, allocated before the loop.
    let mut per_frame: Vec<AllocStats> = Vec::with_capacity(FRAMES);
    #[cfg(feature = "backtraces")]
    kiln::alloc::backtraces::arm();
    for _ in 0..FRAMES {
        per_frame.push(sandbox.frame());
    }
    #[cfg(feature = "backtraces")]
    kiln::alloc::backtraces::disarm();

    println!(
        "\nkiln sandbox: {FRAMES} frames (heap: {} under kiln-alloc)",
        kiln::alloc::BASE_NAME
    );
    let first = per_frame[0];
    let rest = &per_frame[1..];
    let worst = rest.iter().map(|d| d.heap_requests()).max().unwrap_or(0);
    let bytes: u64 = rest.iter().map(|d| d.bytes_allocated).sum();
    println!(
        "  heap allocations  frame 0 (setup): {} ({} bytes)   frames 1-{}: worst {worst}, {bytes} bytes in total",
        first.heap_requests(),
        first.bytes_allocated,
        FRAMES - 1
    );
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
