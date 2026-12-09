//! Per-thread counter slots: the hot path (docs/DECISIONS.md D15).
//!
//! A static table of 256 slots, each on its own 64-byte cache line. A thread
//! claims a free slot on its first allocation and remembers its index in a
//! thread-local. Only the owner writes a slot, with a plain load and store
//! (no locked instruction), so counting costs well under a nanosecond and
//! never makes cores fight over a cache line. Readers add up every slot.
//!
//! When a thread exits, a thread-local with a destructor hands its slot
//! back. The counts stay: the next owner carries on from them, so the sums
//! only grow and the difference between two snapshots is always exact.
//!
//! Slot 0 is the overflow slot, shared by threads that found no free slot
//! (more than 255 alive at once) and by a thread's last allocations while it
//! shuts down. It is updated with atomic adds: slower, still correct.
//!
//! **Scopes** (D22, D34): each scope has its own 256 slots, in one flat table.
//! The thread's current scope lives in the spare high bits of the same
//! thread-local as its slot index, and that combined value is the index into
//! the table: a scope costs no extra thread-local read and no decoding.

use crate::{AllocStats, Scope, ScopedStats};
use core::sync::atomic::Ordering::{Acquire, Relaxed, Release};
use core::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize};
use std::cell::Cell;

/// Number of slots, including the overflow slot 0.
pub(crate) const SLOT_COUNT: usize = 256;

/// The thread hasn't allocated yet.
const UNCLAIMED: u16 = u16::MAX;
/// The thread uses the shared overflow slot.
pub(crate) const OVERFLOW: u16 = 0;
/// The thread-local `SLOT` holds the slot index in its low 8 bits and the
/// current [`Scope`] above them.
const INDEX_MASK: u16 = 0xFF;
const SCOPE_SHIFT: u32 = 8;

/// One thread's counters. Aligned to a cache line so two threads' slots
/// never share one (sharing would make their writes slow each other down).
#[repr(align(64))]
pub(crate) struct Slot {
    /// Claimed by a live thread.
    owned: AtomicBool,
    pub(crate) allocs: AtomicU64,
    pub(crate) frees: AtomicU64,
    pub(crate) reallocs: AtomicU64,
    pub(crate) bytes_allocated: AtomicU64,
    pub(crate) bytes_freed: AtomicU64,
}

const _: () = assert!(size_of::<Slot>() == 64);

impl Slot {
    const fn new() -> Slot {
        Slot {
            owned: AtomicBool::new(false),
            allocs: AtomicU64::new(0),
            frees: AtomicU64::new(0),
            reallocs: AtomicU64::new(0),
            bytes_allocated: AtomicU64::new(0),
            bytes_freed: AtomicU64::new(0),
        }
    }

    fn snapshot(&self) -> AllocStats {
        AllocStats {
            allocs: self.allocs.load(Relaxed),
            frees: self.frees.load(Relaxed),
            reallocs: self.reallocs.load(Relaxed),
            bytes_allocated: self.bytes_allocated.load(Relaxed),
            bytes_freed: self.bytes_freed.load(Relaxed),
            live_bytes: 0,
            peak_live_bytes: 0,
        }
    }
}

/// Every scope's counters in one flat table: `SLOTS[scope * 256 + slot]`.
/// That is exactly the value the thread-local `SLOT` holds (scope in the high
/// bits, slot in the low 8), so finding the counters needs no decoding. Only
/// the first 256 entries' `owned` flags are used: they say who owns slot `i`
/// in every scope.
pub(crate) static SLOTS: [Slot; SLOT_COUNT * Scope::COUNT] =
    [const { Slot::new() }; SLOT_COUNT * Scope::COUNT];

/// The part of [`SLOTS`] that counts `scope`.
fn table(scope: Scope) -> &'static [Slot] {
    let start = scope as usize * SLOT_COUNT;
    &SLOTS[start..start + SLOT_COUNT]
}

/// The slots of `scope` that were ever claimed: every count is in them.
fn used(scope: Scope) -> &'static [Slot] {
    &table(scope)[..HIGH.load(Acquire)]
}

/// One past the highest slot ever claimed: readers sum only up to it
/// (about 20 of 256 in a game, D90, P6). Raised before a new owner counts
/// anything in its slot.
static HIGH: AtomicUsize = AtomicUsize::new(1);

/// Highest live-bytes total seen by [`stats`].
static PEAK: AtomicU64 = AtomicU64::new(0);

