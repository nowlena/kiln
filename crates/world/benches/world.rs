//! What kiln-world costs: `cargo bench -p kiln-world`. ROADMAP Phase 12's
//! "Measure it" list, on the code as built (D109–D111, D113 measured the
//! research's scratch versions):
//! - stores at 10,000 and 100,000 things: spawn, move, extract to 48-byte
//!   instances, look up, despawn + spawn churn (with its allocations),
//!   `retain`, snapshot and restore, the state hash;
//! - effects: 1,000 / 10,000 / 100,000 monsters with ~10 effects each,
//!   ticked in steady state;
//! - a hierarchy of 100,000 nodes: everything moved, 1% moved, nothing.
//!
//! Each case reports the best of many runs. CPU numbers decide on an
//! `x86-64-v3` build (D80); run it both ways:
//! `RUSTFLAGS="-C target-cpu=x86-64-v3" CARGO_TARGET_DIR=<scratch>/v3 cargo bench -p kiln-world`.

use kiln_alloc::CountingAlloc;
use kiln_core::Handle;
use kiln_math::{Quat, Rng, Transform, Vec3};
use kiln_replay::StateHasher;
use kiln_world::{Effect, Effects, Hierarchy, NodeHandle, Stacking, Store};
use std::hint::black_box;
use std::time::Instant;

#[global_allocator]
static GLOBAL: CountingAlloc = CountingAlloc;

/// D109's thing: 64 bytes.
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
#[repr(C)]
struct Thing {
    pos: [f32; 3],
    vel: [f32; 3],
    rot: [f32; 4],
    hp: f32,
    tint: u32,
    mesh: u32,
    pad: [u32; 3],
}

/// The renderer's 48-byte instance (D75), copied here so this bench
/// needn't build the GPU crates.
#[derive(Clone, Copy, Default)]
#[repr(C)]
struct Instance {
    position: [f32; 3],
    tint: u32,
    rotation: [f32; 4],
    scale: [f32; 3],
    values: u32,
}

fn thing(r: &mut Rng) -> Thing {
    Thing {
        pos: [r.range_f32(-100.0, 100.0), 0.0, r.range_f32(-100.0, 100.0)],
        vel: [r.range_f32(-2.0, 2.0), 0.0, r.range_f32(-2.0, 2.0)],
        rot: [0.0, 0.0, 0.0, 1.0],
        hp: 100.0,
        tint: r.next_u32(),
        mesh: 0,
        pad: [0; 3],
    }
}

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
    let ns = secs * 1e9 / ops as f64;
    println!("  {name:<46} {:>10.1} µs  {ns:>7.2} ns each", secs * 1e6);
}

fn allocs() -> u64 {
    kiln_alloc::thread_stats().heap_requests()
}

/// A store of `n` that has been churned: half removed and re-added, so its
/// order is that of a game that has been running (D109).
fn churned(n: usize, r: &mut Rng) -> (Store<Thing>, Vec<Handle<Thing>>) {
    let mut s = Store::with_capacity(n);
    let mut hs: Vec<_> = (0..n).map(|_| s.add(thing(r))).collect();
    for _ in 0..n / 2 {
        #[allow(clippy::cast_possible_truncation, reason = "n is small")]
        let i = r.below(n as u32) as usize;
        s.remove(hs[i]);
        hs[i] = s.add(thing(r));
    }
    (s, hs)
}

