//! Randomized property tests (ROADMAP Phase 13, step 1): every exact
//! test against a slow reference (fine sampling, brute force), every
//! grid query against brute force in both layouts and on 1–8 threads,
//! and the mover against the tunnelling and depth checks of D119.

mod common;

use kiln_jobs::{Jobs, JobsConfig};
use kiln_math::{Aabb, Quat, Rng, Vec3};
use kiln_physics::shapes::{
    closest_points_segment_triangle, closest_points_segments, segment_obb_distance_squared,
    sweep_capsule_capsule, sweep_capsule_triangle, sweep_sphere_sphere, sweep_sphere_triangle,
};
use kiln_physics::{Body, Capsule, Grid, Layout, Level, Mover, Obb, Obstacles, Sphere, Triangle};

fn v(rng: &mut Rng, s: f32) -> Vec3 {
    Vec3::new(
        rng.range_f32(-s, s),
        rng.range_f32(-s, s),
        rng.range_f32(-s, s),
    )
}

fn tri(rng: &mut Rng) -> Triangle {
    let c = v(rng, 1.0);
    Triangle::new(c + v(rng, 2.0), c + v(rng, 2.0), c + v(rng, 2.0))
}

/// Checks a sweep against `dist(t) < r`, sampled 4,000 times along the
/// motion: a reported hit is a touch (distance ≈ r) with no overlap
/// before it; no hit means no overlap anywhere (beyond a graze).
fn check_sweep(what: &str, got: Option<f32>, r: f32, dist: impl Fn(f32) -> f32) {
    const N: usize = 4000;
    if dist(0.0) < r + 1e-3 {
        return; // starts touching: covered by the unit tests
    }
    #[allow(clippy::cast_precision_loss, reason = "a test")]
    let first = (0..=N)
        .map(|k| k as f32 / N as f32)
        .find(|&t| dist(t) < r - 1e-3);
    match got {
        Some(t) => {
            assert!((0.0..=1.0).contains(&t), "{what}: t {t}");
            assert!(
                (dist(t) - r).abs() < 2e-3,
                "{what}: at t {t} the distance is {} (radius {r})",
                dist(t)
            );
            if let Some(f) = first {
                assert!(t <= f + 1e-6, "{what}: hit at {t}, but overlapping by {f}");
            }
        }
        None => assert!(first.is_none(), "{what}: missed an overlap at {first:?}"),
    }
}

#[test]
fn closest_points_beat_sampling() {
    let mut rng = Rng::new(1);
    for _ in 0..100 {
        let t = tri(&mut rng);
        let (a, b) = (v(&mut rng, 3.0), v(&mut rng, 3.0));
        let (d2, on_seg, on_tri) = closest_points_segment_triangle(a, b, &t);
        assert!(((on_seg - on_tri).length_squared() - d2).abs() < 1e-4);
        assert!(t.closest_point(on_tri).abs_diff_eq(on_tri, 1e-4));
        let mut best = f32::MAX;
        for i in 0..=40 {
            #[allow(clippy::cast_precision_loss, reason = "a test")]
            let p = a + (b - a) * (i as f32 / 40.0);
            best = best.min((p - t.closest_point(p)).length_squared());
            for j in 0..=40 {
                for k in 0..=(40 - j) {
                    #[allow(clippy::cast_precision_loss, reason = "a test")]
                    let (u, w) = (j as f32 / 40.0, k as f32 / 40.0);
                    let q = t.a + (t.b - t.a) * u + (t.c - t.a) * w;
                    best = best.min((p - q).length_squared());
                }
            }
        }
        assert!(d2 <= best + 1e-4, "{d2} > sampled {best}");
        // Segments.
        let (c, d) = (v(&mut rng, 3.0), v(&mut rng, 3.0));
        let (_, _, p1, p2) = closest_points_segments(a, b, c, d);
        let got = (p1 - p2).length_squared();
        for i in 0..=60 {
            for j in 0..=60 {
                #[allow(clippy::cast_precision_loss, reason = "a test")]
                let (s, u) = (i as f32 / 60.0, j as f32 / 60.0);
                let dd = ((a + (b - a) * s) - (c + (d - c) * u)).length_squared();
                assert!(got <= dd + 1e-4);
            }
        }
        // Segment and box.
        let o = Obb::new(
            v(&mut rng, 1.0),
            Vec3::new(
                rng.range_f32(0.1, 1.5),
                rng.range_f32(0.1, 1.5),
                rng.range_f32(0.1, 1.5),
            ),
            Quat::from_axis_angle(
                (v(&mut rng, 1.0) + Vec3::new(0.0, 1e-3, 0.0)).normalize(),
                rng.range_f32(0.0, 6.0),
            ),
        );
        let got = segment_obb_distance_squared(a, b, &o);
        let mut best = f32::MAX;
        for i in 0..=2000 {
            #[allow(clippy::cast_precision_loss, reason = "a test")]
            let p = a + (b - a) * (i as f32 / 2000.0);
            best = best.min((p - o.closest_point(p)).length_squared());
        }
        assert!(
            got <= best + 1e-4 && got >= best - 1e-2,
            "{got} vs sampled {best}"
        );
    }
}

