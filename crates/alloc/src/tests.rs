//! Unit and property tests. The test binary itself runs on `CountingAlloc`.
//!
//! Tests run in parallel on several threads, so exact checks use
//! `thread_stats` (this thread only); process-wide `stats` can only be
//! checked with "at least".

use crate::slots::{OVERFLOW, SLOTS, current_slot, thread_scope_stats};
use crate::{
    AllocStats, CountingAlloc, Scope, current_scope, enter, scope_stats, stats, thread_stats,
};
use core::sync::atomic::Ordering::Relaxed;
use kiln_math::Rng;
use std::alloc::{GlobalAlloc, Layout};
use std::hint::black_box;

#[global_allocator]
static GLOBAL: CountingAlloc = CountingAlloc;

/// Runs `f` and returns what it did to this thread's counts.
fn measure(f: impl FnOnce()) -> AllocStats {
    let before = thread_stats();
    f();
    thread_stats().since(before)
}

#[test]
fn counts_an_allocation_and_its_free() {
    let d = measure(|| {
        let b = black_box(Box::new([0u8; 100]));
        drop(b);
    });
    assert_eq!((d.allocs, d.frees, d.reallocs), (1, 1, 0));
    assert_eq!((d.bytes_allocated, d.bytes_freed), (100, 100));
}

#[test]
fn zeroed_allocations_count() {
    let d = measure(|| drop(black_box(vec![0u64; 1000])));
    assert_eq!((d.allocs, d.frees), (1, 1));
    assert_eq!(d.bytes_allocated, 8000);
}

#[test]
fn growth_is_a_reallocation_with_its_byte_change() {
    let mut v: Vec<u8> = Vec::with_capacity(16);
    let d = measure(|| {
        v.reserve_exact(64); // 16 -> 64 bytes
        black_box(&v);
    });
    assert_eq!((d.allocs, d.frees, d.reallocs), (0, 0, 1));
    assert_eq!((d.bytes_allocated, d.bytes_freed), (48, 0));

    let d = measure(|| v.shrink_to(8)); // 64 -> 8 bytes
    assert_eq!(d.reallocs, 1);
    assert_eq!((d.bytes_allocated, d.bytes_freed), (0, 56));
}

#[test]
fn reusing_a_buffer_does_not_allocate() {
    // The habit this crate exists to check: clear() keeps the memory.
    let mut v: Vec<u32> = Vec::with_capacity(100);
    let d = measure(|| {
        for round in 0..1000u32 {
            v.clear();
            v.extend(0..100 - round % 50);
            black_box(&v);
        }
    });
    assert_eq!(d.heap_requests(), 0);

    // ...while building a fresh one each time allocates every time.
    let d = measure(|| {
        for _ in 0..1000 {
            let v: Vec<u32> = (0..100).collect();
            black_box(&v);
        }
    });
    assert_eq!((d.allocs, d.frees), (1000, 1000));
}

#[test]
fn process_stats_include_this_thread() {
    let before = stats();
    let d = measure(|| drop(black_box(vec![1u8; 4096])));
    let after = stats();
    let total = after.since(before);
    assert!(total.allocs >= d.allocs && total.bytes_allocated >= 4096);
    assert!(after.peak_live_bytes >= after.live_bytes);
    assert!(after.peak_live_bytes >= before.peak_live_bytes);
}

#[test]
fn since_subtracts_totals_but_keeps_levels() {
    let a = AllocStats {
        allocs: 5,
        frees: 3,
        reallocs: 1,
        bytes_allocated: 500,
        bytes_freed: 300,
        live_bytes: 200,
        peak_live_bytes: 250,
    };
    let b = AllocStats {
        allocs: 7,
        frees: 6,
        reallocs: 4,
        bytes_allocated: 900,
        bytes_freed: 850,
        live_bytes: 50,
        peak_live_bytes: 250,
    };
    let d = b.since(a);
    assert_eq!(
        d,
        AllocStats {
            allocs: 2,
            frees: 3,
            reallocs: 3,
            bytes_allocated: 400,
            bytes_freed: 550,
            live_bytes: 50,
            peak_live_bytes: 250,
        }
    );
    assert_eq!(d.heap_requests(), 5);
}

