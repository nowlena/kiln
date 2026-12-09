//! Per-thread recording: the hot path.
//!
//! Each thread owns a buffer in thread-local storage. Recording a zone reads
//! the clock twice and appends 16 bytes to that buffer: no locks, no atomics
//! (beyond one plain load of the name id), and no allocation once the buffer
//! exists. Measured cost: ~16 ns per zone, which is the cost of the two clock
//! reads (docs/DECISIONS.md, D11).

use crate::clock::ticks;
use crate::collector::{TOO_MANY_NAMES, collector};
use crate::event::{CounterEvent, ZoneEvent};
use core::marker::PhantomData;
use core::sync::atomic::{AtomicU16, Ordering::Relaxed};
use std::cell::RefCell;

/// Zones a thread can record between two flushes (1 MB).
pub(crate) const LOCAL_ZONE_CAPACITY: usize = 1 << 16;
/// Counter samples a thread can record between two flushes.
pub(crate) const LOCAL_COUNTER_CAPACITY: usize = 1 << 12;

pub(crate) struct Local {
    pub zones: Vec<ZoneEvent>,
    pub counters: Vec<CounterEvent>,
    /// Current nesting depth of open zones.
    pub depth: u8,
    /// Thread id in the collector; 0 until the thread first records.
    pub thread: u16,
    /// Zones lost because the buffer was full (a sign flushes are too rare).
    pub dropped: u64,
    /// Counter samples lost the same way (R19).
    pub dropped_counters: u64,
}

thread_local! {
    pub(crate) static LOCAL: RefCell<Local> = const {
        RefCell::new(Local {
            zones: Vec::new(),
            counters: Vec::new(),
            depth: 0,
            thread: 0,
            dropped: 0,
            dropped_counters: 0,
        })
    };
}

impl Local {
    /// First use on this thread: register the thread and get its buffers,
    /// either left by an exited thread in the same slot or newly allocated.
    /// Happens once per thread.
    #[cold]
    pub(crate) fn init(&mut self, name: Option<&str>) {
        if self.thread != 0 {
            return;
        }
        let current = std::thread::current();
        let reg = collector().register_thread(name.or(current.name()));
        self.thread = reg.id;
        // Allocate outside the collector's lock, and only if no buffers were
        // handed down.
        self.zones = reg.zones;
        self.counters = reg.counters;
        self.zones.clear();
        self.counters.clear();
        self.zones
            .reserve_exact(LOCAL_ZONE_CAPACITY.saturating_sub(self.zones.capacity()));
        self.counters
            .reserve_exact(LOCAL_COUNTER_CAPACITY.saturating_sub(self.counters.capacity()));
    }

    #[inline(always)]
    fn record_zone(&mut self, e: ZoneEvent) {
        if self.zones.len() < self.zones.capacity() {
            self.zones.push(e);
        } else {
            self.record_zone_slow(e);
        }
    }

    #[cold]
    #[inline(never)]
    fn record_zone_slow(&mut self, e: ZoneEvent) {
        if self.thread == 0 {
            self.init(None);
            self.zones.push(e);
        } else {
            self.dropped += 1;
        }
    }

    #[inline]
    fn record_counter(&mut self, e: CounterEvent) {
        if self.thread == 0 {
            self.init(None);
        }
        if self.counters.len() < self.counters.capacity() {
            self.counters.push(e);
        } else {
            self.dropped_counters += 1;
        }
    }

    /// Hands this thread's batch to the collector.
    pub(crate) fn flush(&mut self) {
        if self.thread != 0
            && (!self.zones.is_empty()
                || !self.counters.is_empty()
                || self.dropped > 0
                || self.dropped_counters > 0)
        {
            collector().absorb(self);
        }
    }
}

impl Drop for Local {
    /// A thread that exits keeps its last batch: flush it on the way out,
    /// and free its slot and buffers for the next thread.
    fn drop(&mut self) {
        if self.thread != 0 {
            let mut c = collector();
            c.absorb(self);
            c.thread_exited(self);
        }
    }
}

/// A zone or counter name, interned to a small id the first time it is used.
/// Created by the [`zone!`](crate::zone) and [`counter!`](crate::counter)
/// macros, one per call site; not meant to be used directly.
#[doc(hidden)]
pub struct ZoneName {
    name: &'static str,
    id: AtomicU16,
}

impl ZoneName {
    /// A name not yet registered.
    #[must_use]
    pub const fn new(name: &'static str) -> ZoneName {
        ZoneName {
            name,
            id: AtomicU16::new(0),
        }
    }

    /// The name's id, registering it on first use.
    #[inline(always)]
    pub fn id(&'static self) -> u16 {
        match self.id.load(Relaxed) {
            0 => self.register(),
            id => id,
        }
    }

    #[cold]
    #[inline(never)]
    fn register(&'static self) -> u16 {
        let mut c = collector();
        // Another thread may have registered it while we waited for the lock.
        let id = match self.id.load(Relaxed) {
            0 => c.intern(self.name),
            id => id,
        };
        if id != TOO_MANY_NAMES {
            self.id.store(id, Relaxed);
        }
        id
    }
}

/// Measures the time until it is dropped. Created by [`zone!`](crate::zone);
/// not meant to be used directly.
///
/// It can't be sent to another thread (zones nest per thread).
#[doc(hidden)]
#[must_use = "a zone measures until its guard is dropped; `let _ = ...` would end it at once"]
pub struct ZoneGuard {
    start: u64,
    name: u16,
    _not_send: PhantomData<*const ()>,
}

impl ZoneGuard {
    /// Opens a zone.
    #[inline(always)]
    pub fn begin(name: &'static ZoneName) -> ZoneGuard {
        let name = name.id();
        LOCAL.with_borrow_mut(|l| l.depth = l.depth.saturating_add(1));
        // Read the clock last, so the bookkeeping above isn't counted.
        ZoneGuard {
            start: ticks(),
            name,
            _not_send: PhantomData,
        }
    }
}

impl Drop for ZoneGuard {
    #[inline(always)]
    fn drop(&mut self) {
        // Read the clock first, so the bookkeeping below isn't counted.
        let end = ticks();
        LOCAL.with_borrow_mut(|l| {
            l.depth = l.depth.saturating_sub(1);
            let depth = l.depth;
            l.record_zone(ZoneEvent::new(self.start, end, self.name, depth));
        });
    }
}

/// Records a counter sample. Called by [`counter!`](crate::counter); not
/// meant to be used directly.
#[doc(hidden)]
#[inline]
pub fn record_counter(name: &'static ZoneName, value: f64) {
    let name = name.id();
    let t = ticks();
    LOCAL.with_borrow_mut(|l| {
        l.record_counter(CounterEvent {
            ticks: t,
            value,
            name,
        })
    });
}