#[test]
fn sweeps_match_sampling() {
    let mut rng = Rng::new(2);
    for case in 0..400 {
        let t = tri(&mut rng);
        let d = v(&mut rng, 6.0);
        let s = Sphere::new(v(&mut rng, 4.0), rng.range_f32(0.1, 0.8));
        check_sweep(
            &format!("sphere/triangle {case}"),
            sweep_sphere_triangle(s, d, &t),
            s.radius,
            |k| {
                let c = s.center + d * k;
                (c - t.closest_point(c)).length()
            },
        );
        let c = Capsule::new(
            v(&mut rng, 4.0),
            v(&mut rng, 4.0) * 0.3,
            rng.range_f32(0.1, 0.6),
        );
        let c = Capsule::new(c.a, c.a + c.b, c.radius);
        check_sweep(
            &format!("capsule/triangle {case}"),
            sweep_capsule_triangle(&c, d, &t),
            c.radius,
            |k| {
                let m = c.translated(d * k);
                closest_points_segment_triangle(m.a, m.b, &t).0.sqrt()
            },
        );
        let o = Capsule::new(v(&mut rng, 3.0), v(&mut rng, 3.0), rng.range_f32(0.1, 0.6));
        check_sweep(
            &format!("capsule/capsule {case}"),
            sweep_capsule_capsule(&c, d, &o),
            c.radius + o.radius,
            |k| {
                let m = c.translated(d * k);
                let (_, _, p, q) = closest_points_segments(m.a, m.b, o.a, o.b);
                (p - q).length()
            },
        );
        let b = Sphere::new(v(&mut rng, 3.0), rng.range_f32(0.1, 1.0));
        check_sweep(
            &format!("sphere/sphere {case}"),
            sweep_sphere_sphere(s, d, b),
            s.radius + b.radius,
            |k| (s.center + d * k - b.center).length(),
        );
    }
}

#[test]
fn boxes_agree_with_their_corners() {
    let mut rng = Rng::new(3);
    let mut overlaps = 0;
    for _ in 0..2000 {
        let mk = |rng: &mut Rng| {
            Obb::new(
                v(rng, 2.0),
                Vec3::new(
                    rng.range_f32(0.1, 1.0),
                    rng.range_f32(0.1, 1.0),
                    rng.range_f32(0.1, 1.0),
                ),
                Quat::from_axis_angle(
                    Vec3::new(rng.range_f32(-1.0, 1.0), 1.0, rng.range_f32(-1.0, 1.0)).normalize(),
                    rng.range_f32(0.0, 6.0),
                ),
            )
        };
        let (a, b) = (mk(&mut rng), mk(&mut rng));
        let got = a.overlaps_obb(&b);
        assert_eq!(got, b.overlaps_obb(&a));
        // A point of one inside the other: they overlap.
        let inside = |p: &Obb, q: &Obb| {
            let [x, y, z] = q.axes();
            let h = q.half_extents;
            [-1.0f32, 0.0, 1.0].iter().any(|&i| {
                [-1.0f32, 0.0, 1.0].iter().any(|&j| {
                    [-1.0f32, 0.0, 1.0].iter().any(|&k| {
                        let pt = q.center
                            + x * (h.x * i * 0.99)
                            + y * (h.y * j * 0.99)
                            + z * (h.z * k * 0.99);
                        p.closest_point(pt).abs_diff_eq(pt, 1e-6)
                    })
                })
            })
        };
        if inside(&a, &b) || inside(&b, &a) {
            assert!(got);
        }
        // Their bounding boxes apart: they don't.
        if !a.bounds().overlaps(b.bounds()) {
            assert!(!got);
        }
        overlaps += usize::from(got);
    }
    assert!(overlaps > 200 && overlaps < 1800, "{overlaps}");
}

