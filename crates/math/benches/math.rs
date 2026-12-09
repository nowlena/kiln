//! Speed of kiln-math's hot operations. Run with `cargo bench -p kiln-math`.
//!
//! Each case runs many times and reports the best time, in nanoseconds per
//! operation. Best-of-N filters out interruptions from the OS. Inputs pass
//! through `black_box` so the compiler can't precompute the answers.

use kiln_math::{Frustum, Mat4, Quat, Rng, Vec3, Vec4, sin_cos};
use std::hint::black_box;
use std::time::Instant;

/// Runs `f` (which performs `ops` operations) repeatedly and prints the best
/// time per operation.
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
    println!("  {name:<44} {ns:>8.3} ns/op");
}

fn main() {
    const N: usize = 10_000; // about one mesh worth of vertices
    let mut rng = Rng::new(0xC0FFEE);
    let points: Vec<Vec3> = (0..N)
        .map(|_| {
            Vec3::new(
                rng.range_f32(-10.0, 10.0),
                rng.range_f32(-10.0, 10.0),
                rng.range_f32(-10.0, 10.0),
            )
        })
        .collect();
    let mut out4 = vec![Vec4::ZERO; N];
    let mut out3 = vec![Vec3::ZERO; N];
    let proj = Mat4::perspective_infinite_reverse_rh(1.0, 16.0 / 9.0, 0.1);
    let view = Mat4::look_at_rh(Vec3::new(0.0, 2.0, 15.0), Vec3::ZERO, Vec3::Y);
    let model = Mat4::from_scale_rotation_translation(
        Vec3::splat(1.5),
        Quat::from_rotation_y(0.3),
        Vec3::X,
    );
    let mvp = proj * view * model;
    let q = Quat::from_axis_angle(Vec3::new(1.0, 2.0, 3.0).normalize(), 0.7);
    let angles: Vec<f32> = (0..N).map(|_| rng.range_f32(-10.0, 10.0)).collect();
    let mut out_f = vec![0.0f32; N];

    println!("kiln-math benchmarks (release, this machine's CPU)");
    println!("vertices ({N} per batch):");
    bench("Mat4 * point -> clip space (Vec4)", N, || {
        let m = black_box(mvp);
        for (o, p) in out4.iter_mut().zip(black_box(&points)) {
            *o = m.mul_vec4(p.extend(1.0));
        }
        black_box(&mut out4);
    });
    bench("Mat4::transform_point3", N, || {
        let m = black_box(model);
        for (o, p) in out3.iter_mut().zip(black_box(&points)) {
            *o = m.transform_point3(*p);
        }
        black_box(&mut out3);
    });
    bench("Quat * Vec3", N, || {
        let q = black_box(q);
        for (o, p) in out3.iter_mut().zip(black_box(&points)) {
            *o = q * *p;
        }
        black_box(&mut out3);
    });

    println!("matrices:");
    bench("Mat4 * Mat4", 1000, || {
        let mut m = black_box(model);
        for _ in 0..1000 {
            m = black_box(view) * m;
        }
        black_box(m);
    });
    bench("Mat4::inverse", 1000, || {
        for _ in 0..1000 {
            black_box(black_box(mvp).inverse());
        }
    });
    bench("Frustum::from_view_proj", 1000, || {
        for _ in 0..1000 {
            black_box(Frustum::from_view_proj(black_box(&mvp)));
        }
    });
    let frustum = Frustum::from_view_proj(&(proj * view));
    bench("Frustum::intersects_sphere, over a slice", N, || {
        let f = black_box(frustum);
        let mut visible = 0u32;
        for p in black_box(&points) {
            visible += u32::from(f.intersects_sphere(*p, 0.5));
        }
        black_box(visible);
    });
    bench("Mat4::from_scale_rotation_translation", 1000, || {
        for i in 0..1000u16 {
            black_box(Mat4::from_scale_rotation_translation(
                Vec3::ONE,
                black_box(q),
                Vec3::splat(f32::from(i)),
            ));
        }
    });
    // D80/D86: the same constructor in a loop over arrays, as a renderer
    // that builds a matrix per object would call it.
    let quats: Vec<Quat> = (0..N)
        .map(|_| {
            let axis = Vec3::new(
                rng.range_f32(-1.0, 1.0),
                rng.range_f32(-1.0, 1.0),
                rng.range_f32(0.1, 1.0),
            );
            Quat::from_axis_angle(axis.normalize(), rng.range_f32(0.0, 6.0))
        })
        .collect();
    let mut mats = vec![Mat4::IDENTITY; N];
    bench("  ... over slices, into a slice of Mat4", N, || {
        let (points, quats) = (black_box(&points), black_box(&quats));
        for ((m, &p), &q) in mats.iter_mut().zip(points).zip(quats) {
            *m = Mat4::from_scale_rotation_translation(Vec3::splat(1.5), q, p);
        }
        black_box(&mut mats);
    });

    println!("trig (kiln's deterministic versions vs std):");
    bench("kiln sin_cos, over a slice", N, || {
        for (o, &a) in out_f.iter_mut().zip(black_box(&angles)) {
            let (s, c) = sin_cos(a);
            *o = s + c;
        }
        black_box(&mut out_f);
    });
    trig_d90(&angles, &mut out_f);
    #[allow(clippy::disallowed_methods, reason = "comparing against std")]
    bench("std sin + cos, over a slice", N, || {
        for (o, &a) in out_f.iter_mut().zip(black_box(&angles)) {
            *o = a.sin() + a.cos();
        }
        black_box(&mut out_f);
    });

    println!("random numbers:");
    let mut r = Rng::new(1);
    bench("Rng::next_u32", 100_000, || {
        let mut acc = 0u32;
        for _ in 0..100_000 {
            acc = acc.wrapping_add(r.next_u32());
        }
        black_box(acc);
    });
    bench("Rng::next_f32", 100_000, || {
        let mut acc = 0.0f32;
        for _ in 0..100_000 {
            acc += r.next_f32();
        }
        black_box(acc);
    });
    bench("Rng::below(6)", 100_000, || {
        let mut acc = 0u32;
        for _ in 0..100_000 {
            acc = acc.wrapping_add(r.below(black_box(6)));
        }
        black_box(acc);
    });
}

/// D90's cases, in a function of their own: added to `main`, they changed
/// how the rest of it compiled (`Mat4::inverse` read 12.5 → 21 ns).
#[inline(never)]
fn trig_d90(angles: &[f32], out_f: &mut [f32]) {
    const N: usize = 10_000;
    bench("kiln sin_cos_fast, over a slice (D90)", N, || {
        for (o, &a) in out_f.iter_mut().zip(black_box(angles)) {
            let (s, c) = kiln_math::sin_cos_fast(a);
            *o = s + c;
        }
        black_box(&mut *out_f);
    });
    // D90: angles past the fast path (|x| > 12,288) take the exact
    // reduction; a run of ticks * 0.1 reaches them after ~34 minutes.
    let far: Vec<f32> = angles.iter().map(|a| a * 1e4 + 2e5).collect();
    bench(
        "kiln sin_cos, over a slice, 1e5..3e5 rad (exact path)",
        N,
        || {
            for (o, &a) in out_f.iter_mut().zip(black_box(&far)) {
                let (s, c) = sin_cos(a);
                *o = s + c;
            }
            black_box(&mut *out_f);
        },
    );
}
