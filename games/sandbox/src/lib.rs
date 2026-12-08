//! The sandbox's frame loop, as a library so that `tests/zero_alloc.rs` can
//! run exactly what `main.rs` runs.
//!
//! Each frame does some fake game work on two threads: the main thread sorts
//! 100,000 numbers and transforms 20,000 points, while a worker thread sums
//! the numbers. Everything is allocated in [`Sandbox::new`]; frames only
//! reuse it, so once warmed up a frame makes **zero** heap allocations.

use kiln::alloc::AllocStats;
use kiln::math::{Mat4, Rng, Vec3, Vec4};
use kiln::trace::{self, counter, zone};
use std::hint::black_box;
use std::sync::mpsc::{Receiver, SyncSender, sync_channel};
use std::thread::JoinHandle;

/// The fake game: its data, and one persistent worker thread.
pub struct Sandbox {
    frame: u32,
    data: Vec<u32>,
    sorted: Vec<u32>,
    points: Vec<Vec3>,
    clip: Vec<Vec4>,
    view_proj: Mat4,
    /// Hands the worker a job (the frame number) each frame.
    jobs: Option<SyncSender<u32>>,
    /// The worker's answer.
    results: Receiver<u64>,
    worker: Option<JoinHandle<()>>,
    /// Allocation counts when the last frame ended.
    last_alloc: AllocStats,
}

impl Sandbox {
    /// Allocates everything the frames will use and starts the worker.
    ///
    /// # Panics
    /// If the OS can't start a thread.
    #[must_use]
    pub fn new() -> Sandbox {
        let mut rng = Rng::new(0x5EED);
        let data: Vec<u32> = (0..100_000).map(|_| rng.next_u32()).collect();
        let points: Vec<Vec3> = (0..20_000)
            .map(|_| {
                Vec3::new(
                    rng.range_f32(-10.0, 10.0),
                    rng.range_f32(-10.0, 10.0),
                    rng.range_f32(-10.0, 10.0),
                )
            })
            .collect();
        let proj = Mat4::perspective_infinite_reverse_rh(1.0, 16.0 / 9.0, 0.1);
        let view = Mat4::look_at_rh(Vec3::new(0.0, 5.0, 30.0), Vec3::ZERO, Vec3::Y);

        // One worker for the whole run. Starting a thread every frame would
        // allocate every frame (docs/DECISIONS.md D19). A `sync_channel`
        // with room for one message each way never allocates after the first
        // use.
        let (jobs, job_rx) = sync_channel::<u32>(1);
        let (result_tx, results) = sync_channel::<u64>(1);
        let worker_data = data.clone();
        let worker = std::thread::Builder::new()
            .name("worker".into())
            .spawn(move || {
                trace::set_thread_name("worker");
                // Ends when the sandbox drops its sender.
                for _frame in job_rx {
                    let sum = {
                        zone!("physics (sum)");
                        black_box(&worker_data).iter().map(|&x| u64::from(x)).sum()
                    };
                    // Hand this frame's zones over before replying, so they
                    // land in the frame the main thread is about to end.
                    trace::flush_thread();
                    if result_tx.send(sum).is_err() {
                        break;
                    }
                }
            })
            .expect("couldn't start the worker thread");

        Sandbox {
            frame: 0,
            sorted: data.clone(),
            clip: vec![Vec4::ZERO; points.len()],
            data,
            points,
            view_proj: proj * view,
            jobs: Some(jobs),
            results,
            worker: Some(worker),
            last_alloc: kiln::alloc::stats(),
        }
    }

    /// Runs one frame and ends it with `kiln::trace::end_frame`. Returns the
    /// heap activity since the previous frame ended (all zeros unless
    /// `kiln::alloc::CountingAlloc` is the global allocator), which it also
    /// records as trace counters.
    ///
    /// # Panics
    /// If the worker thread has died.
    pub fn frame(&mut self) -> AllocStats {
        {
            zone!("frame");
            let jobs = self.jobs.as_ref().expect("worker stopped");
            jobs.send(self.frame).expect("worker died");
            {
                zone!("update");
                zone!("ai (sort)");
                self.sorted.copy_from_slice(&self.data);
                self.sorted.sort_unstable();
            }
            let sum = self.results.recv().expect("worker died");
            black_box(sum);
            {
                zone!("render");
                let model = Mat4::from_rotation_y(self.frame as f32 * 0.02);
                let mvp = self.view_proj * model;
                {
                    zone!("render::transform");
                    for (c, p) in self.clip.iter_mut().zip(&self.points) {
                        *c = mvp.mul_vec4(p.extend(1.0));
                    }
                }
                let visible = self.clip.iter().filter(|c| c.w > 0.1).count();
                counter!("visible points", visible);
            }
        }
        let now = kiln::alloc::stats();
        let d = now.since(self.last_alloc);
        self.last_alloc = now;
        counter!("heap allocs per frame", d.heap_requests());
        counter!("heap bytes per frame", d.bytes_allocated);
        counter!("live heap MB", d.live_bytes as f64 / 1e6);
        trace::end_frame();
        self.frame += 1;
        d
    }
}

impl Default for Sandbox {
    fn default() -> Sandbox {
        Sandbox::new()
    }
}

impl Drop for Sandbox {
    /// Stops the worker: dropping the job sender ends its loop.
    fn drop(&mut self) {
        self.jobs = None;
        if let Some(w) = self.worker.take() {
            let _ = w.join();
        }
    }
}
