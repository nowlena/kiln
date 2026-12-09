//! Cost of counting. Run with `cargo bench -p kiln-alloc`
//! (add `--features backtraces` for the capture rows, or
//! `--no-default-features` to count over the system allocator).
//!
//! Each row calls the allocators directly through `GlobalAlloc`, so the
//! base allocator and the counting wrapper are measured in the same program.
//! The arena rows (D70) compare against `Box` and `Vec` on the heap the
//! game uses: `CountingAlloc` over the base allocator, installed here as
//! the global allocator.

#![allow(unsafe_code, reason = "calls GlobalAlloc methods directly")]

use kiln_alloc::{Arena, CountingAlloc};
use std::alloc::{GlobalAlloc, Layout, System};
use std::hint::black_box;
use std::time::Instant;

#[global_allocator]
static GLOBAL: CountingAlloc = CountingAlloc;

const RUNS: usize = 15;

/// Best of `RUNS`, in ns per operation.
fn best(ops: usize, mut f: impl FnMut()) -> f64 {
    let mut best = f64::MAX;
    for _ in 0..RUNS {
        #[allow(clippy::disallowed_methods, reason = "a benchmark times itself")]
        let t = Instant::now();
        f();
        best = best.min(t.elapsed().as_secs_f64());
    }
    #[allow(clippy::cast_precision_loss, reason = "op counts are small")]
    let ns = best * 1e9 / ops as f64;
    ns
}

fn row(name: &str, ns: f64) {
    println!("  {name:<52} {ns:>9.2} ns/op");
}

/// Allocate and immediately free 64 bytes, `n` times.
fn pairs(a: &impl GlobalAlloc, n: usize) {
    let layout = Layout::from_size_align(64, 8).unwrap();
    for _ in 0..n {
        // SAFETY: non-zero size; the block is freed with the same layout.
        unsafe {
            let p = a.alloc(layout);
            black_box(p);
            a.dealloc(p, layout);
        }
    }
}

/// The same pairs on 8 threads at once; returns the slowest thread's time
/// per op (best of `RUNS`).
fn pairs_8_threads<A: GlobalAlloc + Sync>(a: &A, n: usize) -> f64 {
    let mut best = f64::MAX;
    for _ in 0..RUNS {
        let slowest = std::thread::scope(|s| {
            let hs: Vec<_> = (0..8)
                .map(|_| {
                    s.spawn(|| {
                        #[allow(clippy::disallowed_methods, reason = "a benchmark times itself")]
                        let t = Instant::now();
                        pairs(a, n);
                        t.elapsed().as_secs_f64()
                    })
                })
                .collect();
            hs.into_iter()
                .map(|h| h.join().unwrap())
                .fold(0.0, f64::max)
        });
        best = best.min(slowest);
    }
    #[allow(clippy::cast_precision_loss, reason = "op counts are small")]
    let ns = best * 1e9 / n as f64;
    ns
}

/// Random sizes 8..1024 bytes with 4,096 blocks alive: each op frees a
/// random block and allocates a new one in its place.
fn churn(a: &impl GlobalAlloc, ops: usize) {
    let mut seed = 0x1234_5678_u64;
    let mut next = move || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };
    let layout_of = |r: u64| Layout::from_size_align(8 + (r % 1017) as usize, 8).unwrap();
    let mut live: Vec<(*mut u8, Layout)> = (0..4096)
        .map(|_| {
            let l = layout_of(next());
            // SAFETY: non-zero size.
            (unsafe { a.alloc(l) }, l)
        })
        .collect();
    for _ in 0..ops {
        let r = next();
        let i = (r >> 32) as usize % live.len();
        let l = layout_of(r);
        // SAFETY: `live[i]` is live with its layout; the new size is non-zero.
        unsafe {
            a.dealloc(live[i].0, live[i].1);
            live[i] = (a.alloc(l), l);
        }
    }
    for (p, l) in live {
        // SAFETY: live with this layout.
        unsafe { a.dealloc(p, l) };
    }
}

