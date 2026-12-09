//! Jobs make no heap allocations once the pool has started: not on the
//! caller, not on the workers, not when they sleep and wake (D66). Counts
//! the whole process, so it runs without the test harness (whose own
//! threads allocate).

use kiln_alloc::CountingAlloc;
use kiln_jobs::{Jobs, JobsConfig};
use std::time::Duration;

#[global_allocator]
static GLOBAL: CountingAlloc = CountingAlloc;

fn main() {
    let jobs = Jobs::new(&JobsConfig {
        workers: Some(7),
        ..JobsConfig::default()
    });
    let mut items = vec![1.0f32; 100_000];
    let mut out = vec![0.0f32; items.len()];
    let mut work = |round: u32| {
        jobs.for_each(&mut items, |x| *x = *x * 0.999 + 0.001);
        jobs.map_into(&items, &mut out, |&x| x * 2.0);
        jobs.for_each_chunk(&mut out, 1000, |job, c| {
            let mut scratch = job.arena.vec_with_capacity(c.len());
            scratch.extend_from_slice(c);
            scratch.sort_unstable_by(f32::total_cmp);
            c[0] = scratch[0];
        });
        let s = jobs.reduce(&items, 4096, 0.0f32, |_, c| c.iter().sum(), |a, b| a + b);
        std::hint::black_box(s);
        if round.is_multiple_of(10) {
            // Long enough that every worker goes idle, flushes and sleeps.
            std::thread::sleep(Duration::from_millis(2));
        }
    };
    // Warm up: the first wake and park of each thread, the panic slot.
    for r in 0..20 {
        work(r);
    }
    let before = kiln_alloc::stats();
    for r in 0..500 {
        work(r);
    }
    let d = kiln_alloc::stats().since(before);
    assert!(
        d.heap_requests() == 0 && d.frees == 0,
        "the pool touched the heap: {d:?}"
    );
    let s = jobs.stats();
    assert!(s.wakes > 0 && s.worker_chunks > 0, "{s:?}");
    println!(
        "jobs zero_alloc: ok (2,000 jobs, {} chunks, {} by workers, {} wakes: 0 allocations)",
        s.chunks, s.worker_chunks, s.wakes
    );
}