thread_local! {
    /// This thread's slot index, `UNCLAIMED` before its first allocation.
    /// No destructor, so it stays readable while the thread shuts down.
    static SLOT: Cell<u16> = const { Cell::new(UNCLAIMED) };
    /// Has a destructor, which hands the slot back when the thread exits.
    static RELEASE: SlotRelease = const { SlotRelease };
}

struct SlotRelease;

impl Drop for SlotRelease {
    fn drop(&mut self) {
        // Anything this thread frees from now on (other thread-locals'
        // destructors still run) goes to the overflow slot, in the scope it
        // is in (R23: it used to land in Kiln's).
        let v = SLOT
            .try_with(|s| {
                let v = s.get();
                s.set(if v == UNCLAIMED {
                    OVERFLOW
                } else {
                    v & !INDEX_MASK
                });
                v
            })
            .unwrap_or(OVERFLOW);
        let i = v & INDEX_MASK;
        if v != UNCLAIMED && i != OVERFLOW {
            // Release: the next owner's claim (Acquire) sees our counts.
            SLOTS[usize::from(i)].owned.store(false, Release);
        }
    }
}

/// Adds `n` to a counter. The owner of a slot is its only writer, so a plain
/// load and store is enough; the shared overflow slot needs a real atomic
/// add.
#[inline(always)]
fn add(counter: &AtomicU64, n: u64, shared: bool) {
    if shared {
        counter.fetch_add(n, Relaxed);
    } else {
        counter.store(counter.load(Relaxed).wrapping_add(n), Relaxed);
    }
}

/// Runs `f` on this thread's slot in its current scope's table, claiming a
/// slot first if needed. `f` also learns whether the slot is shared and
/// whether the scope is [`Scope::Kiln`].
#[inline(always)]
fn with_slot(f: impl FnOnce(&Slot, bool, bool)) {
    let v = current();
    f(
        &SLOTS[usize::from(v)],
        v & INDEX_MASK == OVERFLOW,
        v >> SCOPE_SHIFT == 0,
    );
}

/// This thread's slot index, claiming one on first use.
#[inline(always)]
pub(crate) fn current_slot() -> u16 {
    current() & INDEX_MASK
}

/// This thread's slot index and scope bits, claiming a slot on first use.
#[inline(always)]
fn current() -> u16 {
    match SLOT.try_with(Cell::get) {
        Ok(UNCLAIMED) => claim(),
        Ok(i) => i,
        Err(_) => OVERFLOW,
    }
}

/// First allocation on this thread: find a free slot.
#[cold]
#[inline(never)]
fn claim() -> u16 {
    // Until we're done, any allocation made by registering the destructor
    // below counts in the overflow slot instead of coming back here.
    if SLOT.try_with(|s| s.set(OVERFLOW)).is_err() {
        return OVERFLOW;
    }
    for (i, slot) in SLOTS[..SLOT_COUNT].iter().enumerate().skip(1) {
        // Acquire: see the counts the slot's previous owner left.
        if slot
            .owned
            .compare_exchange(false, true, Acquire, Relaxed)
            .is_ok()
        {
            // Touching RELEASE registers its destructor, which frees the
            // slot at thread exit. std's destructor list doesn't allocate
            // through the global allocator (checked for Rust 1.100, D15).
            if RELEASE.try_with(|_| ()).is_err() {
                // The thread is already shutting down: no way to get the slot
                // back later, so don't keep it.
                slot.owned.store(false, Release);
                return OVERFLOW;
            }
            // Readers must see the slot before it counts anything.
            HIGH.fetch_max(i + 1, Release);
            let i = i as u16;
            let _ = SLOT.try_with(|s| s.set(i));
            return i;
        }
    }
    OVERFLOW
}

#[inline(always)]
pub(crate) fn count_alloc(size: usize) {
    with_slot(|s, shared, _kiln| {
        add(&s.allocs, 1, shared);
        add(&s.bytes_allocated, size as u64, shared);
        // "Who allocated?" looks for kiln's own allocations only.
        #[cfg(feature = "backtraces")]
        if _kiln {
            crate::backtraces::on_alloc(size);
        }
    });
}

#[inline(always)]
pub(crate) fn count_free(size: usize) {
    with_slot(|s, shared, _kiln| {
        add(&s.frees, 1, shared);
        add(&s.bytes_freed, size as u64, shared);
    });
}