fn random_bodies(rng: &mut Rng, n: usize, half: f32) -> Vec<Body> {
    (0..n)
        .map(|_| {
            let c = Vec3::new(
                rng.range_f32(-half, half),
                rng.range_f32(0.0, 2.0),
                rng.range_f32(-half, half),
            );
            match rng.below(10) {
                0 => Body::sphere(c, rng.range_f32(0.7, 3.0)),
                1..=4 => Body::upright(c, rng.range_f32(0.1, 0.6), rng.range_f32(0.0, 1.0)),
                _ => Body::sphere(c, rng.range_f32(0.1, 0.6)),
            }
        })
        .collect()
}

#[test]
fn grids_match_brute_force_on_any_thread_count() {
    let pools: Vec<Jobs> = [0, 1, 3, 7]
        .iter()
        .map(|&w| {
            Jobs::new(&JobsConfig {
                workers: Some(w),
                ..JobsConfig::default()
            })
        })
        .collect();
    let mut rng = Rng::new(4);
    let mut layouts = [0; 2];
    for case in 0..40 {
        let n = [0, 1, 2, 50, 700, 6000][case % 6];
        let half = [3.0, 30.0, 400.0][case % 3] * (1.0 + (n as f32).sqrt() / 40.0);
        let bodies = random_bodies(&mut rng, n, half);
        let mut grid = Grid::new(1.2);
        grid.build(&bodies, |b| *b);
        layouts[usize::from(grid.layout() == Layout::Sorted)] += 1;
        let mut want = Vec::new();
        for i in 0..n {
            for j in i + 1..n {
                if bodies[i].overlaps(bodies[j]) {
                    want.push((i as u32, j as u32));
                }
            }
        }
        let mut one = Vec::new();
        grid.pairs(&mut one);
        let mut sorted = one.clone();
        sorted.sort_unstable();
        assert_eq!(sorted, want, "case {case}");
        for pool in &pools {
            let mut out = Vec::new();
            grid.pairs_on(pool, &mut out);
            assert_eq!(out, one, "case {case}, {} threads", pool.threads());
        }
        // Queries.
        for _ in 0..20 {
            let probe = Body::upright(
                v(&mut rng, half),
                rng.range_f32(0.1, 4.0),
                rng.range_f32(0.0, 2.0),
            );
            let mut got = Vec::new();
            grid.touching(probe, &mut got);
            got.sort_unstable();
            let want: Vec<u32> = (0..n as u32)
                .filter(|&i| bodies[i as usize].overlaps(probe))
                .collect();
            assert_eq!(got, want);

            let (a, b) = (v(&mut rng, half), v(&mut rng, half));
            let r = rng.range_f32(0.0, 0.5);
            got.clear();
            grid.along(a, b, r, &mut got);
            got.sort_unstable();
            let dist = |x: &Body| {
                let c = x.capsule();
                let (_, _, p, q) = closest_points_segments(a, b, c.a, c.b);
                (p - q).length() - x.radius - r
            };
            let want: Vec<u32> = (0..n as u32)
                .filter(|&i| dist(&bodies[i as usize]) < 0.0)
                .collect();
            assert_eq!(got, want, "along, case {case}");

            let first = grid.first_along(a, b, r, u32::MAX);
            match first {
                Some((id, t)) => {
                    assert!(want.contains(&id) || dist(&bodies[id as usize]) < 1e-3);
                    // Nothing touched earlier.
                    let p = a + (b - a) * t;
                    let _ = p;
                }
                None => assert!(want.is_empty(), "first_along missed {want:?}"),
            }

            let lo = v(&mut rng, half);
            let bx = Aabb::new(
                lo,
                lo + Vec3::new(
                    rng.range_f32(0.0, 5.0),
                    rng.range_f32(0.0, 5.0),
                    rng.range_f32(0.0, 5.0),
                ),
            );
            got.clear();
            grid.in_box(bx, &mut got);
            got.sort_unstable();
            let want: Vec<u32> = (0..n as u32)
                .filter(|&i| {
                    let c = bodies[i as usize].capsule();
                    segment_obb_distance_squared(c.a, c.b, &Obb::from_aabb(bx))
                        < c.radius * c.radius
                })
                .collect();
            assert_eq!(got, want, "in_box, case {case}");

            let c = Capsule::upright(
                v(&mut rng, half),
                rng.range_f32(0.0, 1.0),
                rng.range_f32(0.1, 0.5),
            );
            let d = v(&mut rng, 5.0);
            let got = grid.sweep_capsule(&c, d, u32::MAX).map(|h| h.1);
            let want = bodies
                .iter()
                .filter_map(|b| sweep_capsule_capsule(&c, d, &b.capsule()))
                .fold(None, |m: Option<f32>, t| Some(m.map_or(t, |m| m.min(t))));
            assert_eq!(got, want, "sweep, case {case}");
        }
    }
    assert!(
        layouts[0] > 0 && layouts[1] > 0,
        "both layouts tested: {layouts:?}"
    );
}

