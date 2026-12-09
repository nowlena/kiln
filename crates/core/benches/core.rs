//! What handles cost. Run with `cargo bench -p kiln-core`.
//!
//! Each case runs many times and reports the best time per operation, in
//! nanoseconds. D79 measured a handle check as free next to the memory
//! read itself; here the pool's rows also pay for its bigger slots (24
//! bytes against 8) and handles (8 against 4), so expect under a
//! nanosecond, not a tie.

use kiln_core::{Handle, Pool};
use kiln_math::Rng;
use std::hint::black_box;
use std::time::Instant;

fn bench(name: &str, ops: usize, mut f: impl FnMut()) {
    let mut best = f64::MAX;
    for _ in 0..25 {
        #[allow(clippy::disallowed_methods, reason = "a benchmark times itself")]
        let t = Instant::now();
        f();
        best = best.min(t.elapsed().as_secs_f64());
    }
    #[allow(clippy::cast_precision_loss, reason = "op counts are small")]
    let ns = best * 1e9 / ops as f64;
    println!("  {name:<52} {ns:>8.2} ns/op");
}

fn main() {
    const SLOTS: usize = 10_000;
    const LOOKUPS: usize = 1_000_000;
    let mut rng = Rng::new(7);

    let mut pool = Pool::with_capacity(SLOTS);
    let handles: Vec<Handle<u64>> = (0..SLOTS as u64).map(|i| pool.insert(i)).collect();
    let plain: Vec<u64> = (0..SLOTS as u64).collect();
    // The same random order for both.
    let order: Vec<u32> = (0..LOOKUPS).map(|_| rng.below(SLOTS as u32)).collect();
    let picked: Vec<Handle<u64>> = order.iter().map(|&i| handles[i as usize]).collect();

    println!("kiln-core benchmarks (release, this machine's CPU)");
    println!("lookups ({LOOKUPS} random, {SLOTS} slots):");
    bench("plain Vec index", LOOKUPS, || {
        let mut sum = 0u64;
        for &i in black_box(&order) {
            sum = sum.wrapping_add(plain[i as usize]);
        }
        black_box(sum);
    });
    bench("Pool::get by handle", LOOKUPS, || {
        let mut sum = 0u64;
        for &h in black_box(&picked) {
            sum = sum.wrapping_add(*pool.get(h).unwrap_or(&0));
        }
        black_box(sum);
    });

    println!("churn:");
    bench("remove + insert (a bullet dies, one spawns)", SLOTS, || {
        for i in 0..SLOTS {
            // A different slot each time, so the free list is used.
            let h = pool.handle_at(((i * 7919) % SLOTS) as u32).unwrap();
            let v = pool.remove(h).unwrap();
            black_box(pool.insert(v));
        }
    });
    bench("insert into a pool with room", SLOTS, || {
        let mut p = Pool::with_capacity(SLOTS);
        for i in 0..SLOTS as u64 {
            black_box(p.insert(i));
        }
        black_box(p);
    });
    bench("iterate every value", SLOTS, || {
        let mut sum = 0u64;
        for (_, v) in black_box(&pool).iter() {
            sum = sum.wrapping_add(*v);
        }
        black_box(sum);
    });
}