#[test]
fn each_thread_has_its_own_slot_and_counts_exactly() {
    const THREADS: usize = 8;
    const ROUNDS: u64 = 10_000;
    let deltas: Vec<AllocStats> = std::thread::scope(|s| {
        let handles: Vec<_> = (0..THREADS)
            .map(|_| {
                s.spawn(|| {
                    assert_ne!(current_slot(), OVERFLOW);
                    measure(|| {
                        for i in 0..ROUNDS {
                            drop(black_box(Box::new(i)));
                        }
                    })
                })
            })
            .collect();
        handles.into_iter().map(|h| h.join().unwrap()).collect()
    });
    for d in deltas {
        assert_eq!((d.allocs, d.frees), (ROUNDS, ROUNDS));
        assert_eq!((d.bytes_allocated, d.bytes_freed), (8 * ROUNDS, 8 * ROUNDS));
    }
}

#[test]
fn exited_threads_hand_their_slots_back() {
    // Far more threads than slots, one after another: without recycling,
    // later threads would all land in the shared overflow slot.
    let overflow_before = SLOTS[0].allocs.load(Relaxed);
    let mut landed_in_overflow = 0;
    for _ in 0..1000 {
        let slot = std::thread::spawn(|| {
            drop(black_box(Box::new(1u32)));
            current_slot()
        })
        .join()
        .unwrap();
        landed_in_overflow += usize::from(slot == OVERFLOW);
    }
    assert_eq!(landed_in_overflow, 0);
    // A thread's very last frees (during its shutdown) may use the overflow
    // slot, but its allocations never should have.
    assert_eq!(SLOTS[0].allocs.load(Relaxed), overflow_before);
}

/// The base allocator's own state, checked through the public counters:
/// a random mix of allocations, reallocations and frees, compared against a
/// simple model of what each should count. 50 seeds × 2,000 steps.
#[test]
fn random_operations_match_the_model() {
    for seed in 0..50 {
        let mut rng = Rng::new(seed);
        // (pointer, layout) of each block alive.
        let mut live: Vec<(*mut u8, Layout)> = Vec::with_capacity(64);
        let mut model = AllocStats::default();
        let before = thread_stats();
        for _ in 0..2_000 {
            let size = 1 + rng.below(4096) as usize;
            let align = 1usize << rng.below(7);
            match rng.below(3) {
                0 if live.len() < 64 => {
                    let layout = Layout::from_size_align(size, align).unwrap();
                    // SAFETY: size is non-zero.
                    let p = unsafe { GLOBAL.alloc(layout) };
                    assert!(!p.is_null());
                    assert_eq!(p.addr() % align, 0);
                    live.push((p, layout));
                    model.allocs += 1;
                    model.bytes_allocated += size as u64;
                }
                1 if !live.is_empty() => {
                    let i = rng.below(live.len() as u32) as usize;
                    let (p, layout) = live[i];
                    // SAFETY: `p` is live, allocated with `layout`, and
                    // `size` is non-zero and valid for its alignment.
                    let q = unsafe { GLOBAL.realloc(p, layout, size) };
                    assert!(!q.is_null());
                    live[i] = (q, Layout::from_size_align(size, layout.align()).unwrap());
                    model.reallocs += 1;
                    if size >= layout.size() {
                        model.bytes_allocated += (size - layout.size()) as u64;
                    } else {
                        model.bytes_freed += (layout.size() - size) as u64;
                    }
                }
                _ if !live.is_empty() => {
                    let (p, layout) = live.swap_remove(rng.below(live.len() as u32) as usize);
                    // SAFETY: `p` is live and was allocated with `layout`.
                    unsafe { GLOBAL.dealloc(p, layout) };
                    model.frees += 1;
                    model.bytes_freed += layout.size() as u64;
                }
                _ => {}
            }
        }
        let d = thread_stats().since(before);
        assert_eq!(
            (d.allocs, d.frees, d.reallocs),
            (model.allocs, model.frees, model.reallocs),
            "seed {seed}"
        );
        assert_eq!(
            (d.bytes_allocated, d.bytes_freed),
            (model.bytes_allocated, model.bytes_freed),
            "seed {seed}"
        );
        for (p, layout) in live {
            // SAFETY: `p` is live and was allocated with `layout`.
            unsafe { GLOBAL.dealloc(p, layout) };
        }
    }
}

/// This thread's counts in each scope.
fn scoped() -> [AllocStats; Scope::COUNT] {
    Scope::ALL.map(thread_scope_stats)
}

fn scoped_since(before: &[AllocStats; Scope::COUNT]) -> [AllocStats; Scope::COUNT] {
    let now = scoped();
    std::array::from_fn(|i| now[i].since(before[i]))
}

