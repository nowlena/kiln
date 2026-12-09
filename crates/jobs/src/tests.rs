//! Unit and property tests. Sizes shrink under Miri, which runs the same
//! tests to check the `unsafe` core for undefined behaviour (D68):
//! `cargo +nightly miri test -p kiln-jobs`.

use super::*;
use kiln_math::Rng;
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering::Relaxed};
use std::time::Duration;

/// Smaller under Miri (it runs ~1000× slower).
fn scale(n: usize) -> usize {
    if cfg!(miri) { (n / 200).max(3) } else { n }
}

fn pool(workers: usize) -> Jobs {
    Jobs::new(&JobsConfig {
        workers: Some(workers),
        worker_arena: 64 * 1024,
        caller_arena: 64 * 1024,
        ..JobsConfig::default()
    })
}

/// Every item is visited exactly once, for many sizes, chunk sizes and
/// thread counts.
#[test]
fn every_item_once() {
    let mut rng = Rng::new(9);
    for workers in [0, 1, 3, 7] {
        let jobs = pool(workers);
        for _ in 0..scale(60) {
            let n = rng.below(5_000) as usize;
            let size = 1 + rng.below(700) as usize;
            let mut hits = vec![0u32; n];
            jobs.for_each_chunk(&mut hits, size, |job, chunk| {
                assert_eq!(job.start, job.index * size);
                assert_eq!(job.chunks, chunk_count(n, size));
                assert!(chunk.len() == size || job.index == job.chunks - 1);
                chunk.iter_mut().for_each(|h| *h += 1);
            });
            assert!(hits.iter().all(|&h| h == 1), "n {n}, size {size}");
            jobs.for_each(&mut hits, |h| *h += 1);
            assert!(hits.iter().all(|&h| h == 2));
        }
    }
}

#[test]
fn run_calls_each_chunk_number_once() {
    let jobs = pool(3);
    let seen: Vec<AtomicU32> = (0..scale(500)).map(|_| AtomicU32::new(0)).collect();
    jobs.run(seen.len(), |job| {
        assert_eq!(job.start, job.index);
        seen[job.index].fetch_add(1, Relaxed);
    });
    assert!(seen.iter().all(|s| s.load(Relaxed) == 1));
    jobs.run(0, |_| panic!("no chunks, no calls"));
}

#[test]
fn map_into_fills_every_slot_from_its_source() {
    let jobs = pool(3);
    let src: Vec<u32> = (0..scale(10_000) as u32).collect();
    let mut dst = vec![0u64; src.len()];
    jobs.map_into(&src, &mut dst, |&x| u64::from(x) * 3);
    assert!(dst.iter().zip(&src).all(|(&d, &s)| d == u64::from(s) * 3));
}

#[test]
#[should_panic(expected = "different lengths")]
fn map_into_refuses_slices_of_different_lengths() {
    pool(1).map_into(&[1, 2, 3], &mut [0; 2], |&x| x);
}

#[test]
fn map_chunks_into_keeps_results_by_chunk_number() {
    let jobs = pool(3);
    let src: Vec<usize> = (0..scale(10_000)).collect();
    let size = scale(1000).max(7);
    let mut firsts = vec![usize::MAX; chunk_count(src.len(), size)];
    jobs.map_chunks_into(&src, size, &mut firsts, |job, chunk| {
        assert_eq!(chunk[0], job.start);
        chunk[0]
    });
    assert!(firsts.iter().enumerate().all(|(i, &f)| f == i * size));
}

/// D69's evidence as a test: a float sum by chunks gives one answer on
/// every thread count, every run.
#[test]
fn a_float_sum_is_the_same_on_any_thread_count() {
    let mut rng = Rng::new(1);
    let values: Vec<f32> = (0..scale(200_000))
        .map(|_| rng.range_f32(-1000.0, 1000.0))
        .collect();
    let mut answers = Vec::new();
    for workers in [0, 1, 3, 7] {
        let jobs = pool(workers);
        for _ in 0..scale(20).max(2) {
            let sum = jobs.reduce(
                &values,
                4096,
                0.0f32,
                |_, c| c.iter().sum::<f32>(),
                |a, b| a + b,
            );
            answers.push(sum.to_bits());
        }
    }
    answers.dedup();
    assert_eq!(answers.len(), 1, "different sums: {answers:?}");
    // And it is the serial sum of the same chunks.
    let serial = values
        .chunks(4096)
        .map(|c| c.iter().sum::<f32>())
        .fold(0.0f32, |a, b| a + b);
    assert_eq!(answers[0], serial.to_bits());
}

