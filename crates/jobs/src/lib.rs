//! # kiln-jobs (Phase 9, the job pool)
//!
//! Every core working on one frame's work. A fixed pool of worker threads,
//! started once, takes chunks of the caller's data; the calling thread
//! works too. Like a pool of Web Workers that share memory, with the
//! borrow checker proving no two chunks write the same item
//! (docs/DECISIONS.md D66–D71).
//!
//! ```
//! use kiln_jobs::{Jobs, JobsConfig};
//!
//! #[derive(Clone, Copy)]
//! struct Monster { hp: f32, poison: f32 }
//!
//! let jobs = Jobs::new(&JobsConfig::default());
//! let mut monsters = vec![Monster { hp: 100.0, poison: 2.0 }; 100_000];
//!
//! // Every monster's effects, on every core.
//! jobs.for_each(&mut monsters, |m| m.hp -= m.poison * (1.0 / 60.0));
//!
//! // A total that comes out the same on any number of threads: each chunk
//! // of 4,096 is summed, then the chunks' sums are added in chunk order.
//! let total = jobs.reduce(&monsters, 4096, 0.0, |_, chunk| {
//!     chunk.iter().map(|m| m.hp).sum::<f32>()
//! }, |a, b| a + b);
//! assert!(total > 0.0);
//! ```
//!
//! ## How it works
//! - **Work is a range cut into chunks** (D66). Each thread claims the next
//!   chunk number with one atomic add (~10–15 ns). Never one job per item:
//!   every queue design costs more per job than a monster's update takes.
//! - **`cores − 1` workers plus the caller** (D67), which always works on
//!   its own job instead of waiting. A job of one chunk, or a pool with no
//!   workers, runs on the caller alone.
//! - **Waking** (D67): the caller wakes one sleeping worker (1.4 µs on
//!   Windows, 16 µs under WSL2) and starts at once; each worker that wakes
//!   claims a chunk, then wakes two more if chunks are left (a late one
//!   leaves at once, D93). Workers spin 10 µs after a job, catching the next one
//!   for free, then sleep: longer spins make the OS take cores from the
//!   game.
//! - **Borrowing** (D68): closures borrow the caller's data in place, with
//!   no `Arc`, no copies and no `'static`, because every call returns only
//!   after all its chunks have run (as `std::thread::scope` does). Inside
//!   `kiln-jobs` that takes a few `unsafe` blocks, all in `pool.rs`.
//! - **Panics**: a panic in a chunk is caught, the other chunks finish, and
//!   the panic carries on in the caller.
//! - **0 allocations** per job. Starting the pool allocates (threads,
//!   arenas, trace buffers); after that, nothing.
//!
//! ## Determinism (D69)
//! Chunk boundaries depend only on the item count and the chunk size,
//! **never on the number of threads**, and results are combined by chunk
//! number ([`map_chunks_into`](Jobs::map_chunks_into),
//! [`reduce`](Jobs::reduce)), never in the order chunks finish. So a game
//! computes bit-identical results on a 4-core laptop and a 16-core desktop,
//! and replays and lockstep co-op (D63) agree. A chunk learns its number
//! ([`Job::index`]) but never which thread runs it. Each worker checks
//! `kiln_math::denormals_work()` when it starts and each time it wakes
//! ([`Jobs::denormals_work`]).
//!
//! ## Scratch memory
//! Each chunk gets [`Job::arena`], its thread's [`Arena`], reset when the
//! job ends: a `Vec` of nearby monsters costs a bump of a pointer, and
//! nothing can escape the chunk.
//!
//! ## Profiling (D71)
//! With the `trace` feature, each worker is a row in the trace ("job 0" to
//! "job 6") with one zone per job it took part in, named by
//! [`named`](Jobs::named) ("job" by default); the caller gets the same zone
//! around the whole call. Workers hand their zones (and, through
//! [`JobsConfig::on_idle`], their debug draw) over when they go idle, never
//! on the caller's path. [`Jobs::stats`] counts jobs, chunks, wakes and
//! the workers' idle time.

mod pool;

pub use kiln_alloc::Arena;
pub use pool::{Jobs, MAX_WORKERS, is_worker};
use std::time::Duration;

/// Below this many items per chunk, [`default_chunk`] doesn't go: a chunk
/// must be worth its claim and the wake it may cost.
pub const MIN_CHUNK: usize = 256;

/// The chunk size [`Jobs::for_each`] and [`Jobs::map_into`] use for `n`
/// items: `max(n / 64, MIN_CHUNK)`. 64 chunks give each of 8 threads
/// several, so one the OS pauses doesn't hold up the rest (D67). Depends
/// only on `n`, never on the thread count (D69).
#[must_use]
pub fn default_chunk(n: usize) -> usize {
    (n / 64).max(MIN_CHUNK)
}

