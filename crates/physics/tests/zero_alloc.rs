//! A tick of physics makes no heap allocations once its memory is
//! reserved: grid builds (both layouts), pairs on one thread and on the
//! pool, every query, crowd separation, level rays, sweeps and contacts,
//! and the mover against the level and the crowd. Counts the whole
//! process, so it runs without the test harness (whose own threads
//! allocate).

mod common;

use kiln_alloc::CountingAlloc;
use kiln_jobs::{Jobs, JobsConfig};
use kiln_math::{Aabb, Rng, Vec3};
use kiln_physics::{Body, Grid, Layout, Level, Mover, Obstacles};

#[global_allocator]
static GLOBAL: CountingAlloc = CountingAlloc;

fn main() {
    let jobs = Jobs::new(&JobsConfig {
        workers: Some(3),
        ..JobsConfig::default()
    });
    let level = Level::build(&common::level(64));
    let mut rng = Rng::new(1);
    let n = 8000;
    let mut packed: Vec<Vec3> = (0..n)
        .map(|_| Vec3::new(rng.range_f32(-40.0, 40.0), 1.0, rng.range_f32(-40.0, 40.0)))
        .collect();
    let sparse: Vec<Vec3> = (0..n)
        .map(|i| {
            let pack = (i % 20) as f32;
            Vec3::new(
                pack * 90.0 - 900.0 + rng.range_f32(-5.0, 5.0),
                1.0,
                rng.range_f32(-5.0, 5.0) + pack * 40.0,
            )
        })
        .collect();
    let mut grid = Grid::with_capacity(1.2, n, n * 8);
    let mut pairs = Vec::with_capacity(n * 8);
    let mut ids = Vec::with_capacity(n);
    let mut pushes = Vec::with_capacity(n);
    let mut hits = Vec::with_capacity(64);
    let mut contacts = Vec::with_capacity(256);
    let mover = Mover::default();
    let mut layouts = [false; 2];
    let mut tick = |round: u32, packed: &mut Vec<Vec3>, grid: &mut Grid| {
        let bodies: &[Vec3] = if round.is_multiple_of(2) {
            packed
        } else {
            &sparse
        };
        grid.build(bodies, |&p| Body::upright(p, 0.4, 0.5));
        layouts[usize::from(grid.layout() == Layout::Sorted)] = true;
        grid.pairs(&mut pairs);
        grid.pairs_on(&jobs, &mut pairs);
        ids.clear();
        grid.touching(Body::sphere(Vec3::new(0.0, 1.0, 0.0), 6.0), &mut ids);
        grid.in_reach(3.0, 3.0, 9.0, &mut ids);
        grid.in_box(Aabb::new(Vec3::splat(-5.0), Vec3::splat(5.0)), &mut ids);
        grid.along(
            Vec3::new(-30.0, 1.0, 0.0),
            Vec3::new(30.0, 1.0, 2.0),
            0.1,
            &mut ids,
        );
        std::hint::black_box(grid.first_along(
            Vec3::new(-30.0, 1.0, 0.0),
            Vec3::new(30.0, 1.0, 2.0),
            0.1,
            0,
        ));
        grid.separate(Some(&jobs), 0.4, &mut pushes);
        if round.is_multiple_of(2) {
            for (p, d) in packed.iter_mut().zip(&pushes) {
                *p += *d;
            }
        }
        std::hint::black_box(level.ray(Vec3::new(1.0, 30.0, 2.0), Vec3::NEG_Y, 60.0));
        std::hint::black_box(level.ray_any(Vec3::new(-30.0, 2.0, 0.0), Vec3::X, 60.0));
        contacts.clear();
        level.contacts(&mover.capsule(Vec3::new(0.0, 1.0, 0.0)), 0.2, &mut contacts);
        let mut p = Vec3::new(0.0, 3.0, 0.0);
        let mut grounded = false;
        for _ in 0..20 {
            hits.clear();
            let out = mover.move_by(
                Obstacles::with_bodies(&level, grid, u32::MAX),
                p,
                Vec3::new(0.3, -0.05, 0.1),
                grounded,
                &mut hits,
            );
            (p, grounded) = (out.position, out.grounded);
        }
    };
    // Warm up: the pool's threads, both layouts' high-water marks.
    for r in 0..20 {
        tick(r, &mut packed, &mut grid);
    }
    let grew = grid.grew();
    let before = kiln_alloc::stats();
    for r in 0..200 {
        tick(r, &mut packed, &mut grid);
    }
    let d = kiln_alloc::stats().since(before);
    assert!(
        d.heap_requests() == 0 && d.frees == 0,
        "physics touched the heap: {d:?}"
    );
    assert_eq!(grid.grew(), grew);
    assert!(layouts[0] && layouts[1], "both layouts ran: {layouts:?}");
    println!("physics zero_alloc: ok (200 ticks, both grid layouts: 0 allocations)");
}
