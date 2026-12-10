//! # kiln-alloc
//!
//! A global allocator that counts every heap allocation, so each frame can
//! report how many it made. The goal is **zero per frame**: allocate at
//! startup or level load, then reuse. This crate measures that promise.
//!
//! Install it once, in the game's binary (not in a library):
//!
//! ```
//! #[global_allocator]
//! static GLOBAL: kiln_alloc::CountingAlloc = kiln_alloc::CountingAlloc;
//!
//! fn main() {
//!     let before = kiln_alloc::thread_stats();
//!     let v: Vec<u32> = (0..100).collect();     // one allocation
//!     let after = kiln_alloc::thread_stats().since(before);
//!     assert_eq!(after.allocs, 1);
//!     assert_eq!(after.bytes_allocated, 400);   // 100 × 4 bytes
//! #   drop(v);
//! }
//! ```
//!
//! The runtime reads [`stats`] once per frame, subtracts last frame's
//! snapshot with [`AllocStats::since`], and graphs the result as trace
//! counters.
//!
//! ## How it works
//! - **Base allocator:** mimalloc v2, about 2× faster than glibc's at loading
//!   assets and the fastest on Windows (docs/DECISIONS.md D16, D26). Turn the `mimalloc` feature off to wrap
//!   the system allocator instead.
//! - **Per-thread counters** (D15). Each thread claims one of 256 slots on its
//!   first allocation and is the only writer of that slot, so counting costs
//!   under a nanosecond and threads never fight over a cache line. Shared
//!   atomic counters measured 100× slower with 8 threads allocating. Slots
//!   are handed back when a thread exits. Threads beyond 255 alive at once
//!   share an overflow slot: slower, still correct. Reading the sums
//!   visits only the slots ever claimed (26 ns for every scope, D90).
//! - **What is counted** (D17): allocations, frees and reallocations, and the
//!   bytes the code *asked for*. Counts never reset, so subtracting two
//!   snapshots is always exact.
//! - **Peak live bytes is sampled** each time [`stats`] is called, not tracked
//!   on every allocation (that would need a shared atomic, 40× slower). A
//!   spike that comes and goes within one frame is missed.
//!
//! ## Scopes: whose allocations are they?
//! wgpu and winit allocate a few dozen times every frame for their own
//! bookkeeping (D22), and kiln can't change that. So calls into them run
//! inside a [`Scope`]:
//!
//! ```
//! # #[global_allocator]
//! # static GLOBAL: kiln_alloc::CountingAlloc = kiln_alloc::CountingAlloc;
//! use kiln_alloc::Scope;
//! let before = kiln_alloc::scope_stats(Scope::Renderer);
//! {
//!     let _scope = kiln_alloc::enter(Scope::Renderer);
//!     let bookkeeping: Vec<u8> = Vec::with_capacity(64); // stands in for a wgpu call
//! #   drop(bookkeeping);
//! }
//! assert_eq!(kiln_alloc::scope_stats(Scope::Renderer).since(before).allocs, 1);
//! ```
//!
//! Each scope is counted apart, so the zero-allocation rule can hold for
//! kiln's own code ([`Scope::Kiln`]) while the libraries' counts are still
//! watched for leaks and growth. [`stats`] still counts everything.
//! Switching scope is two thread-local writes; while counting, choosing the
//! scope's counters adds one branch (D34).
//!
//! ## "Who allocated?"
//! With the `backtraces` feature, `kiln_alloc::backtraces` records the call
//! stack of every allocation while armed, and prints a report naming the
//! code responsible (D18).
//!
//! ## Scratch memory: [`Arena`]
//! A bump allocator for memory thrown away whole, such as everything a
//! frame needs only until it ends (D70): 0.77 ns an allocation against
//! mimalloc's 4.1, freed all at once by [`Arena::reset`], and usable for a
//! whole `Vec` through `Vec::new_in(&arena)`. One per thread: the runtime
//! owns the main thread's frame arena, and each job worker owns one.
//! Its blocks come from the heap once, at startup; what is handed out
//! inside them isn't counted as heap allocations ([`Arena::used`] and
//! [`Arena::high_water`] say how full it is).
//!
//! ## Why `unsafe` is allowed here
//! `GlobalAlloc` and `Allocator` are `unsafe trait`s: the compiler can't
//! check that an allocator returns valid memory, so the implementer
//! promises it. The arena also turns raw block memory into references. This is
//! the one crate where the workspace lets `unsafe` in, and every `unsafe`
//! block has a `// SAFETY:` comment saying why it is correct.

#![allow(unsafe_code)]

mod arena;
#[cfg(feature = "backtraces")]
pub mod backtraces;
mod slots;

pub use arena::Arena;

use std::alloc::{GlobalAlloc, Layout};

#[cfg(feature = "mimalloc")]
type Base = mimalloc::MiMalloc;
#[cfg(feature = "mimalloc")]
const BASE: Base = mimalloc::MiMalloc;

#[cfg(not(feature = "mimalloc"))]
type Base = std::alloc::System;
#[cfg(not(feature = "mimalloc"))]
const BASE: Base = std::alloc::System;

