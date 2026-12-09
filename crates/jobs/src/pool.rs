//! The pool's core: worker threads, handing out chunks, waking and sleeping
//! (D66–D68). The only file in `kiln-jobs` where `unsafe` is allowed
//! (the user's decision, D68); every block says why it is sound.
//!
//! ## One job, step by step
//! ```text
//! caller                                   each worker
//! ------                                   -----------
//! wait until no worker is inside the last job (almost always already true)
//! write the task (closure pointer, chunk count); next = done = 0
//! open = true; epoch += 1
//! wake one sleeping worker  ─────────────► wakes (or was spinning and sees the epoch)
//! claim chunks (next += 1) and run them    active += 1; open? else leave
//!                                          wake two more sleepers while chunks remain
//!                                          claim chunks and run them; done += 1 each
//! wait until done == chunks                active -= 1
//! open = false; return                     spin 10 µs for another job, then
//!                                          flush its trace + debug draw and sleep
//! ```
//!
//! ## Why the caller's closure is never used after `run` returns
//! A worker runs a chunk only after claiming its number below the chunk
//! count, and `run` returns only once `done` (counted after each chunk ran)
//! reaches the count. A worker still inside the job after that can only
//! claim numbers past the end: `next` is reset for the next job only after
//! `active` is back to 0, and a worker that comes in late sees `open` false
//! and leaves without reading the task. So the borrowed closure, whose
//! lifetime is erased to a raw pointer to hand it to the workers, is
//! dereferenced only while `run` is still waiting (as `std::thread::scope`
//! does inside std).

#![allow(unsafe_code)]

use crate::{JOB, Job, JobName, JobStats, JobsConfig};
use kiln_alloc::Arena;
use std::any::Any;
use std::cell::{Cell, RefCell, UnsafeCell};
use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};
use std::sync::atomic::Ordering::{Acquire, Relaxed, Release, SeqCst};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread::{JoinHandle, Thread};
use std::time::{Duration, Instant};

/// The most workers a pool can have: one bit each in `sleeping`.
pub const MAX_WORKERS: usize = 63;

/// How the caller spins on `done` before it starts yielding its core.
const CALLER_SPINS_BEFORE_YIELD: u32 = 1 << 14;

