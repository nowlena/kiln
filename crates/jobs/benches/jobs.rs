//! The job pool's costs (D66, D67). `cargo bench -p kiln-jobs`; on Windows
//! `cargo bench --target x86_64-pc-windows-gnullvm -p kiln-jobs`.
//!
//! Run it on an idle machine: other programs' threads take cores from the
//! pool and lift the p99s many times over (D66's note).

use kiln_jobs::{Jobs, JobsConfig};
use std::hint::black_box;
use std::time::{Duration, Instant};

#[allow(clippy::disallowed_methods, reason = "a benchmark times itself")]
fn now() -> Instant {
    Instant::now()
}

/// A monster as D66 measured it: 48 bytes.
#[derive(Clone, Copy)]
struct Monster {
    pos: [f32; 3],
    vel: [f32; 3],
    hp: f32,
    poison: f32,
    slow: f32,
    drain: f32,
    regen: f32,
    t: f32,
}

const DT: f32 = 1.0 / 60.0;

fn crowd(n: usize) -> Vec<Monster> {
    (0..n)
        .map(|i| {
            #[allow(clippy::cast_precision_loss, reason = "small numbers")]
            let f = (i % 1000) as f32;
            Monster {
                pos: [f, 0.0, -f],
                vel: [1.0, 0.0, 0.5],
                hp: 100.0,
                poison: f * 0.001,
                slow: 0.2,
                drain: 0.1,
                regen: 0.05,
                t: 0.0,
            }
        })
        .collect()
}

/// An effect tick: ~1.4 ns an item.
#[inline]
fn light(m: &mut Monster) {
    m.hp += (m.regen - m.poison - m.drain) * DT;
    m.poison = (m.poison - 0.5 * DT).max(0.0);
    m.slow = (m.slow - 0.25 * DT).max(0.0);
    let s = 1.0 - m.slow;
    m.pos[0] += m.vel[0] * s * DT;
    m.pos[2] += m.vel[2] * s * DT;
    m.t += DT;
}

/// ~250 ns an item: steering against 64 fixed neighbours.
#[inline]
fn heavy(m: &mut Monster) {
    let mut push = [0.0f32; 2];
    for k in 0..64u8 {
        let o = f32::from(k) * 0.37;
        let dx = m.pos[0] - o;
        let dz = m.pos[2] + o;
        let d2 = dx * dx + dz * dz + 0.01;
        push[0] += dx / d2;
        push[1] += dz / d2;
    }
    m.vel[0] += push[0] * 1e-4;
    m.vel[2] += push[1] * 1e-4;
    light(m);
}

fn pool(workers: usize) -> Jobs {
    Jobs::new(&JobsConfig {
        workers: Some(workers),
        ..JobsConfig::default()
    })
}

/// Best of `runs`, in seconds.
fn best(runs: usize, mut f: impl FnMut()) -> f64 {
    (0..runs)
        .map(|_| {
            let t = now();
            f();
            t.elapsed().as_secs_f64()
        })
        .fold(f64::MAX, f64::min)
}

/// p50 and p99 of `runs` timings of `f`, in µs.
fn percentiles(runs: usize, mut f: impl FnMut() -> Duration) -> (f64, f64) {
    let mut ts: Vec<f64> = (0..runs).map(|_| f().as_secs_f64() * 1e6).collect();
    ts.sort_unstable_by(f64::total_cmp);
    (ts[runs / 2], ts[runs * 99 / 100])
}

/// Sleeps `d` (a busy wait below 1 ms, where `sleep` is coarse).
fn pause(d: Duration) {
    if d >= Duration::from_millis(1) {
        std::thread::sleep(d);
    } else {
        let t = now();
        while t.elapsed() < d {
            std::hint::spin_loop();
        }
    }
}

fn per_job_costs() {
    println!("\nPer-job cost, workers awake (7 workers + the caller; ns, best of 30)");
    let jobs = pool(7);
    for chunks in [8usize, 64, 1000] {
        let reps = 2_000;
        let s = best(30, || {
            for _ in 0..reps {
                jobs.run(chunks, |j| {
                    black_box(j.index);
                });
            }
        });
        #[allow(clippy::cast_precision_loss, reason = "small counts")]
        let (per_job, per_chunk) = (s * 1e9 / reps as f64, s * 1e9 / (reps * chunks) as f64);
        println!(
            "  empty job of {chunks:>4} chunks             {per_job:>9.0} ns a job  {per_chunk:>6.1} ns a chunk"
        );
    }
    let one = pool(7);
    let s = best(30, || {
        for _ in 0..100_000 {
            one.run(1, |j| {
                black_box(j.index);
            });
        }
    });
    println!(
        "  one chunk (runs inline)              {:>9.1} ns a job",
        s * 1e9 / 100_000.0
    );
}

fn scaling() {
    const N: usize = 100_000;
    println!("\nScaling: a parallel-for over {N} monsters (48 bytes), best of 50");
    println!("  threads | light, chunks of 2048     | heavy, chunks of 256");
    let mut ms = crowd(N);
    let serial_light = best(50, || ms.iter_mut().for_each(light));
    let serial_heavy = best(10, || ms.iter_mut().for_each(heavy));
    println!(
        "  loop    | {:>8.1} µs                | {:>8.1} µs",
        serial_light * 1e6,
        serial_heavy * 1e6
    );
    for workers in [0usize, 1, 3, 7] {
        let jobs = pool(workers);
        let l = best(50, || {
            jobs.for_each_chunk(&mut ms, 2048, |_, c| c.iter_mut().for_each(light));
        });
        let h = best(10, || {
            jobs.for_each_chunk(&mut ms, 256, |_, c| c.iter_mut().for_each(heavy));
        });
        let d = best(50, || jobs.for_each(&mut ms, light));
        println!(
            "  {:>7} | {:>8.1} µs  {:>5.2}×  (default chunk {:>5.2}×) | {:>8.1} µs  {:>5.2}×",
            workers + 1,
            l * 1e6,
            serial_light / l,
            serial_light / d,
            h * 1e6,
            serial_heavy / h
        );
    }
    black_box(&ms);
}