/// A monster with effects, as the target game has (decay, slow, drain).
#[derive(Clone, Copy, Debug)]
struct Monster {
    hp: f32,
    poison: f32,
    slow: f32,
    speed: f32,
    x: f32,
}

fn monsters(n: usize) -> Vec<Monster> {
    let mut rng = Rng::new(77);
    (0..n)
        .map(|_| Monster {
            hp: rng.range_f32(50.0, 150.0),
            poison: rng.range_f32(0.0, 5.0),
            slow: rng.range_f32(0.0, 0.8),
            speed: rng.range_f32(1.0, 4.0),
            x: rng.range_f32(-100.0, 100.0),
        })
        .collect()
}

fn tick(m: &mut Monster) {
    let dt = 1.0 / 60.0;
    m.hp -= m.poison * dt;
    m.poison *= 0.99;
    m.slow = (m.slow - 0.1 * dt).max(0.0);
    m.x += m.speed * (1.0 - m.slow) * dt;
}

/// The phase's determinism test (D69): 60 ticks of 100,000 monsters on 1,
/// 2, 4 and 8 threads give bit-identical state and totals.
#[test]
fn the_same_simulation_on_1_2_4_and_8_threads() {
    let n = scale(100_000);
    let mut results = Vec::new();
    for workers in [0, 1, 3, 7] {
        let jobs = pool(workers);
        let mut ms = monsters(n);
        let mut totals = Vec::new();
        for _ in 0..scale(60).max(2) {
            jobs.for_each(&mut ms, tick);
            totals.push(
                jobs.reduce(
                    &ms,
                    1024,
                    0.0f32,
                    |_, c| c.iter().map(|m| m.hp).sum(),
                    |a, b| a + b,
                )
                .to_bits(),
            );
        }
        let bits: Vec<u32> = ms
            .iter()
            .flat_map(|m| [m.hp, m.poison, m.slow, m.x].map(f32::to_bits))
            .collect();
        results.push((bits, totals));
    }
    for r in &results[1..] {
        assert!(r == &results[0], "a thread count changed the result");
    }
}

/// A panic in one chunk: the others still run, the panic reaches the
/// caller, and the pool works afterwards.
#[test]
fn a_panic_reaches_the_caller_after_the_other_chunks() {
    let jobs = pool(3);
    let ran = AtomicUsize::new(0);
    let chunks = scale(64).max(8);
    let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        jobs.run(chunks, |job| {
            ran.fetch_add(1, Relaxed);
            assert!(job.index != 5, "chunk 5 fails");
        });
    }));
    let msg = caught.expect_err("the panic came through");
    let msg = msg
        .downcast_ref::<String>()
        .map(String::as_str)
        .or_else(|| msg.downcast_ref::<&str>().copied());
    assert_eq!(msg, Some("chunk 5 fails"));
    assert_eq!(ran.load(Relaxed), chunks, "the other chunks ran");
    let mut v = vec![0u8; scale(10_000)];
    jobs.for_each(&mut v, |x| *x = 1);
    assert!(v.iter().all(|&x| x == 1), "the pool still works");
    // A one-chunk job panics inline the same way.
    let one = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        jobs.run(1, |_| panic!("inline"));
    }));
    assert!(one.is_err());
}

/// Each chunk gets scratch memory; it is empty again for the next job.
#[test]
fn each_chunk_gets_a_scratch_arena_reset_after_the_job() {
    let jobs = pool(3);
    let mut out = vec![0u64; scale(20_000)];
    for _ in 0..3 {
        jobs.for_each_chunk(&mut out, 512, |job, chunk| {
            // Starts empty: the last job's scratch was reset (a chunk may
            // follow another of the same job on its thread, so allow that).
            assert!(job.arena.used() <= 64 * 512 * 8);
            let squares = job.arena.alloc_slice_fill_with(chunk.len(), |i| {
                let x = (job.start + i) as u64;
                x * x
            });
            let mut near = job.arena.vec_with_capacity(4);
            near.extend(squares.iter().copied().filter(|s| s % 2 == 0).take(4));
            chunk.copy_from_slice(squares);
            assert!(near.len() <= 4);
        });
        assert!(out.iter().enumerate().all(|(i, &x)| x == (i * i) as u64));
    }
}