/// Runs chunk `job.index` of the task whose closure is behind the pointer.
type Call = unsafe fn(*const (), &mut Job<'_>);

/// The current job, as the workers see it. Written by the caller only while
/// no worker can read it (see the module docs).
#[derive(Clone, Copy)]
struct Task {
    data: *const (),
    call: Call,
    chunks: usize,
    chunk_size: usize,
    /// Names the workers' zones (only read with the `trace` feature).
    #[cfg_attr(not(feature = "trace"), allow(dead_code))]
    name: &'static JobName,
}

/// Calls the closure `F` behind `data`.
///
/// # Safety
/// `data` must point to a live `F`.
unsafe fn trampoline<F: Fn(&mut Job<'_>) + Sync>(data: *const (), job: &mut Job<'_>) {
    // SAFETY: the caller of `trampoline` passes the pointer `run` made from
    // an `&F` that outlives every call (module docs).
    let f = unsafe { &*data.cast::<F>() };
    f(job);
}

/// Never called: the task before the first job.
unsafe fn no_call(_: *const (), _: &mut Job<'_>) {}

/// What the caller and the workers share.
struct Shared {
    task: UnsafeCell<Task>,
    /// A job is running: workers may come in and read the task.
    open: AtomicBool,
    /// The next chunk number to claim.
    next: AtomicUsize,
    /// Chunks finished (or panicked).
    done: AtomicUsize,
    /// Workers inside the current job.
    active: AtomicUsize,
    /// Goes up by one per job: how a waiting worker sees there is work.
    epoch: AtomicU64,
    /// Bit `i`: worker `i` is asleep (or about to be), to be unparked.
    sleeping: AtomicU64,
    shutdown: AtomicBool,
    /// The first panic of the current job, rethrown on the caller.
    panic: Mutex<Option<Box<dyn Any + Send>>>,
    /// The workers, to unpark them. Set once they have all started.
    threads: OnceLock<Box<[Thread]>>,
    /// A worker found denormal floats flushed to zero (D61, D69).
    denormals_off: AtomicBool,
    spin: Duration,
    on_idle: Option<fn()>,
    // Counters, for `Jobs::stats`.
    wakes: AtomicU64,
    spin_ns: AtomicU64,
    sleep_ns: AtomicU64,
    /// Joins that found no chunk left (D90, P2).
    empty_joins: AtomicU64,
}

// SAFETY: every field but `task` is a thread-safe type. `task` is plain
// data behind an `UnsafeCell`: the caller writes it only while `open` is
// false and `active` is 0, and workers read it only after seeing `open`
// true and counting themselves in `active` (the module docs give the
// ordering argument), so a read and a write never overlap. The raw
// pointer inside it points to a `Sync` closure (`run` requires
// `F: Sync`), so sharing it between threads is what `F: Sync` permits.
unsafe impl Sync for Shared {}
// SAFETY: as above; nothing in `Shared` is tied to a thread.
unsafe impl Send for Shared {}

impl Shared {
    /// Unparks one sleeping worker, if there is one.
    fn wake_one(&self) -> bool {
        let Some(threads) = self.threads.get() else {
            return false;
        };
        let mut mask = self.sleeping.load(SeqCst);
        while mask != 0 {
            let i = mask.trailing_zeros() as usize;
            let bit = 1u64 << i;
            match self
                .sleeping
                .compare_exchange_weak(mask, mask & !bit, SeqCst, SeqCst)
            {
                Ok(_) => {
                    threads[i].unpark();
                    self.wakes.fetch_add(1, Relaxed);
                    return true;
                }
                Err(now) => mask = now,
            }
        }
        false
    }

    /// Claims and runs chunks until none are left.
    ///
    /// # Safety
    /// `task` must be the task of a job that is open, read by a thread
    /// counted in `active` (or by the caller of that job), so its closure
    /// is alive while any chunk below `task.chunks` is unfinished.
    ///
    /// With `wake`, a worker's tree wake (D67): once it has claimed its
    /// first chunk, it wakes two more workers if chunks are left. Claiming
    /// first means a worker that arrives too late finds nothing and leaves
    /// at once, instead of spending up to two `unpark` calls first while
    /// the caller's next job waits for it (D90, P2).
    unsafe fn run_chunks(&self, task: Task, arena: &Arena, wake: bool) -> u64 {
        let mut ran = 0;
        loop {
            let index = self.next.fetch_add(1, Relaxed);
            if index >= task.chunks {
                return ran;
            }
            if wake && ran == 0 {
                for _ in 0..2 {
                    if self.next.load(Relaxed) >= task.chunks || !self.wake_one() {
                        break;
                    }
                }
            }
            let mut job = Job {
                index,
                start: index * task.chunk_size,
                chunks: task.chunks,
                arena,
            };
            // SAFETY: `index < chunks` was claimed by this thread alone, and
            // `done` hasn't counted it yet, so the caller is still waiting
            // and the closure is alive (this function's contract).
            let result = catch_unwind(AssertUnwindSafe(|| unsafe {
                (task.call)(task.data, &mut job);
            }));
            if let Err(payload) = result {
                let mut slot = self.panic.lock().unwrap_or_else(|e| e.into_inner());
                if slot.is_none() {
                    *slot = Some(payload);
                }
            }
            ran += 1;
            // After the chunk's writes, so the caller sees them (Acquire).
            self.done.fetch_add(1, Release);
        }
    }
}

/// The pool: worker threads plus the thread that owns it, which works on
/// every job it starts (D66, D67). See the crate docs.
pub struct Jobs {
    shared: Arc<Shared>,
    handles: Vec<JoinHandle<()>>,
    /// Scratch for the chunks the calling thread runs, reset after each job.
    arena: RefCell<Arena>,
    // Caller-side counters (the caller is one thread: plain cells).
    jobs: Cell<u64>,
    inline: Cell<u64>,
    chunks: Cell<u64>,
    /// Counted by the caller once a job is done, as its chunks minus the
    /// caller's own: exact at once (R24: workers used to add theirs after
    /// the job ended).
    worker_chunks: Cell<u64>,
    active_waits: Cell<u64>,
    active_wait_ns: Cell<u64>,
}

impl std::fmt::Debug for Jobs {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Jobs")
            .field("workers", &self.handles.len())
            .field("stats", &self.stats())
            .finish_non_exhaustive()
    }
}

impl Jobs {
    /// Starts the pool's worker threads. Each gets its own scratch arena
    /// and, with the `trace` feature, a row in the trace ("job 0", ...).
    /// Allocates (threads, arenas, trace buffers): call it at startup.
    ///
    /// # Panics
    /// If the OS can't start a thread, or with a worker's panic if one
    /// panics while starting (in `on_start`, say).
    #[must_use]
    pub fn new(config: &JobsConfig) -> Jobs {
        let workers = config.worker_count().min(MAX_WORKERS);
        let shared = Arc::new(Shared {
            task: UnsafeCell::new(Task {
                data: std::ptr::null(),
                call: no_call,
                chunks: 0,
                chunk_size: 0,
                name: &JOB,
            }),
            open: AtomicBool::new(false),
            next: AtomicUsize::new(0),
            done: AtomicUsize::new(0),
            active: AtomicUsize::new(0),
            epoch: AtomicU64::new(0),
            sleeping: AtomicU64::new(0),
            shutdown: AtomicBool::new(false),
            panic: Mutex::new(None),
            threads: OnceLock::new(),
            denormals_off: AtomicBool::new(false),
            spin: config.spin,
            on_idle: config.on_idle,
            wakes: AtomicU64::new(0),
            spin_ns: AtomicU64::new(0),
            sleep_ns: AtomicU64::new(0),
            empty_joins: AtomicU64::new(0),
        });
        // Every worker reports in once it is set up, so `new` returns only
        // when their start-up allocations are done.
        let started = Arc::new(AtomicUsize::new(0));
        let mut handles: Vec<JoinHandle<()>> = (0..workers)
            .map(|i| {
                let shared = Arc::clone(&shared);
                let started = Arc::clone(&started);
                let (arena, on_start) = (config.worker_arena, config.on_start);
                std::thread::Builder::new()
                    .name(format!("job {i}"))
                    .spawn(move || worker(&shared, i, arena, on_start, &started))
                    .expect("couldn't start a job worker thread")
            })
            .collect();
        let threads: Box<[Thread]> = handles.iter().map(|h| h.thread().clone()).collect();
        let _ = shared.threads.set(threads);
        while started.load(Acquire) < workers {
            if let Some(i) = handles.iter().position(JoinHandle::is_finished) {
                // A worker ended before reporting in: it panicked while
                // starting. Stop the others and pass the panic on (R9: this
                // loop used to wait for it forever).
                let dead = handles.swap_remove(i);
                stop(&shared, &mut handles);
                match dead.join() {
                    Err(payload) => std::panic::resume_unwind(payload),
                    Ok(()) => panic!("a job worker stopped while starting"),
                }
            }
            std::thread::yield_now();
        }
        Jobs {
            shared,
            handles,
            arena: RefCell::new(Arena::new(config.caller_arena)),
            jobs: Cell::new(0),
            inline: Cell::new(0),
            chunks: Cell::new(0),
            worker_chunks: Cell::new(0),
            active_waits: Cell::new(0),
            active_wait_ns: Cell::new(0),
        }
    }

    /// Worker threads (not counting the caller): `cores − 1` by default.
    #[must_use]
    pub fn workers(&self) -> usize {
        self.handles.len()
    }

    /// Threads that work on a job: the workers plus the caller.
    #[must_use]
    pub fn threads(&self) -> usize {
        self.handles.len() + 1
    }

    /// Counts since the pool started. Subtract two with
    /// [`JobStats::since`] for one frame's.
    #[must_use]
    pub fn stats(&self) -> JobStats {
        let s = &self.shared;
        JobStats {
            jobs: self.jobs.get(),
            inline: self.inline.get(),
            chunks: self.chunks.get(),
            worker_chunks: self.worker_chunks.get(),
            wakes: s.wakes.load(Relaxed),
            spin_ns: s.spin_ns.load(Relaxed),
            sleep_ns: s.sleep_ns.load(Relaxed),
            active_waits: self.active_waits.get(),
            active_wait_ns: self.active_wait_ns.get(),
            empty_joins: s.empty_joins.load(Relaxed),
        }
    }

    /// Whether every worker found denormal floats working, each time it
    /// started or woke (D61). `false` means a library switched on
    /// flush-to-zero in a worker, and results computed there may differ
    /// from another machine's.
    #[must_use]
    pub fn denormals_work(&self) -> bool {
        !self.shared.denormals_off.load(Relaxed)
    }

    /// Runs `f` once for each chunk number in `0..chunks`, on every thread
    /// of the pool, and returns when all have finished. `chunk_size` only
    /// fills in [`Job::start`] (`index × chunk_size`).
    ///
    /// The building block of the others: it never splits data itself.
    /// A panic in a chunk is caught; the other chunks still run, then the
    /// panic carries on here.
    pub(crate) fn run_named<F>(
        &self,
        name: &'static JobName,
        chunks: usize,
        chunk_size: usize,
        f: &F,
    ) where
        F: Fn(&mut Job<'_>) + Sync,
    {
        if chunks == 0 {
            return;
        }
        #[cfg(feature = "trace")]
        let _zone = kiln_trace::ZoneGuard::begin(&name.zone);
        self.chunks.set(self.chunks.get() + chunks as u64);
        let arena = self.arena.borrow();
        if chunks == 1 || self.handles.is_empty() {
            // Not worth a wake (1.4–16 µs): run it here, in order.
            self.inline.set(self.inline.get() + 1);
            let mut panic = None;
            for index in 0..chunks {
                let mut job = Job {
                    index,
                    start: index * chunk_size,
                    chunks,
                    arena: &arena,
                };
                if let Err(p) = catch_unwind(AssertUnwindSafe(|| f(&mut job))) {
                    panic.get_or_insert(p);
                }
            }
            drop(arena);
            self.reset_arena();
            if let Some(p) = panic {
                resume_unwind(p);
            }
            return;
        }
        self.jobs.set(self.jobs.get() + 1);
        let s = &*self.shared;
        // Workers still inside the last job only bump `next` past its end;
        // wait for them to leave before resetting it.
        if s.active.load(SeqCst) != 0 {
            self.wait_for_workers_to_leave();
        }
        let task = Task {
            data: std::ptr::from_ref(f).cast::<()>(),
            call: trampoline::<F>,
            chunks,
            chunk_size,
            name,
        };
        // SAFETY: `open` is false (each job closes it before returning) and
        // `active` is 0, so no worker reads the task now, and one that
        // comes in reads it only after seeing `open` true below.
        unsafe { *s.task.get() = task };
        s.next.store(0, Relaxed);
        s.done.store(0, Relaxed);
        // Publishes the task and the counters (workers load it Acquire).
        s.open.store(true, SeqCst);
        s.epoch.fetch_add(1, SeqCst);
        // Tree wake (D67): one here; each worker that comes in wakes two.
        s.wake_one();
        // SAFETY: this thread is the job's caller and `f` lives until it
        // returns.
        let mine = unsafe { s.run_chunks(task, &arena, false) };
        let mut spins = 0u32;
        while s.done.load(Acquire) < chunks {
            if spins < CALLER_SPINS_BEFORE_YIELD {
                spins += 1;
                std::hint::spin_loop();
            } else {
                std::thread::yield_now();
            }
        }
        s.open.store(false, SeqCst);
        self.worker_chunks
            .set(self.worker_chunks.get() + (chunks as u64 - mine));
        drop(arena);
        self.reset_arena();
        let panic = s.panic.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(p) = panic {
            resume_unwind(p);
        }
    }

    /// The previous job's late workers are still leaving: wait for them,
    /// timed for [`JobStats::active_wait_ns`].
    #[cold]
    #[allow(
        clippy::disallowed_methods,
        reason = "the pool times its own waits; no simulation reads it"
    )]
    fn wait_for_workers_to_leave(&self) {
        let s = &*self.shared;
        let t = Instant::now();
        let mut spins = 0u32;
        while s.active.load(SeqCst) != 0 {
            // As the wait for `done` does: a late worker may have lost its
            // core (P2: without the yield, 8 busy threads made this wait
            // up to 16.5 ms on WSL2).
            if spins < CALLER_SPINS_BEFORE_YIELD {
                spins += 1;
                std::hint::spin_loop();
            } else {
                std::thread::yield_now();
            }
        }
        self.active_waits.set(self.active_waits.get() + 1);
        self.active_wait_ns
            .set(self.active_wait_ns.get() + ns_since(t));
    }

    /// Lends `f` a slice of `n` copies of `value` in the caller's scratch
    /// arena (a reduction's per-chunk results), then resets the arena.
    pub(crate) fn with_scratch<R: Copy, X>(
        &self,
        n: usize,
        value: R,
        f: impl FnOnce(&mut [R]) -> X,
    ) -> X {
        let x = {
            let arena = self.arena.borrow();
            f(arena.alloc_slice_fill(n, value))
        };
        self.reset_arena();
        x
    }

    fn reset_arena(&self) {
        // Inside `with_scratch` the slots still borrow it: the reset waits
        // for `with_scratch` to end.
        if let Ok(mut a) = self.arena.try_borrow_mut() {
            a.reset();
        }
    }

    /// Splits `items` into chunks of `size` (the last may be shorter) and
    /// runs `f` on each, on every thread: `run_named` for slices.
    pub(crate) fn chunks_mut_named<T, F>(
        &self,
        name: &'static JobName,
        items: &mut [T],
        size: usize,
        f: &F,
    ) where
        T: Send,
        F: Fn(&mut Job<'_>, &mut [T]) + Sync,
    {
        assert!(size > 0, "a chunk size of 0");
        let len = items.len();
        let base = SendPtr(items.as_mut_ptr());
        self.run_named(name, len.div_ceil(size), size, &|job: &mut Job<'_>| {
            let start = job.index * size;
            let n = size.min(len - start);
            // SAFETY: chunk `index` covers `start .. start + n`, inside
            // `items` (`index < len.div_ceil(size)`). Each index is claimed
            // by exactly one thread, so no two threads get overlapping
            // ranges, and `items` stays mutably borrowed (unused) until
            // `run` returns. `T: Send` lets the chunk move to that thread.
            let chunk = unsafe { std::slice::from_raw_parts_mut(base.get().add(start), n) };
            f(job, chunk);
        });
    }
}

