//! What kiln-physics costs: `cargo bench -p kiln-physics`. ROADMAP Phase
//! 13's "Measure it" list, on the code as built (D116–D120 measured the
//! research's scratch versions):
//! - the grid: build and every pair at 1,000 / 10,000 / 100,000 bodies,
//!   packed and spread out, on one thread and on the pool; a tower's
//!   reach; the shoot-'em-up (a grid of bullets, the enemies ask);
//! - a level (as loaded from baked records): build, rays, line of sight,
//!   box queries, capsule sweeps;
//! - the mover: µs per move and tunnelling at 6, 40 and 150 m/s;
//! - crowd separation on 1, 2, 4 and 8 threads.
//!
//! Each case reports the best of many runs. CPU numbers decide on an
//! `x86-64-v3` build (D80); run it both ways:
//! `RUSTFLAGS="-C target-cpu=x86-64-v3" CARGO_TARGET_DIR=<scratch>/v3 cargo bench -p kiln-physics`.

#[path = "../tests/common/mod.rs"]
mod common;

use kiln_alloc::CountingAlloc;
use kiln_jobs::{Jobs, JobsConfig};
use kiln_math::{Rng, Vec3, sin_cos};
use kiln_physics::{Body, Capsule, Grid, Level, Mover, Obstacles};
use std::hint::black_box;
use std::time::Instant;

#[global_allocator]
static GLOBAL: CountingAlloc = CountingAlloc;

/// Runs `f` `runs` times, returns the best time in seconds.
fn best(runs: usize, mut f: impl FnMut()) -> f64 {
    let mut best = f64::MAX;
    for _ in 0..runs {
        #[allow(clippy::disallowed_methods, reason = "a benchmark times itself")]
        let t = Instant::now();
        f();
        best = best.min(t.elapsed().as_secs_f64());
    }
    best
}

#[allow(clippy::cast_precision_loss, reason = "counts")]
fn report(name: &str, secs: f64, ops: usize) {
    let ns = secs * 1e9 / ops.max(1) as f64;
    println!("  {name:<52} {:>10.1} µs  {ns:>9.1} ns each", secs * 1e6);
}

fn pool(threads: usize) -> Jobs {
    Jobs::new(&JobsConfig {
        workers: Some(threads - 1),
        ..JobsConfig::default()
    })
}

/// D116's crowd: radius 0.3–0.6 m, 1.5 m² each; or 40 packs over 2 km.
fn bodies(n: usize, sparse: bool, seed: u64) -> Vec<Body> {
    let mut rng = Rng::new(seed);
    #[allow(clippy::cast_precision_loss, reason = "counts")]
    let half = (n as f32 * 1.5).sqrt() * 0.5;
    let packs: Vec<Vec3> = (0..40)
        .map(|_| {
            Vec3::new(
                rng.range_f32(-900.0, 900.0),
                0.0,
                rng.range_f32(-900.0, 900.0),
            )
        })
        .collect();
    #[allow(clippy::cast_precision_loss, reason = "counts")]
    let per = (n as f32 / 40.0 * 1.5).sqrt() * 0.5;
    (0..n)
        .map(|i| {
            let c = if sparse {
                packs[i % 40] + Vec3::new(rng.range_f32(-per, per), 0.0, rng.range_f32(-per, per))
            } else {
                Vec3::new(
                    rng.range_f32(-half, half),
                    rng.range_f32(0.0, 0.05),
                    rng.range_f32(-half, half),
                )
            };
            Body::sphere(c, rng.range_f32(0.3, 0.6))
        })
        .collect()
}