fn wake_latency() {
    println!("\nWake: an 8-chunk job after the pool sat idle (µs, p50 / p99 of 400)");
    let jobs = pool(7);
    for idle in [Duration::from_micros(300), Duration::from_millis(2)] {
        let (p50, p99) = percentiles(400, || {
            pause(idle);
            let t = now();
            jobs.run(8, |j| {
                black_box(j.index);
            });
            t.elapsed()
        });
        let (h50, h99) = percentiles(400, || {
            pause(idle);
            let t = now();
            // 8 chunks of ~57 µs: ideally 57 µs in all.
            jobs.run(8, |_| pause(Duration::from_micros(57)));
            t.elapsed()
        });
        println!(
            "  after {:>5} µs idle: trivial {:>6.1} / {:>6.1}   8 × 57 µs {:>6.1} / {:>6.1}",
            idle.as_micros(),
            p50,
            p99,
            h50,
            h99
        );
    }
}

/// D67's frame-like test: other work, then 4 × (serial work + a parallel
/// heavy update of 10,000 monsters).
fn frame_like() {
    println!(
        "\nFrame-like: 3 ms other work, then 4 × (100 µs serial + heavy update of 10,000) \
         (µs, p50 / p99 of 300)"
    );
    let mut ms = crowd(10_000);
    let mut frame = |jobs: Option<&Jobs>| {
        pause(Duration::from_millis(3));
        let t = now();
        for _ in 0..4 {
            pause(Duration::from_micros(100));
            match jobs {
                Some(j) => {
                    j.for_each_chunk(&mut ms, 256, |_, c| c.iter_mut().for_each(heavy));
                }
                None => ms.iter_mut().for_each(heavy),
            }
        }
        t.elapsed()
    };
    let (p50, p99) = percentiles(300, || frame(None));
    println!("  one thread         {p50:>8.0} / {p99:>8.0}");
    for spin in [0u64, 10, 100] {
        let jobs = Jobs::new(&JobsConfig {
            workers: Some(7),
            spin: Duration::from_micros(spin),
            ..JobsConfig::default()
        });
        let (p50, p99) = percentiles(300, || frame(Some(&jobs)));
        println!("  8 threads, spin {spin:>3} µs {p50:>8.0} / {p99:>8.0}");
    }
}

/// P2 (D90): three jobs back to back each tick, as a game's update runs
/// them; how often a job waited for the last one's late workers, and the
/// ticks' times. Idle, then with 8 busy threads competing for the cores.
fn back_to_back() {
    const TICKS: usize = 3_000;
    println!(
        "\nBack to back: {TICKS} ticks of 3 jobs (100,000-item for_each_chunk, \
         map_chunks_into, run(8)), 7 workers"
    );
    println!(
        "  load        | tick p50 / p99 / worst µs | jobs that waited | wait µs a tick | worst wait µs | empty joins a tick"
    );
    for busy in [0usize, 8] {
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let hogs: Vec<_> = (0..busy)
            .map(|_| {
                let stop = std::sync::Arc::clone(&stop);
                std::thread::spawn(move || {
                    while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                        std::hint::spin_loop();
                    }
                })
            })
            .collect();
        let jobs = pool(7);
        let mut ms = crowd(100_000);
        let mut sums = vec![0.0f32; 100_000usize.div_ceil(2048)];
        let mut times = Vec::with_capacity(TICKS);
        let mut worst_wait = 0u64;
        let start = jobs.stats();
        for _ in 0..TICKS {
            let before = jobs.stats();
            let t = now();
            jobs.for_each_chunk(&mut ms, 2048, |_, c| c.iter_mut().for_each(light));
            jobs.map_chunks_into(&ms, 2048, &mut sums, |_, c| c.iter().map(|m| m.hp).sum());
            jobs.run(8, |j| {
                black_box(j.index);
            });
            times.push(t.elapsed().as_secs_f64() * 1e6);
            worst_wait = worst_wait.max(jobs.stats().since(before).active_wait_ns);
            pause(Duration::from_micros(500));
        }
        let d = jobs.stats().since(start);
        stop.store(true, std::sync::atomic::Ordering::Relaxed);
        for h in hogs {
            let _ = h.join();
        }
        times.sort_unstable_by(f64::total_cmp);
        #[allow(clippy::cast_precision_loss, reason = "small counts")]
        let per_tick = |n: u64| n as f64 / TICKS as f64;
        println!(
            "  {:<11} | {:>7.0} / {:>6.0} / {:>7.0} | {:>7} of {:>5} | {:>14.2} | {:>13.1} | {:>18.2}",
            if busy == 0 { "idle" } else { "8 busy" },
            times[TICKS / 2],
            times[TICKS * 99 / 100],
            times[TICKS - 1],
            d.active_waits,
            d.jobs,
            per_tick(d.active_wait_ns) / 1e3,
            worst_wait as f64 / 1e3,
            per_tick(d.empty_joins),
        );
    }
}

fn main() {
    println!(
        "kiln-jobs benchmarks ({} threads available)",
        std::thread::available_parallelism().map_or(1, std::num::NonZero::get)
    );
    per_job_costs();
    scaling();
    wake_latency();
    frame_like();
    back_to_back();
}