/// A raw pointer that may be shared with the workers. Only `chunks_mut`
/// makes one, from a `&mut [T]` with `T: Send`.
struct SendPtr<T>(*mut T);

impl<T> SendPtr<T> {
    /// Read through a method, so a closure captures the whole wrapper
    /// (which is `Sync`) rather than the raw pointer field.
    fn get(&self) -> *mut T {
        self.0
    }
}

// SAFETY: it stands for a `&mut [T]` with `T: Send` that `chunks_mut`
// splits into disjoint chunks, one thread each (see there).
unsafe impl<T: Send> Sync for SendPtr<T> {}

impl Drop for Jobs {
    /// Stops the workers and waits for them.
    fn drop(&mut self) {
        stop(&self.shared, &mut self.handles);
    }
}

/// Tells the workers to stop, wakes them and waits for them.
fn stop(s: &Shared, handles: &mut Vec<JoinHandle<()>>) {
    s.shutdown.store(true, SeqCst);
    s.epoch.fetch_add(1, SeqCst);
    for h in handles.iter() {
        h.thread().unpark();
    }
    for h in handles.drain(..) {
        let _ = h.join();
    }
}

thread_local! {
    /// The calling thread is one of a pool's workers.
    static WORKER: Cell<bool> = const { Cell::new(false) };
}