#[inline(never)]
fn grid_cases(jobs8: &Jobs) {
    println!("grid (cell 1.2 m), best of 30:");
    for (n, sparse) in [
        (1_000, false),
        (10_000, false),
        (100_000, false),
        (10_000, true),
        (100_000, true),
    ] {
        let b = bodies(n, sparse, 7);
        let mut g = Grid::with_capacity(1.2, n, n * 4);
        let mut out = Vec::with_capacity(n * 4);
        g.build(&b, |x| *x);
        g.pairs(&mut out);
        let label = if sparse { "spread" } else { "packed" };
        let layout = g.layout();
        let pairs = out.len();
        report(
            &format!("{label} {n}: build ({layout:?})"),
            best(30, || g.build(&b, |x| *x)),
            n,
        );
        report(
            &format!("{label} {n}: build + pairs ({pairs} pairs)"),
            best(30, || {
                g.build(&b, |x| *x);
                g.pairs(&mut out);
            }),
            n,
        );
        report(
            &format!("{label} {n}: build + pairs on 8 threads"),
            best(30, || {
                g.build(&b, |x| *x);
                g.pairs_on(jobs8, &mut out);
            }),
            n,
        );
    }
    // A tower's reach: 200 towers, 9 m, in a packed 10,000.
    let b = bodies(10_000, false, 3);
    let mut g = Grid::new(1.2);
    g.build(&b, |x| *x);
    let mut found = Vec::with_capacity(100_000);
    let t = best(30, || {
        found.clear();
        for k in 0..200 {
            let c = b[k * 37].center;
            g.in_reach(c.x, c.z, 9.0, &mut found);
        }
    });
    report(
        &format!("200 towers' reach, 9 m ({} found)", found.len()),
        t,
        200,
    );
    // The shoot-'em-up: 1,000 enemies, 10,000 bullets on a 60 × 34 m screen.
    let mut rng = Rng::new(5);
    let bullets: Vec<Vec3> = (0..10_000)
        .map(|_| Vec3::new(rng.range_f32(-30.0, 30.0), 0.0, rng.range_f32(-17.0, 17.0)))
        .collect();
    let enemies: Vec<Body> = (0..1_000)
        .map(|_| {
            Body::sphere(
                Vec3::new(rng.range_f32(-30.0, 30.0), 0.0, rng.range_f32(-17.0, 17.0)),
                rng.range_f32(0.4, 1.2),
            )
        })
        .collect();
    let mut gb = Grid::with_capacity(0.5, 10_000, 0);
    let t = best(30, || {
        gb.build(&bullets, |&p| Body::sphere(p, 0.1));
        found.clear();
        for e in &enemies {
            gb.touching(*e, &mut found);
        }
    });
    report(
        &format!(
            "shmup: 10,000 bullets gridded, 1,000 enemies ask ({})",
            found.len()
        ),
        t,
        1_000,
    );
}

#[inline(never)]
fn level_cases() -> Level {
    println!("level (generated, as loaded from baked records):");
    for size in [64usize, 128, 256] {
        let tris = common::level(size);
        let t = best(if size == 256 { 3 } else { 10 }, || {
            black_box(Level::build(&tris));
        });
        report(
            &format!("build {size} m ({} triangles)", tris.len()),
            t,
            tris.len(),
        );
    }
    let built = Level::build(&common::level(256));
    let (nodes, tris) = built.to_records();
    let level = Level::from_records(&nodes, &tris).expect("valid");
    let t = best(10, || {
        black_box(Level::from_records(&nodes, &tris).expect("valid"));
    });
    report(
        &format!("load from records ({:.1} MB)", level.memory() as f64 / 1e6),
        t,
        1,
    );
    let mut rng = Rng::new(9);
    let (mut pick, mut sight, mut short) = (Vec::new(), Vec::new(), Vec::new());
    for _ in 0..10_000 {
        let o = Vec3::new(
            rng.range_f32(-100.0, 100.0),
            30.0,
            rng.range_f32(-100.0, 100.0),
        );
        let d = Vec3::new(rng.range_f32(-0.3, 0.3), -1.0, rng.range_f32(-0.3, 0.3)).normalize();
        pick.push((o, d, 100.0f32));
        let (s, c) = sin_cos(rng.range_f32(0.0, std::f32::consts::TAU));
        let o2 = Vec3::new(
            rng.range_f32(-100.0, 100.0),
            2.0,
            rng.range_f32(-100.0, 100.0),
        );
        sight.push((o2, Vec3::new(c, 0.0, s), 60.0f32));
        short.push((o2, Vec3::new(c, -0.05, s).normalize(), 5.0f32));
    }
    for (name, rays) in [
        ("ray: picking, down from 30 m", &pick),
        ("ray: line of sight, 60 m", &sight),
        ("ray: a bullet's 5 m", &short),
    ] {
        let t = best(20, || {
            for &(o, d, m) in rays {
                black_box(level.ray(o, d, m));
            }
        });
        report(name, t, rays.len());
    }
    let t = best(20, || {
        for &(o, d, m) in &sight {
            black_box(level.ray_any(o, d, m));
        }
    });
    report("ray_any: line of sight, 60 m", t, sight.len());
    let mut found = Vec::with_capacity(1024);
    let boxes: Vec<Vec3> = (0..10_000)
        .map(|_| {
            Vec3::new(
                rng.range_f32(-100.0, 100.0),
                0.0,
                rng.range_f32(-100.0, 100.0),
            )
        })
        .collect();
    let t = best(20, || {
        for &c in &boxes {
            found.clear();
            level.query(
                kiln_math::Aabb::new(
                    c - Vec3::new(0.85, 1.0, 0.85),
                    c + Vec3::new(0.85, 2.5, 0.85),
                ),
                &mut found,
            );
        }
    });
    report("box query, a character's move", t, boxes.len());
    let t = best(20, || {
        for (i, &c) in boxes.iter().enumerate() {
            let cap = Capsule::upright(c + Vec3::new(0.0, 1.5, 0.0), 0.55, 0.35);
            #[allow(clippy::cast_precision_loss, reason = "an angle")]
            let (s, co) = sin_cos(i as f32);
            black_box(level.sweep_capsule(&cap, Vec3::new(co * 0.5, -0.05, s * 0.5)));
        }
    });
    report("capsule sweep, 0.5 m", t, boxes.len());
    level
}