/// After a long idle the workers are asleep; a job wakes them and they
/// take part.
#[test]
fn sleeping_workers_wake_for_a_job() {
    let jobs = pool(3);
    let before = jobs.stats();
    for _ in 0..scale(20).max(3) {
        std::thread::sleep(Duration::from_millis(2));
        let by_workers = AtomicUsize::new(0);
        // Chunks long enough that the caller can't do them all before the
        // workers wake.
        jobs.run(64, |_| {
            if is_worker() {
                by_workers.fetch_add(1, Relaxed);
            }
            std::thread::sleep(Duration::from_micros(if cfg!(miri) { 1 } else { 200 }));
        });
        if !cfg!(miri) {
            assert!(by_workers.load(Relaxed) > 0, "no worker took part");
        }
    }
    let d = jobs.stats().since(before);
    assert!(d.wakes > 0, "{d:?}");
    if !cfg!(miri) {
        assert!(d.sleep_ns > 0 && d.worker_chunks > 0, "{d:?}");
    }
    assert!(!is_worker(), "the test thread isn't a worker");
}

#[test]
fn stats_count_jobs_chunks_and_inline_runs() {
    let jobs = pool(3);
    let s0 = jobs.stats();
    jobs.run(10, |_| {});
    jobs.run(1, |_| {});
    let mut empty: [u8; 0] = [];
    jobs.for_each(&mut empty, |_| {});
    let d = jobs.stats().since(s0);
    assert_eq!((d.jobs, d.inline, d.chunks), (1, 1, 11));
    assert!(d.worker_chunks <= 10);
}

#[test]
fn no_workers_runs_everything_on_the_caller() {
    let jobs = pool(0);
    assert_eq!((jobs.workers(), jobs.threads()), (0, 1));
    let mut v = vec![0u32; scale(5_000)];
    jobs.for_each_chunk(&mut v, 7, |job, c| c.fill(job.index as u32));
    assert!(v.iter().enumerate().all(|(i, &x)| x == (i / 7) as u32));
    let s = jobs.stats();
    assert_eq!((s.jobs, s.inline), (0, 1));
}

#[test]
fn the_default_chunk_depends_only_on_the_count() {
    assert_eq!(default_chunk(0), MIN_CHUNK);
    assert_eq!(default_chunk(10_000), MIN_CHUNK);
    assert_eq!(default_chunk(100_000), 1562);
    assert_eq!(chunk_count(100_000, 1562), 65);
    assert_eq!(chunk_count(0, 5), 0);
    assert!(JobsConfig::default().worker_count() < 1024);
}

#[test]
fn workers_check_denormals() {
    assert!(pool(2).denormals_work());
}

/// Named jobs work the same.
#[test]
fn named_jobs() {
    static CULL: JobName = JobName::new("cull");
    assert_eq!(CULL.as_str(), "cull");
    let jobs = pool(2);
    let mut v = vec![1u32; scale(3000)];
    jobs.named(&CULL).for_each(&mut v, |x| *x *= 2);
    let total = jobs
        .named(&CULL)
        .reduce(&v, 100, 0u32, |_, c| c.iter().sum(), |a, b| a + b);
    assert_eq!(total as usize, 2 * v.len());
}

/// R9: a worker that panics while starting makes `Jobs::new` panic with
/// its message, not wait forever.
#[test]
fn a_worker_that_panics_at_start_is_reported() {
    static STARTS: AtomicUsize = AtomicUsize::new(0);
    fn on_start() {
        if STARTS.fetch_add(1, Relaxed) == 1 {
            panic!("worker start failed");
        }
    }
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let result = std::panic::catch_unwind(|| {
            Jobs::new(&JobsConfig {
                workers: Some(3),
                worker_arena: 1024,
                caller_arena: 1024,
                on_start: Some(on_start),
                ..JobsConfig::default()
            })
        });
        let message = result
            .err()
            .and_then(|p| p.downcast_ref::<&str>().map(|s| (*s).to_owned()));
        let _ = tx.send(message);
    });
    let got = rx
        .recv_timeout(Duration::from_secs(if cfg!(miri) { 600 } else { 20 }))
        .expect("Jobs::new hung");
    assert_eq!(got.as_deref(), Some("worker start failed"));
}

/// R24: right after a job returns, `worker_chunks` counts exactly the
/// chunks workers ran in it.
#[test]
fn worker_chunks_are_exact_when_the_job_returns() {
    let jobs = pool(3);
    for _ in 0..scale(400) {
        let before = jobs.stats();
        let on_workers = AtomicUsize::new(0);
        jobs.run(8, |_| {
            if is_worker() {
                on_workers.fetch_add(1, Relaxed);
            }
            std::hint::black_box((0..200).sum::<u32>());
        });
        let d = jobs.stats().since(before);
        assert_eq!(d.worker_chunks, on_workers.load(Relaxed) as u64);
    }
}