/// Whether the calling thread is a job worker.
#[must_use]
pub fn is_worker() -> bool {
    WORKER.get()
}

/// Nanoseconds since `t`, saturating.
fn ns_since(t: Instant) -> u64 {
    u64::try_from(t.elapsed().as_nanos()).unwrap_or(u64::MAX)
}

/// A worker thread's whole life.
fn worker(s: &Shared, me: usize, arena_size: usize, on_start: Option<fn()>, started: &AtomicUsize) {
    WORKER.set(true);
    #[cfg(feature = "trace")]
    kiln_trace::set_thread_name(&format!("job {me}"));
    if let Some(f) = on_start {
        f();
    }
    let mut arena = Arena::new(arena_size);
    // Park once now: a thread's first park may set things up.
    std::thread::park_timeout(Duration::from_nanos(1));
    check_denormals(s);
    started.fetch_add(1, Release);
    let mut seen = s.epoch.load(Acquire);
    while wait(s, me, &mut seen) {
        check_denormals(s);
        join(s, &mut arena);
    }
    idle(s);
}

fn check_denormals(s: &Shared) {
    if !kiln_math::denormals_work() {
        s.denormals_off.store(true, Relaxed);
    }
}

/// Flushes what the worker recorded: its trace zones and (through the
/// hook) its debug draw, when it goes idle (D71).
fn idle(s: &Shared) {
    #[cfg(feature = "trace")]
    kiln_trace::flush_thread();
    if let Some(f) = s.on_idle {
        f();
    }
}