#[inline(always)]
pub(crate) fn count_realloc(old: usize, new: usize) {
    with_slot(|s, shared, _kiln| {
        add(&s.reallocs, 1, shared);
        if new >= old {
            add(&s.bytes_allocated, (new - old) as u64, shared);
        } else {
            add(&s.bytes_freed, (old - new) as u64, shared);
        }
        #[cfg(feature = "backtraces")]
        if _kiln {
            crate::backtraces::on_alloc(new);
        }
    });
}

/// Switches this thread to `scope`; returns the scope it was in.
pub(crate) fn set_scope(scope: Scope) -> Scope {
    let v = current();
    let _ = SLOT.try_with(|s| s.set((v & INDEX_MASK) | ((scope as u16) << SCOPE_SHIFT)));
    Scope::from_index(usize::from(v >> SCOPE_SHIFT))
}

/// Adds the counts of `slots` to `t`.
fn sum_into(t: &mut AllocStats, slots: &[Slot]) {
    for s in slots {
        add_counts(t, s.snapshot());
    }
}

fn add_counts(t: &mut AllocStats, s: AllocStats) {
    t.allocs += s.allocs;
    t.frees += s.frees;
    t.reallocs += s.reallocs;
    t.bytes_allocated += s.bytes_allocated;
    t.bytes_freed += s.bytes_freed;
}

/// Every scope's sums in one pass, plus the total with live and peak bytes.
pub(crate) fn scoped_stats() -> ScopedStats {
    let mut scopes = [AllocStats::default(); Scope::COUNT];
    for (scope, sums) in Scope::ALL.into_iter().zip(scopes.iter_mut()) {
        sum_into(sums, used(scope));
    }
    let mut t = AllocStats::default();
    for s in scopes {
        add_counts(&mut t, s);
    }
    // The slots aren't read all at the same instant, so a block allocated on
    // one thread and freed on another can briefly look freed before it was
    // allocated. Saturate rather than wrap around.
    t.live_bytes = t.bytes_allocated.saturating_sub(t.bytes_freed);
    t.peak_live_bytes = PEAK.fetch_max(t.live_bytes, Relaxed).max(t.live_bytes);
    ScopedStats { total: t, scopes }
}

/// One scope's counts, all threads. Live and peak bytes are 0.
pub(crate) fn scope_stats(scope: Scope) -> AllocStats {
    let mut t = AllocStats::default();
    sum_into(&mut t, used(scope));
    t
}

/// The scope the calling thread is in (without claiming a slot).
pub(crate) fn scope() -> Scope {
    match SLOT.try_with(Cell::get) {
        Ok(v) if v != UNCLAIMED => Scope::from_index(usize::from(v >> SCOPE_SHIFT)),
        _ => Scope::Kiln,
    }
}

/// The calling thread's counts in one scope. For exact tests: other threads
/// can't disturb them.
#[cfg(test)]
pub(crate) fn thread_scope_stats(scope: Scope) -> AllocStats {
    table(scope)[usize::from(current_slot())].snapshot()
}

/// The calling thread's slot (claiming one if needed), all scopes.
pub(crate) fn thread_stats() -> AllocStats {
    let i = usize::from(current_slot());
    let mut t = AllocStats::default();
    for scope in Scope::ALL {
        add_counts(&mut t, table(scope)[i].snapshot());
    }
    t
}

#[cfg(test)]
mod tests {
    use super::*;

    /// R23: frees made while a thread shuts down (after its slot was
    /// handed back) count in the scope the thread was in, not in Kiln's.
    #[test]
    fn teardown_frees_keep_their_scope() {
        const SIZE: usize = 777_777;
        let overflow = |scope| {
            table(scope)[usize::from(OVERFLOW)]
                .bytes_freed
                .load(Relaxed)
        };
        let before = overflow(Scope::Dev);
        std::thread::spawn(|| {
            std::mem::forget(crate::enter(Scope::Dev));
            let late = vec![1u8; SIZE];
            // What the thread-local's destructor does at thread exit; the
            // real one later finds the slot already handed back.
            drop(SlotRelease);
            drop(late);
        })
        .join()
        .unwrap();
        assert!(overflow(Scope::Dev) - before >= SIZE as u64);
    }

    /// P6: every claimed slot is below the high-water mark.
    #[test]
    fn claimed_slots_are_below_the_mark() {
        let _ = Box::new(1u8);
        assert!(usize::from(current_slot()) < HIGH.load(Acquire));
    }
}
