//! The end-to-end test (D121): a scripted run (a crowd that walks to a
//! point and pushes apart, and characters walking a generated level,
//! blocked by the level and the crowd) hashed after every tick. The final
//! hash is checked in: CI runs this on Linux and Windows, and here it
//! runs on 1, 2, 4 and 8 threads. A change to any physics result changes
//! the hash: check that the change was meant, then update [`GOLDEN`].

mod common;

use kiln_jobs::{Jobs, JobsConfig};
use kiln_math::{Rng, Vec3, sin_cos};
use kiln_physics::{Body, Grid, Level, Mover, Obstacles};

/// The hash of the scripted run (Linux, `native` and `x86-64-v3`,
/// 2026-12-09).
const GOLDEN: u64 = 0x21f9_2b51_0fe7_5f6c;

const MONSTERS: usize = 3000;
const CHARACTERS: usize = 24;
const TICKS: usize = 240;

/// FNV-1a over 32-bit words: plain, the same everywhere.
fn mix(h: &mut u64, v: f32) {
    // −0 and +0 hash alike (D61).
    let bits = if v == 0.0 { 0 } else { v.to_bits() };
    *h ^= u64::from(bits);
    *h = h.wrapping_mul(0x0100_0000_01b3);
}

fn run(jobs: &Jobs, level: &Level) -> u64 {
    let mut rng = Rng::new(42);
    let mut monsters: Vec<Vec3> = (0..MONSTERS)
        .map(|_| {
            let (x, z) = (rng.range_f32(-25.0, 25.0), rng.range_f32(-25.0, 25.0));
            Vec3::new(x, common::height(x, z) + 0.9, z)
        })
        .collect();
    let mover = Mover::default();
    let mut chars: Vec<(Vec3, f32, bool)> = (0..CHARACTERS)
        .map(|i| {
            #[allow(clippy::cast_precision_loss, reason = "a small count")]
            let (s, c) = sin_cos(i as f32 * 0.7);
            let (x, z) = (c * 12.0, s * 12.0);
            let ground = level
                .ray(Vec3::new(x, 30.0, z), Vec3::NEG_Y, 60.0)
                .map_or(0.0, |h| h.point.y);
            (Vec3::new(x, ground + 0.95, z), 0.0, false)
        })
        .collect();
    let mut grid = Grid::with_capacity(1.2, MONSTERS + CHARACTERS, MONSTERS * 8);
    let mut pushes = Vec::with_capacity(MONSTERS + CHARACTERS);
    let mut hits = Vec::with_capacity(64);
    let mut h = 0xcbf2_9ce4_8422_2325u64;
    for tick in 0..TICKS {
        // The crowd walks to the middle at 3 m/s, staying on the floor.
        for m in &mut monsters {
            let to = Vec3::new(-m.x, 0.0, -m.z);
            let l = to.length();
            if l > 0.5 {
                *m += to * (3.0 / 60.0 / l);
            }
            m.y = common::height(m.x, m.z) + 0.9;
        }
        // Monsters and characters in one grid; the characters are last.
        grid.build_with(MONSTERS + CHARACTERS, |i| {
            if i < MONSTERS {
                Body::upright(monsters[i], 0.4, 0.5)
            } else {
                Body::upright(chars[i - MONSTERS].0, mover.radius, mover.half_height)
            }
        });
        grid.separate(Some(jobs), 0.4, &mut pushes);
        for (m, p) in monsters.iter_mut().zip(&pushes) {
            *m += *p;
        }
        // Each character walks its own way, turning every second.
        for (i, c) in chars.iter_mut().enumerate() {
            #[allow(clippy::cast_precision_loss, reason = "small counts")]
            let (s, co) = sin_cos((i * 31 + tick / 60) as f32 * 1.3);
            let speed = if i % 4 == 0 { 40.0 } else { 6.0 };
            c.1 = if c.2 { 0.0 } else { c.1 - 20.0 / 60.0 };
            let motion = Vec3::new(co * speed, 0.0, s * speed) * (1.0 / 60.0)
                + Vec3::new(0.0, c.1 / 60.0, 0.0);
            hits.clear();
            #[allow(clippy::cast_possible_truncation, reason = "a small count")]
            let me = (MONSTERS + i) as u32;
            let out = mover.move_by(
                Obstacles::with_bodies(level, &grid, me),
                c.0,
                motion,
                c.2,
                &mut hits,
            );
            c.0 = out.position;
            c.2 = out.grounded;
            for hit in &hits {
                mix(&mut h, hit.normal.x);
                mix(&mut h, hit.normal.z);
            }
        }
        for m in &monsters {
            mix(&mut h, m.x);
            mix(&mut h, m.z);
        }
        for c in &chars {
            mix(&mut h, c.0.x);
            mix(&mut h, c.0.y);
            mix(&mut h, c.0.z);
        }
    }
    h
}

#[test]
fn the_scripted_run_is_the_same_everywhere() {
    let level = Level::build(&common::level(64));
    let hashes: Vec<u64> = [0, 1, 3, 7]
        .iter()
        .map(|&w| {
            let jobs = Jobs::new(&JobsConfig {
                workers: Some(w),
                ..JobsConfig::default()
            });
            run(&jobs, &level)
        })
        .collect();
    assert!(
        hashes.iter().all(|&x| x == hashes[0]),
        "thread counts disagree: {hashes:016x?}"
    );
    assert_eq!(
        hashes[0], GOLDEN,
        "the scripted run's hash changed: {:#018x}",
        hashes[0]
    );
}