#[test]
fn a_scope_counts_apart_from_kiln() {
    let before = scoped();
    let total_before = thread_stats();
    {
        let _s = enter(Scope::Renderer);
        assert_eq!(current_scope(), Scope::Renderer);
        black_box(Box::new([0u8; 48]));
    }
    assert_eq!(current_scope(), Scope::Kiln);
    let d = scoped_since(&before);
    assert_eq!((d[0].allocs, d[0].frees), (0, 0), "kiln");
    assert_eq!((d[1].allocs, d[1].frees), (1, 1), "renderer");
    assert_eq!((d[1].bytes_allocated, d[1].bytes_freed), (48, 48));
    assert_eq!(d[2].allocs, 0, "platform");
    // The thread's and the process's totals include every scope.
    assert_eq!(thread_stats().since(total_before).allocs, 1);
    assert!(scope_stats(Scope::Renderer).allocs >= 1);
}

#[test]
fn scoped_stats_add_up_to_the_total() {
    let s = crate::scoped_stats();
    let sum = |f: fn(&AllocStats) -> u64| s.scopes.iter().map(f).sum::<u64>();
    // Other test threads may allocate between reading two slots, but one
    // snapshot is self-consistent: the total is the sum of its parts.
    assert_eq!(s.total.allocs, sum(|a| a.allocs));
    assert_eq!(s.total.frees, sum(|a| a.frees));
    assert_eq!(s.total.bytes_allocated, sum(|a| a.bytes_allocated));
    assert_eq!(s.scope(Scope::Platform), s.scopes[2]);
    let d = s.since(&s);
    assert_eq!(d.total.allocs + d.scopes[1].allocs, 0);
}

#[test]
fn scopes_nest_and_restore() {
    let before = scoped();
    {
        let _p = enter(Scope::Platform);
        black_box(Box::new(1u64));
        {
            let _r = enter(Scope::Renderer);
            black_box(Box::new(2u64));
            {
                let _k = enter(Scope::Kiln);
                black_box(Box::new(3u64));
                let _d = enter(Scope::Dev);
                black_box(Box::new(5u64));
            }
            assert_eq!(current_scope(), Scope::Renderer);
        }
        assert_eq!(current_scope(), Scope::Platform);
        black_box(Box::new(4u64));
    }
    assert_eq!(current_scope(), Scope::Kiln);
    let d = scoped_since(&before);
    assert_eq!(d.map(|s| s.allocs), [1, 1, 2, 1, 0, 0]);
}

#[test]
fn a_free_counts_in_the_scope_it_happens_in() {
    let b = black_box(Box::new([0u8; 32]));
    let before = scoped();
    {
        let _s = enter(Scope::Renderer);
        drop(b);
    }
    let d = scoped_since(&before);
    assert_eq!((d[0].frees, d[1].frees), (0, 1));
}

#[test]
fn a_scope_belongs_to_its_thread() {
    let _s = enter(Scope::Renderer);
    let other = std::thread::spawn(|| {
        let scope = current_scope();
        let before = scoped();
        black_box(Box::new(5u32));
        (scope, scoped_since(&before)[0].allocs)
    })
    .join()
    .unwrap();
    assert_eq!(other, (Scope::Kiln, 1));
}

#[test]
fn entering_a_scope_does_not_allocate() {
    let d = measure(|| {
        for scope in Scope::ALL {
            let _s = enter(scope);
            black_box(current_scope());
        }
    });
    assert_eq!(d.heap_requests() + d.frees, 0);
}

