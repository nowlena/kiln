//! The debug overlay's own cost, the number writer, and debug-draw
//! queueing. Run with `cargo bench -p kiln-debug --features enabled`
//! (on Windows: `cargo bench --target x86_64-pc-windows-gnullvm -p
//! kiln-debug --features enabled`).
//!
//! The overlay case needs a GPU (a software one works): it records a
//! realistic trace (300 zones a frame on two threads), then times the
//! overlay's `record` and `draw` into an offscreen 1920×1080 target, frame
//! after frame, with debug shapes queued as a game would.

use kiln_debug::{FrameInfo, Overlay};
use kiln_math::{Color, Mat4, Vec3};
use kiln_render::{FrameEncoder, Gpu, GpuTimer, Offscreen};
use kiln_trace::zone;
use std::fmt::Write as _;
use std::hint::black_box;
use std::time::{Duration, Instant};

/// Best time per op over 25 runs of `f`, which does `ops` operations.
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
    println!("  {name:<54} {ns:>9.1} ns/op");
}

/// p50 and p99 of `v`, in µs.
fn percentiles(v: &mut [f64]) -> (f64, f64) {
    v.sort_unstable_by(f64::total_cmp);
    let at = |p: f64| {
        #[allow(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            clippy::cast_precision_loss,
            reason = "an index into a small list"
        )]
        let i = ((p * v.len() as f64).ceil() as usize).clamp(1, v.len()) - 1;
        v[i] * 1e6
    };
    (at(0.50), at(0.99))
}

/// One frame of made-up work: `zones` nested zones, three deep.
fn fake_frame(zones: usize) {
    zone!("frame work");
    for i in 0..zones / 3 {
        zone!("system");
        black_box(i);
        {
            zone!("inner step");
            zone!("leaf");
            black_box(i);
        }
    }
}

fn main() {
    println!("kiln-debug benchmarks (release, this machine's CPU)");

    // --- Numbers (D52): 1,000 frame times.
    let values: Vec<f32> = (0..1000u16).map(|i| f32::from(i) * 0.0373 + 0.5).collect();
    let mut s = String::with_capacity(16 * 1024);
    bench("write!(s, \"{:.2}\", x)", values.len(), || {
        s.clear();
        for &x in &values {
            let _ = write!(s, "{x:.2}");
        }
        black_box(&s);
    });
    bench("kiln_debug::write_fixed(s, x, 2)", values.len(), || {
        s.clear();
        for &x in &values {
            kiln_debug::write_fixed(&mut s, x, 2);
        }
        black_box(&s);
    });

    // --- Debug draw queueing (D53): tick shapes, cleared each run.
    const N: usize = 4000;
    bench("debug::line (4,000 a tick)", N, || {
        kiln_debug::begin_tick();
        for i in 0..N {
            #[allow(clippy::cast_precision_loss, reason = "small")]
            let x = i as f32;
            kiln_debug::line(Vec3::new(x, 0.0, 0.0), Vec3::new(x, 1.0, 0.0), Color::RED);
        }
        kiln_debug::end_tick();
    });
    bench("debug::sphere (72 segments; 100 a tick)", 100, || {
        kiln_debug::begin_tick();
        for i in 0..100u8 {
            kiln_debug::sphere(Vec3::splat(f32::from(i)), 1.0, Color::GREEN);
        }
        kiln_debug::end_tick();
    });
    bench("debug::text (12 characters; 400 a tick)", 400, || {
        kiln_debug::begin_tick();
        for i in 0..400u16 {
            kiln_debug::text(Vec3::splat(f32::from(i)), Color::WHITE, "cube (3,4) m");
        }
        kiln_debug::end_tick();
    });
    kiln_debug::begin_tick();
    kiln_debug::end_tick();

    // --- The overlay (D52): record + draw, as the runtime calls them.
    let gpu = match Gpu::headless() {
        Ok(g) => g,
        Err(e) => {
            println!("  (no GPU: {e}; the overlay case is skipped)");
            return;
        }
    };
    println!("  overlay on {}", gpu.info());
    let target = Offscreen::new(&gpu, 1920, 1080);
    let mut timer = GpuTimer::new(&gpu);
    let mut overlay = Overlay::new(true, "F1 hide  F2 freeze  F12 export trace");
    overlay.setup_gpu(&gpu, target.format(), None);
    let view = Mat4::look_at_rh(Vec3::new(0.0, 3.0, 12.0), Vec3::ZERO, Vec3::Y);
    let proj = Mat4::perspective_infinite_reverse_rh(1.0, 16.0 / 9.0, 0.1);
    let refresh = Some(Duration::from_micros(6_944));
    let worker = std::thread::spawn(|| {
        kiln_trace::set_thread_name("bench worker");
        for _ in 0..1200 {
            fake_frame(90);
            kiln_trace::flush_thread();
            std::thread::sleep(Duration::from_micros(200));
        }
    });
    let frames = 1200;
    let (mut record, mut draw) = (Vec::with_capacity(frames), Vec::with_capacity(frames));
    let mut gpu_us = Vec::with_capacity(frames);
    let mut last_encoder = None;
    for i in 0..frames {
        fake_frame(210);
        // What a game would queue: a handful of boxes, labels and lines.
        kiln_debug::begin_tick();
        for k in 0..40u8 {
            let p = Vec3::new(f32::from(k) - 20.0, 0.0, 0.0);
            kiln_debug::aabb(kiln_math::Aabb::new(p, p + Vec3::ONE), Color::YELLOW);
            kiln_debug::text(p + Vec3::Y * 1.5, Color::WHITE, "cube 4.2 m");
        }
        kiln_debug::end_tick();
        kiln_trace::end_frame();

        #[allow(clippy::disallowed_methods, reason = "a benchmark times itself")]
        let t = Instant::now();
        overlay.record(&FrameInfo {
            dt: Duration::from_micros(6_944),
            refresh,
            encoder: last_encoder,
            ..FrameInfo::default()
        });
        timer.poll();
        overlay.gpu_arrived(timer.arrived());
        timer.clear_arrived();
        record.push(t.elapsed().as_secs_f64());

        let mut encoder = FrameEncoder::new(&gpu, Some(&mut timer));
        last_encoder = Some(encoder.id());
        overlay.set_camera(&view, &proj);
        #[allow(clippy::disallowed_methods, reason = "a benchmark times itself")]
        let t = Instant::now();
        overlay.draw(&mut encoder, target.target(), 1.0);
        draw.push(t.elapsed().as_secs_f64());
        encoder.submit();
        gpu.wait_idle();
        if i > 600
            && let Some(us) = timer.last_frame_us()
        {
            gpu_us.push(f64::from(us) * 1e-6);
        }
    }
    worker.join().unwrap();
    // Leave out the first second, while the graph and flame chart fill.
    let (r50, r99) = percentiles(&mut record[200..]);
    let (d50, d99) = percentiles(&mut draw[200..]);
    println!(
        "  {:<54} {r50:>7.2} µs p50  {r99:>7.2} µs p99",
        "Overlay::record (a frame's numbers, flame candidate)"
    );
    println!(
        "  {:<54} {d50:>7.2} µs p50  {d99:>7.2} µs p99",
        "Overlay::draw (build + record the pass)"
    );
    if !gpu_us.is_empty() {
        let (g50, g99) = percentiles(&mut gpu_us);
        println!(
            "  {:<54} {g50:>7.2} µs p50  {g99:>7.2} µs p99",
            "the overlay's pass on the GPU, 1920x1080"
        );
    }
    println!(
        "  (the flame chart showed {} zones)",
        overlay.flame_zones().len()
    );
}