#[inline(never)]
fn stores(n: usize) {
    println!("stores, {n} things of 64 bytes:");
    let mut r = Rng::new(1);
    let things: Vec<Thing> = (0..n).map(|_| thing(&mut r)).collect();
    let mut a = 0;
    let t = best(20, || {
        let mut s = Store::with_capacity(n);
        let before = allocs();
        for &x in &things {
            s.add(x);
        }
        a = allocs() - before;
        black_box(&s);
    });
    report("spawn, first fill (room reserved)", t, n);
    println!("    allocations: {a}");

    let (mut s, hs) = churned(n, &mut r);
    let dt = 1.0 / 60.0;
    let t = best(50, || {
        for x in black_box(&mut s).as_mut_slice() {
            for k in 0..3 {
                x.pos[k] += x.vel[k] * dt;
            }
        }
    });
    report("move: pos += vel * dt", t, n);

    let mut out = vec![Instance::default(); n];
    let t = best(50, || {
        for (o, x) in out.iter_mut().zip(black_box(&s).as_slice()) {
            *o = Instance {
                position: x.pos,
                tint: x.tint,
                rotation: x.rot,
                scale: [1.0; 3],
                values: 0,
            };
        }
        black_box(&out);
    });
    report("extract to 48-byte instances", t, n);

    let picks: Vec<Handle<Thing>> = (0..10_000)
        .map(|_| {
            #[allow(clippy::cast_possible_truncation, reason = "n is small")]
            hs[r.below(n as u32) as usize]
        })
        .collect();
    let t = best(50, || {
        let mut sum = 0.0;
        for &h in black_box(&picks) {
            sum += s.get(h).map_or(0.0, |x| x.hp);
        }
        black_box(sum);
    });
    report("look up by handle (10,000 random)", t, 10_000);

    let mut hs = hs;
    let mut a = 0;
    let rounds = 10_000;
    let t = best(20, || {
        let before = allocs();
        for _ in 0..rounds {
            #[allow(clippy::cast_possible_truncation, reason = "n is small")]
            let i = r.below(n as u32) as usize;
            s.remove(hs[i]);
            hs[i] = s.add(things[i]);
        }
        a = allocs() - before;
    });
    report("despawn + spawn", t, rounds);
    println!("    allocations in steady state: {a}");

    // Remove 1% with retain, then put them back (timed together).
    let t = best(20, || {
        let mut k = 0u32;
        s.retain(|_, _| {
            k = k.wrapping_add(1);
            !k.is_multiple_of(100)
        });
        while s.len() < n {
            s.add(things[s.len()]);
        }
    });
    report("retain dropping 1% + re-adding them", t, n);

    let mut snap = s.clone();
    let t = best(30, || snap.clone_from(black_box(&s)));
    report("snapshot (clone_from into a kept copy)", t, n);
    let t = best(30, || s.clone_from(black_box(&snap)));
    report("restore", t, n);
    let t = best(30, || {
        let mut h = StateHasher::new();
        black_box(&s).hash_into(&mut h);
        black_box(h.finish());
    });
    report("state hash (hash_into: things + handles)", t, n);
    let t = best(30, || {
        let mut h = StateHasher::new();
        kiln_world::hash_pod(&mut h, black_box(&s).as_slice());
        black_box(h.finish());
    });
    report("state hash, things only (hash_pod)", t, n);
}

#[derive(Clone, Copy)]
struct Monster {
    hp: f32,
}

