//! Stress test (D68): many jobs of random shape back to back, with random
//! panics, on pools of several sizes, each result checked. Also runs under
//! Miri, smaller, over several thread schedules:
//! `cargo +nightly miri test -p kiln-jobs --test stress -- -Zmiri-many-seeds=0..8`
//! (the flag goes in `MIRIFLAGS`; see `docs/DECISIONS.md` D72).

use kiln_jobs::{Jobs, JobsConfig, chunk_count};
use kiln_math::Rng;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicU32, Ordering::Relaxed};
use std::time::Duration;

fn rounds() -> usize {
    if cfg!(miri) { 40 } else { 20_000 }
}

#[test]
fn random_jobs_back_to_back() {
    let mut rng = Rng::new(0x57_8E55);
    for workers in [1usize, 3, 7] {
        let jobs = Jobs::new(&JobsConfig {
            workers: Some(workers),
            // Short spins, so the workers fall asleep between some jobs
            // and the wake path is exercised too.
            spin: Duration::from_micros(u64::from(rng.below(20))),
            worker_arena: 16 * 1024,
            caller_arena: 16 * 1024,
            ..JobsConfig::default()
        });
        let max = if cfg!(miri) { 40 } else { 3_000 };
        let mut items: Vec<u32> = Vec::with_capacity(max);
        let mut out: Vec<u64> = Vec::with_capacity(max);
        for round in 0..rounds() {
            let n = rng.below(max as u32) as usize;
            let size = 1 + rng.below(if cfg!(miri) { 8 } else { 400 }) as usize;
            items.clear();
            items.extend((0..n as u32).map(|i| i ^ round as u32));
            match rng.below(4) {
                0 => {
                    jobs.for_each_chunk(&mut items, size, |job, c| {
                        let scratch = job.arena.alloc_slice_copy(c);
                        for (x, s) in c.iter_mut().zip(scratch.iter()) {
                            *x = s.wrapping_mul(3);
                        }
                    });
                    assert!(
                        items
                            .iter()
                            .enumerate()
                            .all(|(i, &x)| x == (i as u32 ^ round as u32).wrapping_mul(3))
                    );
                }
                1 => {
                    out.clear();
                    out.resize(n, 0);
                    jobs.map_into(&items, &mut out, |&x| u64::from(x) + 1);
                    assert!(out.iter().zip(&items).all(|(&o, &x)| o == u64::from(x) + 1));
                }
                2 => {
                    let sum = jobs.reduce(
                        &items,
                        size,
                        0u64,
                        |_, c| c.iter().map(|&x| u64::from(x)).sum(),
                        |a, b| a + b,
                    );
                    assert_eq!(sum, items.iter().map(|&x| u64::from(x)).sum::<u64>());
                }
                _ => {
                    // Some chunks panic; all the others still run.
                    let chunks = chunk_count(n, size);
                    let bad = rng.below(chunks.max(1) as u32) as usize;
                    let ran = AtomicU32::new(0);
                    let r = catch_unwind(AssertUnwindSafe(|| {
                        jobs.run(chunks, |job| {
                            ran.fetch_add(1, Relaxed);
                            assert!(job.index != bad, "boom");
                        });
                    }));
                    assert_eq!(r.is_err(), chunks > 0);
                    assert_eq!(ran.load(Relaxed) as usize, chunks);
                }
            }
        }
    }
}