#[inline(never)]
fn mover_cases() {
    let level = Level::build(&common::level(128));
    let mover = Mover::default();
    let mut rng = Rng::new(21);
    let mut starts = Vec::new();
    while starts.len() < 300 {
        let (x, z) = (rng.range_f32(-55.0, 55.0), rng.range_f32(-55.0, 55.0));
        if let Some(h) = level.ray(Vec3::new(x, 20.0, z), Vec3::NEG_Y, 40.0) {
            let p = h.point + Vec3::new(0.0, 0.95, 0.0);
            if !level.overlaps_capsule(&mover.capsule(p)) {
                starts.push(p);
            }
        }
    }
    println!(
        "mover: 300 characters × 600 ticks, level of {} triangles:",
        level.triangles().len()
    );
    let mut hits = Vec::with_capacity(64);
    for speed in [6.0f32, 40.0, 150.0] {
        let mut us = Vec::with_capacity(300 * 600);
        let (mut tunnels, mut deep) = (0, 0);
        for (i, &s) in starts.iter().enumerate() {
            let mut r = Rng::stream(5, i as u64);
            let (mut p, mut vy, mut grounded, mut dir) = (s, 0.0f32, false, Vec3::X);
            for tick in 0..600 {
                if tick % 30 == 0 {
                    let (sn, c) = sin_cos(r.range_f32(0.0, std::f32::consts::TAU));
                    dir = Vec3::new(c, 0.0, sn);
                }
                // Turned back at the level's edge, so every move meets it.
                if p.x.abs() > 55.0 {
                    dir.x = -p.x.signum() * dir.x.abs();
                }
                if p.z.abs() > 55.0 {
                    dir.z = -p.z.signum() * dir.z.abs();
                }
                vy = if grounded { 0.0 } else { vy - 20.0 / 60.0 };
                let m = dir * (speed / 60.0) + Vec3::new(0.0, (vy - 20.0 / 60.0) / 60.0, 0.0);
                hits.clear();
                #[allow(clippy::disallowed_methods, reason = "a benchmark times itself")]
                let t0 = Instant::now();
                let out = mover.move_by(Obstacles::level(&level), p, m, grounded, &mut hits);
                us.push(t0.elapsed().as_secs_f64() * 1e6);
                if common::tunnelled(&level, p, out.position, mover.step_height + 0.05) {
                    tunnels += 1;
                }
                if level.deepest(&mover.capsule(out.position), 0.02).is_some() {
                    deep += 1;
                }
                (p, grounded) = (out.position, out.grounded);
            }
        }
        us.sort_by(f64::total_cmp);
        let n = us.len();
        #[allow(clippy::cast_precision_loss, reason = "counts")]
        let mean = us.iter().sum::<f64>() / n as f64;
        println!(
            "  {speed:>5} m/s: {mean:5.2} µs mean, p50 {:5.2}, p99 {:5.2}; tunnelled {tunnels}, deeper than 2 cm {deep} (of {n})",
            us[n / 2],
            us[n * 99 / 100]
        );
    }
}

#[inline(never)]
fn crowd_cases() {
    println!("crowd separation (walk to a point, push apart), µs a tick (mean of ticks 60-180):");
    for n in [10_000usize, 100_000] {
        let start = bodies(n, false, 9);
        let mut first = None;
        for threads in [1usize, 2, 4, 8] {
            let jobs = pool(threads);
            let mut b: Vec<Vec3> = start.iter().map(|x| x.center).collect();
            let mut g = Grid::with_capacity(1.2, n, 0);
            let mut push = Vec::with_capacity(n);
            let mut total = 0.0;
            for tick in 0..180 {
                #[allow(clippy::disallowed_methods, reason = "a benchmark times itself")]
                let t0 = Instant::now();
                for p in &mut b {
                    let l = Vec3::new(p.x, 0.0, p.z).length();
                    if l > 0.5 {
                        *p -= Vec3::new(p.x, 0.0, p.z) * (3.0 / 60.0 / l);
                    }
                }
                g.build(&b, |&p| Body::sphere(p, 0.45));
                g.separate(Some(&jobs), 0.4, &mut push);
                for (p, d) in b.iter_mut().zip(&push) {
                    *p += *d;
                }
                if tick >= 60 {
                    total += t0.elapsed().as_secs_f64();
                }
            }
            let h = b.iter().fold(0u64, |h, p| {
                h.rotate_left(7) ^ u64::from(p.x.to_bits()) ^ (u64::from(p.z.to_bits()) << 32)
            });
            let same = *first.get_or_insert(h) == h;
            report(
                &format!("{n} bodies, {threads} threads (same bits: {same})"),
                total / 120.0,
                n,
            );
        }
    }
}

fn main() {
    let jobs8 = pool(8);
    grid_cases(&jobs8);
    black_box(level_cases());
    mover_cases();
    crowd_cases();
}