/// D110's case: effects land at random, last 2-6 s, ~10 alive a monster;
/// two damage kinds summed, slows take the strongest. Timed in steady
/// state (after 600 ticks).
#[inline(never)]
fn effects(monsters: usize) {
    let mut r = Rng::new(2);
    let mut store = Store::with_capacity(monsters);
    let hs: Vec<_> = (0..monsters)
        .map(|_| store.add(Monster { hp: 1e9 }))
        .collect();
    let cap = monsters * 16;
    let mut poison: Effects<Monster, f32> =
        Effects::with_capacity(Stacking::Separate, cap, monsters);
    let mut burn: Effects<Monster, f32> = Effects::with_capacity(Stacking::Separate, cap, monsters);
    let mut slow: Effects<Monster, f32> = Effects::with_capacity(Stacking::Separate, cap, monsters);
    let mut damage = vec![0.0f32; monsters];
    let mut slowest = vec![0.0f32; monsters];
    // ~10 alive per monster with lifetimes of 120-360 ticks (mean 240):
    // 10 / 240 new effects per monster per tick, over three kinds.
    #[allow(clippy::cast_precision_loss, reason = "counts")]
    let per_tick = (monsters as f32 * 10.0 / 240.0).round() as usize;
    let mut tick = 0u64;
    let mut step = |r: &mut Rng, tick: u64, timed: bool| -> (f64, usize) {
        for _ in 0..per_tick {
            #[allow(clippy::cast_possible_truncation, reason = "small")]
            let target = hs[r.below(monsters as u32) as usize];
            let e = Effect::new(target, tick, 120 + r.below(241), r.range_f32(0.1, 1.0));
            match r.below(3) {
                0 => poison.add(e),
                1 => burn.add(e),
                _ => slow.add(e),
            }
        }
        #[allow(clippy::disallowed_methods, reason = "a benchmark times itself")]
        let t = Instant::now();
        damage.fill(0.0);
        slowest.fill(0.0);
        poison.tick_sum(tick, &store, &mut damage);
        burn.tick_sum(tick, &store, &mut damage);
        slow.tick_max(tick, &store, &mut slowest);
        for (m, d) in store.as_mut_slice().iter_mut().zip(&damage) {
            m.hp -= d;
        }
        let secs = t.elapsed().as_secs_f64();
        let live = poison.len() + burn.len() + slow.len();
        (if timed { secs } else { 0.0 }, live)
    };
    for _ in 0..600 {
        step(&mut r, tick, false);
        tick += 1;
    }
    let before = allocs();
    let mut best_t = f64::MAX;
    let mut live = 0;
    for _ in 0..200 {
        let (t, l) = step(&mut r, tick, true);
        if t < best_t {
            (best_t, live) = (t, l);
        }
        tick += 1;
    }
    let a = allocs() - before;
    println!(
        "effects, {monsters} monsters, {live} live effects ({:.1} each), 3 kinds:",
        live as f64 / monsters as f64
    );
    report("a tick (sum 2 kinds, max 1, apply)", best_t, live);
    println!("    allocations over 200 ticks: {a}");
}

/// D111's case: 10,000 lone roots, 10,000 ships with 4 turrets each and a
/// barrel on each turret: 100,000 nodes, three levels.
#[inline(never)]
fn hierarchy() {
    let mut r = Rng::new(3);
    let mut h = Hierarchy::with_capacity(100_000);
    let mut ships: Vec<NodeHandle> = Vec::new();
    let mut all: Vec<NodeHandle> = Vec::new();
    let at = |r: &mut Rng| {
        Transform::from_translation(Vec3::new(
            r.range_f32(-1.0, 1.0),
            r.range_f32(-1.0, 1.0),
            r.range_f32(-1.0, 1.0),
        ))
        .with_rotation(Quat::from_rotation_y(r.range_f32(0.0, 6.0)))
    };
    for _ in 0..10_000 {
        all.push(h.add(None, at(&mut r)));
    }
    for _ in 0..10_000 {
        let ship = h.add(None, at(&mut r));
        ships.push(ship);
        all.push(ship);
        for _ in 0..4 {
            let turret = h.add(Some(ship), at(&mut r));
            all.push(turret);
            all.push(h.add(Some(turret), at(&mut r)));
        }
    }
    assert_eq!(h.len(), 100_000);
    h.update();
    println!("hierarchy, 100,000 nodes (10,000 roots, 10,000 ships × 4 turrets × barrel):");
    let mut upd = f64::MAX;
    for _ in 0..30 {
        for &n in &all {
            let l = h.local(n).unwrap_or_default();
            h.set_local(n, l);
        }
        upd = upd.min(best(1, || h.update()));
    }
    report("update, every node moved", upd, 100_000);
    let mut upd = f64::MAX;
    for _ in 0..30 {
        for &s in ships.iter().step_by(100) {
            let l = h.local(s).unwrap_or_default();
            h.set_local(s, l);
        }
        upd = upd.min(best(1, || h.update()));
    }
    report("update, 1% of ships moved", upd, 100_000);
    let t = best(30, || h.update());
    report("update, nothing moved", t, 100_000);
}

fn main() {
    println!("kiln-world benchmarks (release, best of many runs)");
    stores(10_000);
    stores(100_000);
    effects(1_000);
    effects(10_000);
    effects(100_000);
    hierarchy();
}