/// Waits for the epoch to move past `seen`: spins for `s.spin`, then
/// flushes and sleeps until woken. `false` when the pool is shutting down.
#[allow(
    clippy::disallowed_methods,
    reason = "the pool times its own spin; no simulation reads it"
)]
fn wait(s: &Shared, me: usize, seen: &mut u64) -> bool {
    let bit = 1u64 << me;
    let spin_start = Instant::now();
    let mut spinning = true;
    let mut flushed = false;
    let mut i = 0u32;
    loop {
        if s.shutdown.load(Acquire) {
            return false;
        }
        let e = s.epoch.load(Acquire);
        if e != *seen {
            *seen = e;
            if spinning {
                s.spin_ns.fetch_add(ns_since(spin_start), Relaxed);
            }
            return true;
        }
        if spinning {
            i = i.wrapping_add(1);
            std::hint::spin_loop();
            // Reading the clock costs ~20 ns: check it now and then.
            if !i.is_multiple_of(32) || spin_start.elapsed() < s.spin {
                continue;
            }
            spinning = false;
            s.spin_ns.fetch_add(ns_since(spin_start), Relaxed);
        }
        if !flushed {
            flushed = true;
            idle(s);
            continue; // flushing took time: look again before sleeping
        }
        // Say we're asleep, then look once more: a job published between
        // the two either sees our bit (and unparks us) or we see its epoch.
        s.sleeping.fetch_or(bit, SeqCst);
        if s.epoch.load(SeqCst) != *seen || s.shutdown.load(SeqCst) {
            s.sleeping.fetch_and(!bit, SeqCst);
            continue;
        }
        let t = Instant::now();
        std::thread::park();
        s.sleep_ns.fetch_add(ns_since(t), Relaxed);
        // Woken (our bit cleared by the waker) or a spurious wake-up.
        s.sleeping.fetch_and(!bit, SeqCst);
    }
}

/// Takes part in the open job, if there is one.
fn join(s: &Shared, arena: &mut Arena) {
    s.active.fetch_add(1, SeqCst);
    if !s.open.load(SeqCst) {
        s.active.fetch_sub(1, Release);
        return;
    }
    // SAFETY: `open` is true and this thread is counted in `active`, so the
    // caller won't write the task until we leave (module docs).
    let task = unsafe { *s.task.get() };
    {
        #[cfg(feature = "trace")]
        let _zone = kiln_trace::ZoneGuard::begin(&task.name.zone);
        // SAFETY: as above: this thread is in `active` for the open job.
        let ran = unsafe { s.run_chunks(task, arena, true) };
        if ran == 0 {
            s.empty_joins.fetch_add(1, Relaxed);
        }
    }
    s.active.fetch_sub(1, Release);
    // The chunks' scratch can't outlive them: their borrows of the arena
    // ended with each call.
    arena.reset();
}