/// Random allocations, reallocations and frees, each made in a random,
/// randomly nested scope: every scope's counts match a model of it.
/// 50 seeds × 1,000 steps.
#[test]
fn random_scoped_operations_match_the_model() {
    for seed in 0..50 {
        let mut rng = Rng::new(0x5C0_0000 + seed);
        let mut live: Vec<(*mut u8, Layout)> = Vec::with_capacity(32);
        let mut model = [AllocStats::default(); Scope::COUNT];
        let mut guards: Vec<(crate::ScopeGuard, Scope)> = Vec::with_capacity(16);
        let before = scoped();
        for _ in 0..1_000 {
            let scope = guards.last().map_or(Scope::Kiln, |g| g.1);
            let m = &mut model[scope as usize];
            let size = 1 + rng.below(512) as usize;
            match rng.below(5) {
                0 if guards.len() < 16 => {
                    let s = Scope::ALL[rng.below(Scope::COUNT as u32) as usize];
                    // `guards` has room for 16: pushing doesn't allocate.
                    guards.push((enter(s), s));
                }
                1 => {
                    guards.pop();
                }
                2 if live.len() < 32 => {
                    let layout = Layout::from_size_align(size, 8).unwrap();
                    // SAFETY: size is non-zero.
                    let p = unsafe { GLOBAL.alloc(layout) };
                    assert!(!p.is_null());
                    live.push((p, layout));
                    m.allocs += 1;
                    m.bytes_allocated += size as u64;
                }
                3 if !live.is_empty() => {
                    let i = rng.below(live.len() as u32) as usize;
                    let (p, layout) = live[i];
                    // SAFETY: `p` is live, allocated with `layout`; `size`
                    // is non-zero.
                    let q = unsafe { GLOBAL.realloc(p, layout, size) };
                    assert!(!q.is_null());
                    live[i] = (q, Layout::from_size_align(size, 8).unwrap());
                    m.reallocs += 1;
                    if size >= layout.size() {
                        m.bytes_allocated += (size - layout.size()) as u64;
                    } else {
                        m.bytes_freed += (layout.size() - size) as u64;
                    }
                }
                _ if !live.is_empty() => {
                    let (p, layout) = live.swap_remove(rng.below(live.len() as u32) as usize);
                    // SAFETY: `p` is live and was allocated with `layout`.
                    unsafe { GLOBAL.dealloc(p, layout) };
                    m.frees += 1;
                    m.bytes_freed += layout.size() as u64;
                }
                _ => {}
            }
        }
        // Drop the guards innermost first, as scopes are meant to be used.
        while guards.pop().is_some() {}
        assert_eq!(current_scope(), Scope::Kiln);
        let d = scoped_since(&before);
        for scope in Scope::ALL {
            let (got, want) = (d[scope as usize], model[scope as usize]);
            assert_eq!(
                (
                    got.allocs,
                    got.frees,
                    got.reallocs,
                    got.bytes_allocated,
                    got.bytes_freed
                ),
                (
                    want.allocs,
                    want.frees,
                    want.reallocs,
                    want.bytes_allocated,
                    want.bytes_freed
                ),
                "seed {seed}, scope {}",
                scope.name()
            );
        }
        for (p, layout) in live {
            // SAFETY: `p` is live and was allocated with `layout`.
            unsafe { GLOBAL.dealloc(p, layout) };
        }
    }
}

#[cfg(feature = "backtraces")]
mod backtraces {
    use crate::backtraces::{arm, disarm, report};
    use std::hint::black_box;

    #[inline(never)]
    fn allocates_three_times() {
        for _ in 0..3 {
            drop(black_box(vec![7u8; 333]));
        }
    }

    /// Library allocations (D22) are counted, but left out of the report.
    #[inline(never)]
    fn allocates_in_the_renderer_scope() {
        let _s = crate::enter(crate::Scope::Renderer);
        drop(black_box(vec![9u8; 444]));
    }

    // One test, not two: arming is process-wide, so two tests arming and
    // disarming in parallel would cut each other short.
    #[test]
    fn names_the_function_that_allocated() {
        arm();
        allocates_three_times();
        allocates_in_the_renderer_scope();
        disarm();
        let r = report();
        // The compiler may unroll the loop into three call sites, each its
        // own stack, so add up every stack that names the function.
        let ours: Vec<_> = r
            .sites
            .iter()
            .filter(|s| {
                s.frames
                    .iter()
                    .any(|f| f.function.contains("allocates_three_times"))
            })
            .collect();
        let count: u64 = ours.iter().map(|s| s.count).sum();
        let bytes: u64 = ours.iter().map(|s| s.bytes).sum();
        assert_eq!((count, bytes), (3, 999), "{r}");
        for site in ours {
            // The allocator's own frames are trimmed off the top, and the
            // runtime's off the bottom.
            let top = &site.frames[0].function;
            assert!(
                !top.contains("kiln_alloc::") && !top.contains("__rust"),
                "{r}"
            );
            let bottom = &site.frames[site.frames.len() - 1].function;
            assert!(!bottom.starts_with("test::"), "{r}");
        }
        assert!(r.to_string().contains("allocates_three_times"));
        assert!(
            !r.to_string().contains("allocates_in_the_renderer_scope"),
            "{r}"
        );
    }
}