/// How many chunks `n` items make in chunks of `size` (the last may be
/// shorter).
///
/// # Panics
/// If `size` is 0.
#[must_use]
pub fn chunk_count(n: usize, size: usize) -> usize {
    assert!(size > 0, "a chunk size of 0");
    n.div_ceil(size)
}

/// How to start a pool. `JobsConfig::default()` fits most games.
#[derive(Clone, Copy, Debug)]
pub struct JobsConfig {
    /// Worker threads. `None` (the default): one fewer than the CPU's
    /// threads (7 on 8), since the caller works too; 0 on one core.
    pub workers: Option<usize>,
    /// How long a worker spins after a job, waiting for the next, before
    /// it sleeps: 10 µs (D67).
    pub spin: Duration,
    /// Each worker's scratch arena, in bytes: 1 MB.
    pub worker_arena: usize,
    /// The scratch arena for the chunks the calling thread runs: 1 MB.
    pub caller_arena: usize,
    /// Called on each worker when it starts, before any job (the runtime
    /// reserves the worker's debug-draw queue here).
    pub on_start: Option<fn()>,
    /// Called on each worker when it goes idle, after its spin and before
    /// it sleeps (the runtime hands the worker's debug draw over here).
    pub on_idle: Option<fn()>,
}

impl Default for JobsConfig {
    fn default() -> JobsConfig {
        JobsConfig {
            workers: None,
            spin: Duration::from_micros(10),
            worker_arena: 1 << 20,
            caller_arena: 1 << 20,
            on_start: None,
            on_idle: None,
        }
    }
}

impl JobsConfig {
    /// The workers this config starts: [`workers`](JobsConfig::workers),
    /// or the CPU's threads minus one.
    #[must_use]
    pub fn worker_count(&self) -> usize {
        self.workers
            .unwrap_or_else(|| std::thread::available_parallelism().map_or(0, |n| n.get() - 1))
    }
}

/// A job's name in the trace: a `static`, so its id is found once.
///
/// ```
/// use kiln_jobs::{JobName, Jobs, JobsConfig};
/// static CULL: JobName = JobName::new("cull");
/// # let jobs = Jobs::new(&JobsConfig { workers: Some(1), ..JobsConfig::default() });
/// # let mut visible = vec![false; 1000];
/// jobs.named(&CULL).for_each(&mut visible, |v| *v = true);
/// ```
pub struct JobName {
    #[cfg_attr(not(feature = "trace"), allow(dead_code))]
    zone: kiln_trace::ZoneName,
    name: &'static str,
}

impl JobName {
    /// A name for jobs, shown on their zones.
    #[must_use]
    pub const fn new(name: &'static str) -> JobName {
        JobName {
            zone: kiln_trace::ZoneName::new(name),
            name,
        }
    }

    /// The name.
    #[must_use]
    pub fn as_str(&self) -> &'static str {
        self.name
    }
}

impl std::fmt::Debug for JobName {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("JobName").field(&self.name).finish()
    }
}

/// The name jobs get without [`Jobs::named`].
pub static JOB: JobName = JobName::new("job");

/// What a running chunk is told.
#[derive(Debug)]
pub struct Job<'a> {
    /// The chunk's number, from 0: the only identity it gets. Results kept
    /// by this number come out the same on any thread count (D69).
    pub index: usize,
    /// The chunk's first item in the whole range (`index × chunk size`).
    pub start: usize,
    /// How many chunks the job has.
    pub chunks: usize,
    /// Scratch memory for this chunk, on the thread running it. Reset when
    /// the job ends, so nothing in it can outlive the chunk.
    pub arena: &'a Arena,
}

/// What a pool has done since it started ([`Jobs::stats`]); subtract two
/// with [`since`](JobStats::since) for one frame's.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct JobStats {
    /// Jobs handed to the workers.
    pub jobs: u64,
    /// Jobs the caller ran alone (one chunk, or no workers).
    pub inline: u64,
    /// Chunks, in all jobs.
    pub chunks: u64,
    /// Of those, the chunks workers ran (the caller ran the rest).
    pub worker_chunks: u64,
    /// Sleeping workers woken.
    pub wakes: u64,
    /// Nanoseconds workers spent spinning, waiting for a job (all workers
    /// together).
    pub spin_ns: u64,
    /// Nanoseconds workers spent asleep.
    pub sleep_ns: u64,
    /// Jobs that had to wait for the last job's late workers to leave
    /// before starting (D90, P2).
    pub active_waits: u64,
    /// Nanoseconds the caller spent in those waits.
    pub active_wait_ns: u64,
    /// Times a worker joined a job and found no chunk left.
    pub empty_joins: u64,
}

