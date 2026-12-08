//! End-to-end: the sandbox's real frame loop, both threads, profiling and
//! allocation counters included, makes zero heap allocations per frame once
//! warmed up (docs/DECISIONS.md D19). A change that makes some frame code
//! allocate fails `cargo test` here, with the frame and the counts.

use kiln::alloc::CountingAlloc;
use sandbox::Sandbox;

#[global_allocator]
static GLOBAL: CountingAlloc = CountingAlloc;

/// Frames allowed to allocate while things are set up (thread registration,
/// trace buffers, the channels' first use).
const WARM_UP: usize = 2;
const CHECKED: usize = 200;

fn main() {
    let mut sandbox = Sandbox::new();
    let warm_up: u64 = (0..WARM_UP).map(|_| sandbox.frame().heap_requests()).sum();
    assert!(warm_up > 0, "nothing counted: is CountingAlloc installed?");

    for i in WARM_UP..WARM_UP + CHECKED {
        let d = sandbox.frame();
        assert!(
            d.heap_requests() == 0 && d.frees == 0,
            "frame {i} touched the heap: {d:?}\n\
             rerun the sandbox with `--features backtraces` to see who"
        );
    }
    println!("zero_alloc: ok ({CHECKED} frames, 0 heap allocations; warm-up made {warm_up})");
}