fn main() {
    println!(
        "kiln-alloc benchmarks (release, base allocator: {})",
        kiln_alloc::BASE_NAME
    );
    let counting = CountingAlloc;
    #[cfg(feature = "mimalloc")]
    let mi = mimalloc::MiMalloc;

    const N: usize = 1_000_000;
    println!("64-byte alloc + free pair, 1 thread:");
    row("  system (glibc)", best(N, || pairs(&System, N)));
    #[cfg(feature = "mimalloc")]
    row("  mimalloc", best(N, || pairs(&mi, N)));
    row("  CountingAlloc", best(N, || pairs(&counting, N)));
    row(
        "  CountingAlloc, inside Scope::Renderer",
        best(N, || {
            let _s = kiln_alloc::enter(kiln_alloc::Scope::Renderer);
            pairs(&counting, N);
        }),
    );

    println!("64-byte alloc + free pair, 8 threads (slowest thread):");
    row("  system (glibc)", pairs_8_threads(&System, N));
    #[cfg(feature = "mimalloc")]
    row("  mimalloc", pairs_8_threads(&mi, N));
    row("  CountingAlloc", pairs_8_threads(&counting, N));

    println!("random sizes 8-1024 B, 4,096 live, 1 thread (free + alloc):");
    row("  system (glibc)", best(N, || churn(&System, N)));
    #[cfg(feature = "mimalloc")]
    row("  mimalloc", best(N, || churn(&mi, N)));
    row("  CountingAlloc", best(N, || churn(&counting, N)));

    println!("reading the counts:");
    const READS: usize = 100_000;
    row(
        "  stats() (the claimed slots, every scope)",
        best(READS, || {
            for _ in 0..READS {
                black_box(kiln_alloc::stats());
            }
        }),
    );
    row(
        "  scope_stats(Scope::Renderer) (the claimed slots)",
        best(READS, || {
            for _ in 0..READS {
                black_box(kiln_alloc::scope_stats(kiln_alloc::Scope::Renderer));
            }
        }),
    );
    row(
        "  thread_stats()",
        best(READS, || {
            for _ in 0..READS {
                black_box(kiln_alloc::thread_stats());
            }
        }),
    );

    println!("scopes:");
    row(
        "  enter(Scope::Renderer) + drop the guard",
        best(N, || {
            for _ in 0..N {
                black_box(kiln_alloc::enter(black_box(kiln_alloc::Scope::Renderer)));
            }
        }),
    );

    arena_rows();

    #[cfg(feature = "backtraces")]
    {
        use kiln_alloc::backtraces;
        println!("backtraces feature:");
        row(
            "  pair, compiled in, disarmed",
            best(N, || pairs(&counting, N)),
        );
        const ARMED_N: usize = 20_000;
        backtraces::arm();
        let ns = best(ARMED_N, || pairs(&counting, ARMED_N));
        backtraces::disarm();
        row("  pair, armed (one stack capture)", ns);
        backtraces::clear();
    }
}

/// The frame arena against the heap (D70). Each batch of `BATCH` operations
/// ends with a reset, which is included.
fn arena_rows() {
    const BATCH: usize = 1000;
    const BATCHES: usize = 100;
    const OPS: usize = BATCH * BATCHES;
    let mut arena = Arena::new(1 << 20);
    println!(
        "arena (D70), against the heap ({} under CountingAlloc):",
        kiln_alloc::BASE_NAME
    );
    row(
        "  64-byte value: Box::new + drop",
        best(OPS, || {
            for _ in 0..OPS {
                black_box(Box::new(black_box([7u64; 8])));
            }
        }),
    );
    row(
        "  64-byte value: Arena::alloc",
        best(OPS, || {
            for _ in 0..BATCHES {
                for _ in 0..BATCH {
                    black_box(arena.alloc(black_box([7u64; 8])));
                }
                arena.reset();
            }
        }),
    );
    let src: Vec<u32> = (0..100).collect();
    row(
        "  copy of 100 u32s: to_vec + drop",
        best(OPS, || {
            for _ in 0..OPS {
                black_box(black_box(&src[..]).to_vec());
            }
        }),
    );
    row(
        "  copy of 100 u32s: alloc_slice_copy",
        best(OPS, || {
            for _ in 0..BATCHES {
                for _ in 0..BATCH {
                    black_box(arena.alloc_slice_copy(black_box(&src[..])));
                }
                arena.reset();
            }
        }),
    );
    row(
        "  Vec with room for 100, 100 pushes: heap",
        best(OPS, || {
            for _ in 0..OPS {
                let mut v = Vec::with_capacity(100);
                for i in 0..100u32 {
                    v.push(black_box(i));
                }
                black_box(&v);
            }
        }),
    );
    row(
        "  Vec with room for 100, 100 pushes: arena",
        best(OPS, || {
            for _ in 0..BATCHES {
                for _ in 0..BATCH {
                    let mut v = arena.vec_with_capacity(100);
                    for i in 0..100u32 {
                        v.push(black_box(i));
                    }
                    black_box(&v);
                }
                arena.reset();
            }
        }),
    );
    row(
        "  Vec::new, 100 pushes (grows): heap",
        best(OPS, || {
            for _ in 0..OPS {
                let mut v = Vec::new();
                for i in 0..100u32 {
                    v.push(black_box(i));
                }
                black_box(&v);
            }
        }),
    );
    row(
        "  Vec::new, 100 pushes (grows): arena",
        best(OPS, || {
            for _ in 0..BATCHES {
                for _ in 0..BATCH {
                    let mut v = arena.vec();
                    for i in 0..100u32 {
                        v.push(black_box(i));
                    }
                    black_box(&v);
                }
                arena.reset();
            }
        }),
    );
    row(
        "  Arena::reset",
        best(OPS, || {
            for _ in 0..OPS {
                arena.reset();
                black_box(&arena);
            }
        }),
    );
}