impl JobStats {
    /// What happened between `earlier` and `self`.
    #[must_use]
    pub fn since(self, earlier: JobStats) -> JobStats {
        JobStats {
            jobs: self.jobs - earlier.jobs,
            inline: self.inline - earlier.inline,
            chunks: self.chunks - earlier.chunks,
            worker_chunks: self.worker_chunks - earlier.worker_chunks,
            wakes: self.wakes - earlier.wakes,
            spin_ns: self.spin_ns - earlier.spin_ns,
            sleep_ns: self.sleep_ns - earlier.sleep_ns,
            active_waits: self.active_waits - earlier.active_waits,
            active_wait_ns: self.active_wait_ns - earlier.active_wait_ns,
            empty_joins: self.empty_joins - earlier.empty_joins,
        }
    }
}

/// A pool with a name for its next job's zones: [`Jobs::named`]. Has the
/// same methods as [`Jobs`].
#[derive(Clone, Copy, Debug)]
pub struct Named<'a> {
    jobs: &'a Jobs,
    name: &'static JobName,
}

impl Jobs {
    /// The same pool, with the job's zones (on every thread) named `name`.
    #[must_use]
    pub fn named(&self, name: &'static JobName) -> Named<'_> {
        Named { jobs: self, name }
    }

    /// Runs `f` once per chunk number in `0..chunks`, on every thread,
    /// returning when all are done. For work that isn't a slice. See
    /// [`Named::run`].
    pub fn run(&self, chunks: usize, f: impl Fn(&mut Job<'_>) + Sync) {
        self.named(&JOB).run(chunks, f);
    }

    /// Calls `f` on every item, on every thread. See [`Named::for_each`].
    pub fn for_each<T: Send>(&self, items: &mut [T], f: impl Fn(&mut T) + Sync) {
        self.named(&JOB).for_each(items, f);
    }

    /// Calls `f` on each chunk of `size` items. See
    /// [`Named::for_each_chunk`].
    pub fn for_each_chunk<T: Send>(
        &self,
        items: &mut [T],
        size: usize,
        f: impl Fn(&mut Job<'_>, &mut [T]) + Sync,
    ) {
        self.named(&JOB).for_each_chunk(items, size, f);
    }

    /// `dst[i] = f(&src[i])` for every `i`. See [`Named::map_into`].
    pub fn map_into<T: Sync, U: Send>(&self, src: &[T], dst: &mut [U], f: impl Fn(&T) -> U + Sync) {
        self.named(&JOB).map_into(src, dst, f);
    }

    /// One result per chunk, stored by chunk number. See
    /// [`Named::map_chunks_into`].
    pub fn map_chunks_into<T: Sync, R: Send>(
        &self,
        src: &[T],
        size: usize,
        out: &mut [R],
        f: impl Fn(&mut Job<'_>, &[T]) -> R + Sync,
    ) {
        self.named(&JOB).map_chunks_into(src, size, out, f);
    }

    /// Combines one result per chunk, in chunk order. See
    /// [`Named::reduce`].
    pub fn reduce<T: Sync, R: Copy + Send>(
        &self,
        items: &[T],
        size: usize,
        identity: R,
        map: impl Fn(&mut Job<'_>, &[T]) -> R + Sync,
        fold: impl FnMut(R, R) -> R,
    ) -> R {
        self.named(&JOB).reduce(items, size, identity, map, fold)
    }
}

impl Named<'_> {
    /// Runs `f` once for each chunk number in `0..chunks`, on every thread
    /// of the pool, and returns when all have finished. [`Job::index`] is
    /// the chunk number; [`Job::start`] equals it.
    ///
    /// # Panics
    /// Carries on the first panic of any chunk, after the rest have run.
    pub fn run(self, chunks: usize, f: impl Fn(&mut Job<'_>) + Sync) {
        self.jobs.run_named(self.name, chunks, 1, &f);
    }

    /// Calls `f` on every item of `items`, on every thread, in chunks of
    /// [`default_chunk`]`(items.len())`.
    ///
    /// ```
    /// # use kiln_jobs::{Jobs, JobsConfig};
    /// # let jobs = Jobs::new(&JobsConfig::default());
    /// let mut hp = vec![100.0f32; 10_000];
    /// jobs.for_each(&mut hp, |h| *h -= 1.5);
    /// assert!(hp.iter().all(|&h| h == 98.5));
    /// ```
    ///
    /// # Panics
    /// Carries on the first panic of any item, after the other chunks
    /// have run.
    pub fn for_each<T: Send>(self, items: &mut [T], f: impl Fn(&mut T) + Sync) {
        let size = default_chunk(items.len());
        self.jobs.chunks_mut_named(
            self.name,
            items,
            size,
            &|_: &mut Job<'_>, chunk: &mut [T]| {
                chunk.iter_mut().for_each(&f);
            },
        );
    }

    /// Cuts `items` into chunks of `size` (the last may be shorter) and
    /// calls `f` on each, on every thread, with the chunk's [`Job`]:
    /// its number, its first item's index and a scratch arena.
    ///
    /// ```
    /// # use kiln_jobs::{Jobs, JobsConfig};
    /// # let jobs = Jobs::new(&JobsConfig::default());
    /// let mut ids = vec![0usize; 5_000];
    /// jobs.for_each_chunk(&mut ids, 1024, |job, chunk| {
    ///     for (i, id) in chunk.iter_mut().enumerate() {
    ///         *id = job.start + i;
    ///     }
    /// });
    /// assert!(ids.iter().enumerate().all(|(i, &id)| i == id));
    /// ```
    ///
    /// # Panics
    /// If `size` is 0, or as [`run`](Named::run).
    pub fn for_each_chunk<T: Send>(
        self,
        items: &mut [T],
        size: usize,
        f: impl Fn(&mut Job<'_>, &mut [T]) + Sync,
    ) {
        self.jobs.chunks_mut_named(self.name, items, size, &f);
    }

    /// Writes `f(&src[i])` into `dst[i]` for every `i`, on every thread:
    /// reading one slice and filling another (culling, building instance
    /// data).
    ///
    /// # Panics
    /// If the slices' lengths differ, or as [`run`](Named::run).
    pub fn map_into<T: Sync, U: Send>(self, src: &[T], dst: &mut [U], f: impl Fn(&T) -> U + Sync) {
        assert_eq!(
            src.len(),
            dst.len(),
            "map_into: slices of different lengths"
        );
        let size = default_chunk(src.len());
        self.jobs
            .chunks_mut_named(self.name, dst, size, &|job: &mut Job<'_>, out: &mut [U]| {
                let from = &src[job.start..job.start + out.len()];
                for (d, s) in out.iter_mut().zip(from) {
                    *d = f(s);
                }
            });
    }

    /// Cuts `src` into chunks of `size` and stores `f`'s result for chunk
    /// `i` in `out[i]`: results by chunk number, never by which finished
    /// first (D69). Fold `out` in order afterwards for a total that is the
    /// same on any thread count.
    ///
    /// # Panics
    /// If `out.len()` isn't [`chunk_count`]`(src.len(), size)`, or as
    /// [`run`](Named::run).
    pub fn map_chunks_into<T: Sync, R: Send>(
        self,
        src: &[T],
        size: usize,
        out: &mut [R],
        f: impl Fn(&mut Job<'_>, &[T]) -> R + Sync,
    ) {
        let n = chunk_count(src.len(), size);
        assert_eq!(
            out.len(),
            n,
            "map_chunks_into: out needs one slot per chunk"
        );
        self.jobs
            .chunks_mut_named(self.name, out, 1, &|job: &mut Job<'_>, slot: &mut [R]| {
                let start = job.index * size;
                let end = (start + size).min(src.len());
                // The chunk's own number and start, not the slot's.
                let mut chunk_job = Job {
                    index: job.index,
                    start,
                    chunks: n,
                    arena: job.arena,
                };
                slot[0] = f(&mut chunk_job, &src[start..end]);
            });
    }

    /// Maps each chunk of `size` items to a result with `map` on every
    /// thread, then folds the results **in chunk order** on the calling
    /// thread, starting from `identity`. With a fixed `size`, a float sum
    /// comes out bit-identical on any number of threads (D69: `rayon`'s
    /// `sum` gave 38–64 different answers in 200 runs). The per-chunk
    /// results live in the pool's scratch arena: no heap allocation.
    ///
    /// # Panics
    /// If `size` is 0, or as [`run`](Named::run).
    pub fn reduce<T: Sync, R: Copy + Send>(
        self,
        items: &[T],
        size: usize,
        identity: R,
        map: impl Fn(&mut Job<'_>, &[T]) -> R + Sync,
        mut fold: impl FnMut(R, R) -> R,
    ) -> R {
        let n = chunk_count(items.len(), size);
        self.jobs.with_scratch(n, identity, |slots| {
            self.map_chunks_into(items, size, slots, map);
            slots.iter().fold(identity, |acc, &r| fold(acc, r))
        })
    }
}

#[cfg(test)]
mod tests;