/// The name of the allocator underneath the counting: `"mimalloc"` or
/// `"system"`, depending on the `mimalloc` feature.
pub const BASE_NAME: &str = if cfg!(feature = "mimalloc") {
    "mimalloc"
} else {
    "system"
};

/// The counting allocator. Install it with `#[global_allocator]` in a binary.
///
/// Every call is forwarded to the base allocator (mimalloc, or the system
/// allocator with the `mimalloc` feature off); counting adds well under a
/// nanosecond per call. Read the counts with [`stats`].
#[derive(Clone, Copy, Debug, Default)]
pub struct CountingAlloc;

// SAFETY: every method forwards its arguments unchanged to the base
// allocator, which upholds `GlobalAlloc`'s contract, and returns its result
// unchanged. The counting around the calls touches only this crate's own
// statics and never allocates, unwinds or re-enters the allocator.
unsafe impl GlobalAlloc for CountingAlloc {
    #[inline]
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // SAFETY: the caller's guarantees for `layout` pass straight through.
        let p = unsafe { BASE.alloc(layout) };
        if !p.is_null() {
            slots::count_alloc(layout.size());
        }
        p
    }

    #[inline]
    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        // SAFETY: as for `alloc`.
        let p = unsafe { BASE.alloc_zeroed(layout) };
        if !p.is_null() {
            slots::count_alloc(layout.size());
        }
        p
    }

    #[inline]
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: `ptr` came from this allocator, which got it from `BASE`
        // with this same `layout`.
        unsafe { BASE.dealloc(ptr, layout) };
        slots::count_free(layout.size());
    }

    #[inline]
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        // Forwarded as one call, so the base allocator can grow the block in
        // place instead of copying (D17).
        // SAFETY: `ptr` came from `BASE` with `layout`, and the caller
        // guarantees `new_size` is valid for `layout.align()`.
        let p = unsafe { BASE.realloc(ptr, layout, new_size) };
        if !p.is_null() {
            slots::count_realloc(layout.size(), new_size);
        }
        p
    }
}

/// A snapshot of the allocation counts, from [`stats`] or [`thread_stats`].
///
/// Counts are totals since the program started and never go down. Subtract
/// two snapshots with [`since`](AllocStats::since) to see what happened in
/// between, for example during one frame.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AllocStats {
    /// Allocations (including zeroed ones).
    pub allocs: u64,
    /// Frees.
    pub frees: u64,
    /// Reallocations: a block resized, as when a `Vec` or `String` grows.
    pub reallocs: u64,
    /// Bytes requested by allocations, plus growth from reallocations.
    pub bytes_allocated: u64,
    /// Bytes released by frees, plus shrinkage from reallocations.
    pub bytes_freed: u64,
    /// Bytes allocated and not yet freed, when the snapshot was taken.
    pub live_bytes: u64,
    /// The highest `live_bytes` seen by any call to [`stats`] so far. Sampled,
    /// so a spike between two calls is missed (D15).
    pub peak_live_bytes: u64,
}

impl AllocStats {
    /// What happened between `earlier` and `self`: the counts and byte totals
    /// become differences, while `live_bytes` and `peak_live_bytes` keep
    /// `self`'s values (they are levels, not totals).
    ///
    /// ```
    /// let frame_start = kiln_alloc::stats();
    /// // ... one frame ...
    /// let frame = kiln_alloc::stats().since(frame_start);
    /// println!("{} allocations this frame", frame.allocs);
    /// ```
    #[must_use]
    pub fn since(self, earlier: AllocStats) -> AllocStats {
        AllocStats {
            allocs: self.allocs.wrapping_sub(earlier.allocs),
            frees: self.frees.wrapping_sub(earlier.frees),
            reallocs: self.reallocs.wrapping_sub(earlier.reallocs),
            bytes_allocated: self.bytes_allocated.wrapping_sub(earlier.bytes_allocated),
            bytes_freed: self.bytes_freed.wrapping_sub(earlier.bytes_freed),
            live_bytes: self.live_bytes,
            peak_live_bytes: self.peak_live_bytes,
        }
    }

    /// Allocations plus reallocations: every call that may have asked the
    /// allocator for memory. Zero in a well-behaved frame.
    #[must_use]
    pub fn heap_requests(self) -> u64 {
        self.allocs + self.reallocs
    }
}

/// Whose allocations these are: kiln's own code, or a library kiln calls.
/// Every thread starts in [`Scope::Kiln`]; [`enter`] switches it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Scope {
    /// kiln's own code and the game's: everything not inside another scope.
    /// This is the count that must be zero per frame (D19, D22).
    Kiln = 0,
    /// Inside calls to the GPU library (wgpu), made by `kiln-render`.
    Renderer = 1,
    /// Inside the windowing library (winit), while it handles OS events
    /// between kiln's callbacks. Set by `kiln-platform`.
    Platform = 2,
    /// Development tools that a shipped game doesn't run, such as the
    /// thread that watches shader files for hot reload (D40).
    Dev = 3,
    /// The asset loader (D102): its thread's reads, parses and staging
    /// buffers, and the main thread's handing over of what arrived.
    /// Loading is expected to allocate; a frame with nothing arriving
    /// allocates nothing in any scope.
    Assets = 4,
    /// The audio device's own thread (D124): opening, reopening and
    /// closing the sound device. The audio callback itself stays in
    /// [`Scope::Kiln`] and must allocate nothing (D129).
    Audio = 5,
}

