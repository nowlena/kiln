//! A generated level for tests and benchmarks (the research's, D117):
//! a hilly floor, boxes and thin walls, stairs and two ramps.
#![allow(dead_code, missing_docs, reason = "shared by tests and benches")]

use kiln_math::{Rng, Vec3, sin_cos};
use kiln_physics::Triangle;

/// The floor's height at (x, z).
pub fn height(x: f32, z: f32) -> f32 {
    let (s1, _) = sin_cos(x * 0.05);
    let (s2, _) = sin_cos(z * 0.07);
    s1 * s2 * 1.5
}

/// A `size` × `size` m level: 2 triangles per square metre of floor,
/// `size * 600 / 256` boxes (a third of them 5 cm thin walls), 12 stairs
/// of 0.125 m and ramps of 25° and 50°.
pub fn level(size: usize) -> Vec<Triangle> {
    let mut t = Vec::new();
    #[allow(clippy::cast_precision_loss, reason = "small sizes")]
    let half = size as f32 * 0.5;
    for i in 0..size {
        for j in 0..size {
            #[allow(clippy::cast_precision_loss, reason = "small sizes")]
            let (x0, z0) = (i as f32 - half, j as f32 - half);
            let p = |x: f32, z: f32| Vec3::new(x, height(x, z), z);
            let (a, b, c, d) = (
                p(x0, z0),
                p(x0 + 1.0, z0),
                p(x0 + 1.0, z0 + 1.0),
                p(x0, z0 + 1.0),
            );
            t.push(Triangle::new(a, c, b));
            t.push(Triangle::new(a, d, c));
        }
    }
    let mut rng = Rng::new(11);
    for k in 0..size * 600 / 256 {
        let x = rng.range_f32(-half + 5.0, half - 5.0);
        let z = rng.range_f32(-half + 5.0, half - 5.0);
        let c = Vec3::new(x, height(x, z) - 0.5, z);
        let e = if k % 3 == 0 {
            Vec3::new(rng.range_f32(2.0, 8.0), rng.range_f32(1.5, 4.0), 0.05)
        } else {
            Vec3::new(
                rng.range_f32(0.3, 4.0),
                rng.range_f32(0.5, 4.0),
                rng.range_f32(0.3, 4.0),
            )
        };
        let a = rng.range_f32(0.0, std::f32::consts::TAU);
        boxed(&mut t, c + Vec3::new(0.0, e.y, 0.0), e, a);
    }
    for s in 0..12 {
        #[allow(clippy::cast_precision_loss, reason = "small numbers")]
        let (h, z) = (0.125 * (s + 1) as f32, 10.0 + s as f32 * 0.4);
        let c = Vec3::new(20.0, height(20.0, 10.0) - 0.5 + h, z);
        boxed(&mut t, c, Vec3::new(1.5, h, 0.2), 0.0);
    }
    for (x, slope) in [(-20.0f32, 0.466f32), (-30.0, 1.19)] {
        let y0 = height(x, -10.0) - 0.2;
        let a = Vec3::new(x - 2.0, y0, -10.0);
        let b = Vec3::new(x + 2.0, y0, -10.0);
        let c = Vec3::new(x + 2.0, y0 + 6.0 * slope, -16.0);
        let d = Vec3::new(x - 2.0, y0 + 6.0 * slope, -16.0);
        t.push(Triangle::new(a, c, b));
        t.push(Triangle::new(a, d, c));
    }
    t
}

/// A box of half-size `e` at `c`, turned `angle` round Y.
pub fn boxed(t: &mut Vec<Triangle>, c: Vec3, e: Vec3, angle: f32) {
    let (s, co) = sin_cos(angle);
    let p = |x: f32, y: f32, z: f32| {
        let (lx, lz) = (x * e.x, z * e.z);
        c + Vec3::new(lx * co - lz * s, y * e.y, lx * s + lz * co)
    };
    let v = [
        p(-1., -1., -1.),
        p(1., -1., -1.),
        p(1., 1., -1.),
        p(-1., 1., -1.),
        p(-1., -1., 1.),
        p(1., -1., 1.),
        p(1., 1., 1.),
        p(-1., 1., 1.),
    ];
    let f = [
        [0, 2, 1],
        [0, 3, 2],
        [4, 5, 6],
        [4, 6, 7],
        [0, 1, 5],
        [0, 5, 4],
        [3, 7, 6],
        [3, 6, 2],
        [0, 4, 7],
        [0, 7, 3],
        [1, 2, 6],
        [1, 6, 5],
    ];
    for [a, b, cc] in f {
        t.push(Triangle::new(v[a], v[b], v[cc]));
    }
}

/// Whether a move from `from` to `to` passed through the level: the
/// straight line between the centres crosses a surface, and so does the
/// path a step makes (up `rise` above the higher end, across, down). A
/// step off a ledge crosses the straight line only; a move through a
/// wall or a floor crosses both.
pub fn tunnelled(level: &kiln_physics::Level, from: Vec3, to: Vec3, rise: f32) -> bool {
    let crosses = |a: Vec3, b: Vec3| {
        let d = b - a;
        let l = d.length();
        l > 1e-6 && level.ray_any(a, d * (1.0 / l), l)
    };
    if !crosses(from, to) {
        return false;
    }
    let top = from.y.max(to.y) + rise;
    let (a, b) = (Vec3::new(from.x, top, from.z), Vec3::new(to.x, top, to.z));
    crosses(from, a) || crosses(a, b) || crosses(b, to)
}
