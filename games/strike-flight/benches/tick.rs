//! What Strike Flight's own code costs: `cargo bench -p strike-flight`
//! (D138's budgets: CPU frame p99 under 4 ms). CPU numbers decide on an
//! `x86-64-v3` build (D80): run it both ways,
//! `RUSTFLAGS="-C target-cpu=x86-64-v3" CARGO_TARGET_DIR=<scratch>/v3 cargo bench -p strike-flight`.
//!
//! - a tick of the simulation over a whole run of the level (a bot that
//!   weaves and fires), per tick: mean, p99, worst; then the boss's
//!   densest stage on its own;
//! - writing the instances after a tick (the view), and the ground;
//! - a snapshot (a clone) and the state hash;
//! - making the sound effects at start-up.
//!
//! Each tick's time is the best of several identical runs (the run is
//! deterministic, so tick `t` is the same work every time). The bot is
//! kept invulnerable so it flies the whole level (and the enemies keep
//! firing: they hold fire while the player is down).

use kiln::StateHasher;
use kiln::alloc::CountingAlloc;
use kiln::math::{Vec2, sin_cos};
use kiln::render::Meshes;
use std::hint::black_box;
use std::time::Instant;
use strike_flight::level::{PATTERNS, Script};
use strike_flight::sim::{Controls, Sim};
use strike_flight::view::View;

#[global_allocator]
static GLOBAL: CountingAlloc = CountingAlloc;

/// A bot that weaves and fires: controls from the tick number only.
#[allow(clippy::cast_precision_loss, reason = "tick numbers")]
fn bot(t: u64) -> Controls {
    let (s, c) = sin_cos(t as f32 * 0.021);
    Controls {
        dir: Vec2::new(s, c * 0.4),
        fire: true,
        bomb: t % 900 == 600,
        slow: t % 300 < 60,
    }
}

#[allow(clippy::disallowed_methods, reason = "a benchmark times itself")]
fn now() -> Instant {
    Instant::now()
}

/// Per-tick times (µs) of `ticks` ticks, best of `runs` runs, and what
/// `after` costs after each tick (also best of runs).
fn per_tick(
    script: &Script,
    ticks: usize,
    runs: usize,
    mut after: impl FnMut(&Sim),
) -> (Vec<f64>, Vec<f64>, Sim) {
    let mut step = vec![f64::MAX; ticks];
    let mut extra = vec![f64::MAX; ticks];
    let mut sim = Sim::new();
    for _ in 0..runs {
        sim.reset(7);
        for t in 0..ticks {
            let c = bot(t as u64);
            // Never hit: the bot flies the whole level.
            sim.player.safe = 2;
            let a = now();
            sim.step(script, black_box(c));
            let b = now();
            after(&sim);
            let e = now();
            step[t] = step[t].min((b - a).as_secs_f64() * 1e6);
            extra[t] = extra[t].min((e - b).as_secs_f64() * 1e6);
        }
    }
    (step, extra, sim)
}

/// Mean, p99 and worst of `xs`.
#[allow(clippy::cast_precision_loss, reason = "counts")]
fn stats(xs: &[f64]) -> (f64, f64, f64) {
    let mut v = xs.to_vec();
    v.sort_by(f64::total_cmp);
    let mean = v.iter().sum::<f64>() / v.len() as f64;
    let p99 = v[(v.len() * 99 / 100).min(v.len() - 1)];
    (mean, p99, v[v.len() - 1])
}

fn report(name: &str, xs: &[f64]) {
    let (mean, p99, worst) = stats(xs);
    println!("  {name:<44} mean {mean:>7.2} µs   p99 {p99:>7.2} µs   worst {worst:>7.2} µs");
}

fn main() {
    let script = Script::builtin();
    println!("strike-flight: a tick (best of 5 identical runs)");

    // The whole level with the bot (the boss arrives at 2:13), with the
    // view written after each tick.
    let mut meshes = Meshes::new();
    let mut view = View::new(&mut meshes, &Sim::new());
    let ticks = 12_000;
    let (step, write, sim) = per_tick(&script, ticks, 5, |s| {
        view.write(s, s.scroll(&script));
    });
    report("Sim::step, the level", &step);
    report("View::write after it", &write);
    println!(
        "    (the run: {} kills, score {}, {} bullets at the end, phase {:?})",
        sim.kills,
        sim.score,
        sim.bullet_count(),
        sim.phase
    );
    let busiest = (0..ticks)
        .max_by(|&a, &b| step[a].total_cmp(&step[b]))
        .unwrap_or(0);
    println!("    (slowest tick: {busiest})");

    // The boss's densest stage, with the bot never dying.
    let boss = Script::parse(
        "speed 3\n6 boss 0 boss boss3 hold=-4.5 hp=60000\n",
        PATTERNS,
    )
    .expect("parses");
    let mut most = 0;
    let (step, write, _) = per_tick(&boss, 3_000, 5, |s| {
        most = most.max(s.bullet_count());
        view.write(s, s.scroll(&boss));
    });
    report("Sim::step, boss stage 3", &step);
    report("View::write after it", &write);
    println!("    (up to {most} bullets)");

    // The ground: steady (nothing new) and building a chunk.
    let mut steady = f64::MAX;
    let mut build = f64::MAX;
    for run in 0..20 {
        let seed = 100 + run;
        let a = now();
        view.ground(seed, 0.0); // a new seed: every chunk built
        let b = now();
        view.ground(seed, 0.0);
        let c = now();
        build = build.min((b - a).as_secs_f64() * 1e6);
        steady = steady.min((c - b).as_secs_f64() * 1e6);
    }
    println!("  View::ground, every chunk built (6)              {build:>7.2} µs");
    println!("  View::ground, steady                             {steady:>7.2} µs");

    // Snapshot and hash, mid-run.
    let mut sim = Sim::new();
    sim.reset(7);
    for t in 0..4_000 {
        sim.step(&script, bot(t));
    }
    let mut copy = sim.clone();
    let mut clone_t = f64::MAX;
    let mut hash_t = f64::MAX;
    for _ in 0..200 {
        let a = now();
        copy.clone_from(black_box(&sim));
        let b = now();
        let mut h = StateHasher::new();
        black_box(&sim).hash_into(&mut h);
        black_box(h.finish());
        let c = now();
        clone_t = clone_t.min((b - a).as_secs_f64() * 1e6);
        hash_t = hash_t.min((c - b).as_secs_f64() * 1e6);
    }
    println!("  snapshot (clone_from into a kept copy)           {clone_t:>7.2} µs");
    println!("  state hash                                       {hash_t:>7.2} µs");

    // The sound effects, made at start-up.
    let mut best = f64::MAX;
    for _ in 0..5 {
        let mut sounds = kiln::audio::Sounds::new();
        let a = now();
        black_box(strike_flight::sounds::make(&mut sounds));
        best = best.min(a.elapsed().as_secs_f64() * 1e3);
    }
    println!("  making the 5 sound effects                       {best:>7.2} ms");
}
