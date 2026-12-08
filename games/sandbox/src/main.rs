//! Sandbox: a scratch program for trying each engine piece as it is built.
//!
//! Right now (Phase 2) it runs 300 frames of fake game work on two threads,
//! profiles them with kiln-trace, prints frame statistics and exports a
//! Perfetto trace. Open `sandbox.pftrace` at <https://ui.perfetto.dev>.

use kiln::math::{Mat4, Rng, Vec3, Vec4};
use kiln::trace::{self, counter, zone};
use std::hint::black_box;

const FRAMES: u32 = 300;

fn main() -> std::io::Result<()> {
    trace::set_thread_name("main");

    // Everything allocated up front, reused every frame.
    let mut rng = Rng::new(0x5EED);
    let data: Vec<u32> = (0..100_000).map(|_| rng.next_u32()).collect();
    let mut sorted = data.clone();
    let points: Vec<Vec3> = (0..20_000)
        .map(|_| {
            Vec3::new(
                rng.range_f32(-10.0, 10.0),
                rng.range_f32(-10.0, 10.0),
                rng.range_f32(-10.0, 10.0),
            )
        })
        .collect();
    let mut clip = vec![Vec4::ZERO; points.len()];
    let proj = Mat4::perspective_infinite_reverse_rh(1.0, 16.0 / 9.0, 0.1);
    let view = Mat4::look_at_rh(Vec3::new(0.0, 5.0, 30.0), Vec3::ZERO, Vec3::Y);

    for frame in 0..FRAMES {
        {
            zone!("frame");
            std::thread::scope(|s| {
                // A worker thread sums the data while the main thread sorts it.
                s.spawn(|| {
                    trace::set_thread_name("worker");
                    zone!("physics (sum)");
                    black_box(data.iter().map(|&x| u64::from(x)).sum::<u64>());
                });
                zone!("update");
                {
                    zone!("ai (sort)");
                    sorted.copy_from_slice(&data);
                    sorted.sort_unstable();
                }
            });
            {
                zone!("render");
                let model = Mat4::from_rotation_y(frame as f32 * 0.02);
                let mvp = proj * view * model;
                {
                    zone!("render::transform");
                    for (c, p) in clip.iter_mut().zip(&points) {
                        *c = mvp.mul_vec4(p.extend(1.0));
                    }
                }
                let visible = clip.iter().filter(|c| c.w > 0.1).count();
                counter!("visible points", visible);
            }
        }
        trace::end_frame();
    }

    let s = trace::frame_stats();
    println!("kiln sandbox: {FRAMES} frames profiled");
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
    trace::export_perfetto("sandbox.pftrace")?;
    println!("  wrote sandbox.pftrace: open it at https://ui.perfetto.dev");
    Ok(())
}