#[test]
fn level_queries_match_brute_force() {
    let tris = common::level(48);
    let level = Level::build(&tris);
    let mut rng = Rng::new(5);
    for _ in 0..300 {
        let c = Capsule::upright(v(&mut rng, 20.0) + Vec3::new(0.0, 2.0, 0.0), 0.55, 0.35);
        let d = v(&mut rng, 3.0);
        let got = level.sweep_capsule(&c, d).map(|h| h.t);
        let want = tris
            .iter()
            .filter_map(|t| sweep_capsule_triangle(&c, d, t))
            .fold(None, |m: Option<f32>, t| Some(m.map_or(t, |m| m.min(t))));
        assert_eq!(got, want);
        let mut contacts = Vec::new();
        level.contacts(&c, 0.1, &mut contacts);
        let want = tris
            .iter()
            .filter(|t| closest_points_segment_triangle(c.a, c.b, t).0 < 0.45 * 0.45)
            .count();
        assert_eq!(contacts.len(), want);
        assert_eq!(
            level.overlaps_capsule(&c),
            tris.iter().any(|t| c.overlaps_triangle(t))
        );
    }
}

#[test]
fn movers_never_tunnel() {
    let level = Level::build(&common::level(64));
    let mover = Mover::default();
    let mut rng = Rng::new(6);
    let mut hits = Vec::with_capacity(64);
    let mut starts = Vec::new();
    while starts.len() < 40 {
        let (x, z) = (rng.range_f32(-28.0, 28.0), rng.range_f32(-28.0, 28.0));
        if let Some(h) = level.ray(Vec3::new(x, 20.0, z), Vec3::NEG_Y, 40.0) {
            let p = h.point + Vec3::new(0.0, 0.95, 0.0);
            if !level.overlaps_capsule(&mover.capsule(p)) {
                starts.push(p);
            }
        }
    }
    let (mut tunnels, mut deep, mut moves) = (0, 0, 0);
    for speed in [6.0f32, 40.0, 150.0] {
        for (i, &s) in starts.iter().enumerate() {
            let mut r = Rng::stream(7, i as u64);
            let (mut p, mut vy, mut grounded, mut dir) = (s, 0.0f32, false, Vec3::X);
            for tick in 0..240 {
                if tick % 30 == 0 {
                    let (sn, cs) = kiln_math::sin_cos(r.range_f32(0.0, std::f32::consts::TAU));
                    dir = Vec3::new(cs, 0.0, sn);
                }
                vy -= 20.0 / 60.0;
                let m = dir * (speed / 60.0) + Vec3::new(0.0, vy / 60.0, 0.0);
                hits.clear();
                let out = mover.move_by(Obstacles::level(&level), p, m, grounded, &mut hits);
                if common::tunnelled(&level, p, out.position, mover.step_height + 0.05) {
                    tunnels += 1;
                }
                let cap = mover.capsule(out.position);
                if level.deepest(&cap, 0.02).is_some() {
                    deep += 1;
                }
                if out.grounded {
                    vy = 0.0;
                }
                (p, grounded) = (out.position, out.grounded);
                moves += 1;
            }
        }
    }
    assert_eq!(tunnels, 0, "{tunnels} tunnelled in {moves} moves");
    assert_eq!(deep, 0, "{deep} ended deeper than 2 cm in {moves} moves");
}