impl Scope {
    /// How many scopes there are.
    pub const COUNT: usize = 6;
    /// Every scope, in order.
    pub const ALL: [Scope; Scope::COUNT] = [
        Scope::Kiln,
        Scope::Renderer,
        Scope::Platform,
        Scope::Dev,
        Scope::Assets,
        Scope::Audio,
    ];

    /// A short lower-case name, for reports and trace counters.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Scope::Kiln => "kiln",
            Scope::Renderer => "renderer",
            Scope::Platform => "platform",
            Scope::Dev => "dev",
            Scope::Assets => "assets",
            Scope::Audio => "audio",
        }
    }

    pub(crate) fn from_index(i: usize) -> Scope {
        match i {
            1 => Scope::Renderer,
            2 => Scope::Platform,
            3 => Scope::Dev,
            4 => Scope::Assets,
            5 => Scope::Audio,
            _ => Scope::Kiln,
        }
    }
}

/// Puts the calling thread in `scope` until the returned guard is dropped,
/// then back in whatever scope it was in before (so scopes nest).
///
/// Costs a few nanoseconds and never allocates. The guard can't be sent to
/// another thread: a scope belongs to the thread that entered it.
#[must_use = "the scope ends when the guard is dropped"]
pub fn enter(scope: Scope) -> ScopeGuard {
    ScopeGuard {
        previous: slots::set_scope(scope),
        _not_send: std::marker::PhantomData,
    }
}

/// Returned by [`enter`]: ends the scope when dropped.
#[derive(Debug)]
pub struct ScopeGuard {
    previous: Scope,
    /// A raw pointer is neither `Send` nor `Sync`, so neither is the guard.
    _not_send: std::marker::PhantomData<*const ()>,
}

impl Drop for ScopeGuard {
    fn drop(&mut self) {
        slots::set_scope(self.previous);
    }
}

/// The scope the calling thread is in.
#[must_use]
pub fn current_scope() -> Scope {
    slots::scope()
}

/// Allocation counts made inside `scope`, on every thread, since the program
/// started. Doesn't allocate; about as cheap as [`stats`]. `live_bytes` and
/// `peak_live_bytes` are 0: a block allocated in one scope may be freed in
/// another.
///
/// The scopes add up to [`stats`]: kiln's own count is
/// `scope_stats(Scope::Kiln)`.
#[must_use]
pub fn scope_stats(scope: Scope) -> AllocStats {
    slots::scope_stats(scope)
}

/// Allocation counts for the whole process, every scope included. Doesn't
/// allocate. Takes about 0.45 µs (it adds up every thread's counters in every
/// scope), so it is cheap enough to call every frame.
///
/// All zeros if [`CountingAlloc`] isn't the global allocator.
#[must_use]
pub fn stats() -> AllocStats {
    slots::scoped_stats().total
}

/// The whole process's counts and each scope's, from one pass over the
/// counters: the same cost as [`stats`]. What the frame loop reads once per
/// frame.
#[must_use]
pub fn scoped_stats() -> ScopedStats {
    slots::scoped_stats()
}

/// Returned by [`scoped_stats`]: the totals and each [`Scope`]'s share.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ScopedStats {
    /// Every scope together, as [`stats`] returns it.
    pub total: AllocStats,
    /// Each scope's counts, indexed by `Scope as usize`. `live_bytes` and
    /// `peak_live_bytes` are 0 in these.
    pub scopes: [AllocStats; Scope::COUNT],
}

impl ScopedStats {
    /// One scope's counts.
    #[must_use]
    pub fn scope(&self, scope: Scope) -> AllocStats {
        self.scopes[scope as usize]
    }

    /// What happened between `earlier` and `self`, as [`AllocStats::since`]
    /// does it, for the total and every scope.
    #[must_use]
    pub fn since(&self, earlier: &ScopedStats) -> ScopedStats {
        ScopedStats {
            total: self.total.since(earlier.total),
            scopes: std::array::from_fn(|i| self.scopes[i].since(earlier.scopes[i])),
        }
    }
}

/// Allocation counts for the calling thread only, unaffected by what other
/// threads do. Useful to check that a piece of code doesn't allocate, even
/// while other threads are busy:
///
/// ```
/// let before = kiln_alloc::thread_stats();
/// let x = 2 + 2;                                 // no heap involved
/// assert_eq!(kiln_alloc::thread_stats().since(before).allocs, 0);
/// # let _ = x;
/// ```
///
/// The totals include those of earlier threads that used the same counter
/// slot, so only differences between two snapshots are meaningful. If more
/// than 255 threads are alive at once, the extra threads share one slot and
/// their counts mix. `live_bytes` and `peak_live_bytes` are 0: memory freed
/// on another thread would make them meaningless.
#[must_use]
pub fn thread_stats() -> AllocStats {
    slots::thread_stats()
}

#[cfg(test)]
mod tests;
