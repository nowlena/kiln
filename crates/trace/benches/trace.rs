//! Cost of tracing itself. Run with
//! `cargo bench -p kiln-trace --features enabled`.

use kiln_trace::{counter, zone};
use std::hint::black_box;
use std::time::Instant;

fn bench(name: &str, ops: usize, mut f: impl FnMut()) {
    let mut best = f64::MAX;
    for _ in 0..15 {
        #[allow(clippy::disallowed_methods, reason = "a benchmark times itself")]
        let t = Instant::now();
        f();
        best = best.min(t.elapsed().as_secs_f64());
    }
    #[allow(clippy::cast_precision_loss, reason = "op counts are small")]
    let ns = best * 1e9 / ops as f64;
    println!("  {name:<46} {ns:>10.2} ns/op");
}

fn main() {
    kiln_trace::set_thread_name("bench");
    // Stay under the per-thread buffer (65,536 zones between flushes).
    const N: usize = 50_000;
    println!("kiln-trace benchmarks (release)");
    bench("empty zone", N, || {
        for i in 0..N {
            zone!("empty");
            black_box(i);
        }
        kiln_trace::flush_thread();
    });
    bench("nested zones, 3 deep (per zone)", N, || {
        for i in 0..N / 3 {
            zone!("a");
            {
                zone!("b");
                {
                    zone!("c");
                    black_box(i);
                }
            }
        }
        kiln_trace::flush_thread();
    });
    bench("counter!", 4000, || {
        for i in 0..4000u32 {
            counter!("value", i);
        }
        kiln_trace::flush_thread();
    });
    // end_frame alone: record 1,000 zones untimed, then time the hand-over.
    let mut best = f64::MAX;
    for _ in 0..50 {
        for i in 0..1000 {
            zone!("work");
            black_box(i);
        }
        #[allow(clippy::disallowed_methods, reason = "a benchmark times itself")]
        let t = Instant::now();
        kiln_trace::end_frame();
        best = best.min(t.elapsed().as_secs_f64());
    }
    println!(
        "  {:<46} {:>10.2} ns/op",
        "end_frame (handing over 1,000 zones)",
        best * 1e9
    );
    for _ in 0..600 {
        for i in 0..1000 {
            zone!("work");
            black_box(i);
        }
        kiln_trace::end_frame();
    }
    bench("frame_stats (512 frames)", 1, || {
        black_box(kiln_trace::frame_stats());
    });
    let mut zones = Vec::new();
    bench("last_frame_zones (1,000 zones)", 1, || {
        kiln_trace::last_frame_zones(&mut zones);
        black_box(&zones);
    });
    // Nested zones, as a game records them: each ends after its children,
    // so the order they are recorded in isn't the order they start in.
    for _ in 0..4 {
        for i in 0..250 {
            zone!("system");
            for _ in 0..3 {
                zone!("step");
                {
                    zone!("leaf");
                    black_box(i);
                }
            }
        }
        kiln_trace::end_frame();
    }
    bench("last_frame_zones (1,750 nested zones)", 1, || {
        kiln_trace::last_frame_zones(&mut zones);
        black_box(&zones);
    });
    let mut out = Vec::with_capacity(16 << 20);
    let mut best = f64::MAX;
    for _ in 0..5 {
        out.clear();
        #[allow(clippy::disallowed_methods, reason = "a benchmark times itself")]
        let t = Instant::now();
        kiln_trace::write_perfetto(&mut out).unwrap();
        best = best.min(t.elapsed().as_secs_f64());
    }
    println!(
        "  {:<46} {:>10.2} ms ({:.1} MB)",
        "export everything kept",
        best * 1e3,
        out.len() as f64 / 1e6
    );
}
