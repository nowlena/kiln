//! [`Arena`]: a bump allocator for scratch memory that is thrown away whole
//! (docs/DECISIONS.md D70).
//!
//! An arena owns a few large blocks taken from the heap once. Allocating
//! moves an offset forward through the current block (0.77 ns, against
//! mimalloc's 4.1 ns for an allocate + free); [`Arena::reset`] moves it back
//! to the start, which frees everything at once. Like a request-scoped
//! buffer a web server drops when the request ends.
//!
//! The borrow checker keeps it safe: every allocation borrows the arena,
//! and [`reset`](Arena::reset) takes it mutably, so no reference into arena
//! memory can be used after a reset.

use std::alloc::{AllocError, Allocator, Layout};
use std::cell::{Cell, RefCell};
use std::fmt;
use std::marker::PhantomData;
use std::ptr::NonNull;

/// Blocks are aligned to a cache line, so the first allocation of any
/// common type needs no padding.
const BLOCK_ALIGN: usize = 64;

/// Room for this many blocks is reserved up front, so adding a block
/// allocates the block and nothing else.
const BLOCK_SLOTS: usize = 16;

/// One block of arena memory, from the heap.
struct Block {
    ptr: NonNull<u8>,
    size: usize,
}

impl Block {
    /// Takes a block of `size` bytes from the heap: one counted allocation.
    fn new(size: usize) -> Block {
        let layout = block_layout(size);
        // SAFETY: `layout` has a non-zero size (`block_layout` makes it at
        // least `BLOCK_ALIGN`).
        let p = unsafe { std::alloc::alloc(layout) };
        let Some(ptr) = NonNull::new(p) else {
            std::alloc::handle_alloc_error(layout);
        };
        Block {
            ptr,
            size: layout.size(),
        }
    }

    /// The offset in this block where an allocation of `layout` would
    /// start, if it fits after `from`.
    fn fit(&self, from: usize, layout: Layout) -> Option<usize> {
        let addr = self.ptr.as_ptr().addr();
        let start = (addr.checked_add(from)?).checked_next_multiple_of(layout.align())? - addr;
        let end = start.checked_add(layout.size())?;
        (end <= self.size).then_some(start)
    }
}

fn block_layout(size: usize) -> Layout {
    Layout::from_size_align(size.max(BLOCK_ALIGN), BLOCK_ALIGN)
        .unwrap_or_else(|_| panic!("an arena block of {size} bytes is too large"))
}

/// A bump allocator over blocks reserved up front (D70).
///
/// ```
/// use kiln_alloc::Arena;
///
/// let mut arena = Arena::new(64 * 1024);
/// let total = arena.alloc(0u32);                   // a value
/// let near = arena.alloc_slice_fill_with(8, |i| i as u16);  // a slice
/// let mut list = Vec::with_capacity_in(16, &arena);     // a whole Vec
/// list.extend_from_slice(near);
/// *total = list.len() as u32;
/// assert_eq!(*total, 8);
/// drop(list);
/// arena.reset();                                   // everything freed at once
/// assert_eq!(arena.used(), 0);
/// ```
///
/// - **Values must be `Copy`** for [`alloc`](Arena::alloc) and the slice
///   calls: an arena never runs destructors, so a `String` stored in one
///   would leak its own heap memory. A `Vec<T, &Arena>` made with
///   `Vec::new_in(&arena)` still drops its elements as usual.
/// - **One arena per thread.** `Arena` can be moved to another thread but
///   not shared between threads (its offset is a plain `Cell`: one shared
///   arena with an atomic offset measured 25–40× slower with 8 threads,
///   D70).
/// - **When full**, it takes another block from the heap, at least as large
///   as the first. That is a counted allocation (a frame that does it shows
///   up in the overlay and fails `zero_alloc`); the block is kept, so later
///   resets reuse it and the same amount of scratch never allocates again.
/// - A `Vec` in an arena grows **in place** while it is the newest thing in
///   the arena; otherwise growing copies it to fresh arena memory, and the
///   old space is wasted until the next reset.
pub struct Arena {
    /// Every block; `blocks[0]` is the first, reserved by [`Arena::new`].
    /// Touched only when moving to another block and at reset.
    blocks: RefCell<Vec<Block>>,
    /// The block being filled: its index, start, size, and the offset of
    /// its first free byte. Copies of `blocks[current]`'s values, so the
    /// fast path reads no `RefCell`.
    current: Cell<usize>,
    base: Cell<NonNull<u8>>,
    size: Cell<usize>,
    offset: Cell<usize>,
    /// Bytes used in the blocks before the current one.
    used_before: Cell<usize>,
    /// The most bytes in use at any reset so far.
    high_water: Cell<usize>,
    /// Blocks added because the arena was full.
    grown: Cell<u32>,
    /// `Cell` already makes the arena `!Sync`; this says so out loud.
    _not_sync: PhantomData<Cell<()>>,
}

// SAFETY: an `Arena` owns its blocks (nothing else points into them while
// the arena can be moved: every reference into arena memory borrows the
// arena, so it can't be moved while one exists). Moving the owner to
// another thread moves sole access with it. It stays `!Sync`.
unsafe impl Send for Arena {}

impl Arena {
    /// An arena with one block of `capacity` bytes, taken from the heap now
    /// (one allocation, plus one for its list of blocks).
    #[must_use]
    pub fn new(capacity: usize) -> Arena {
        let first = Block::new(capacity);
        let (base, size) = (first.ptr, first.size);
        let mut blocks = Vec::with_capacity(BLOCK_SLOTS);
        blocks.push(first);
        Arena {
            blocks: RefCell::new(blocks),
            current: Cell::new(0),
            base: Cell::new(base),
            size: Cell::new(size),
            offset: Cell::new(0),
            used_before: Cell::new(0),
            high_water: Cell::new(0),
            grown: Cell::new(0),
            _not_sync: PhantomData,
        }
    }

    /// Room for `layout`, from the current block, or the slow path when it
    /// doesn't fit. Zero-sized requests get a dangling, aligned pointer.
    #[inline]
    fn bump(&self, layout: Layout) -> NonNull<u8> {
        if layout.size() == 0 {
            // A well-aligned dangling pointer: valid for zero-sized values.
            return NonNull::without_provenance(
                std::num::NonZeroUsize::new(layout.align()).unwrap_or(std::num::NonZeroUsize::MIN),
            );
        }
        let base = self.base.get();
        let addr = base.as_ptr().addr();
        let from = addr + self.offset.get();
        // Alignments are powers of two: round `from` up to the next multiple.
        let start = ((from + layout.align() - 1) & !(layout.align() - 1)) - addr;
        if let Some(end) = start.checked_add(layout.size())
            && end <= self.size.get()
        {
            self.offset.set(end);
            // SAFETY: `start + size <= self.size` with `size > 0`, so `start`
            // is inside the current block.
            return unsafe { base.add(start) };
        }
        self.bump_slow(layout)
    }

    /// The current block is full: move on to a later block that fits, or
    /// add one.
    #[cold]
    #[inline(never)]
    fn bump_slow(&self, layout: Layout) -> NonNull<u8> {
        let mut blocks = self.blocks.borrow_mut();
        let mut next = self.current.get() + 1;
        while let Some(b) = blocks.get(next) {
            if b.fit(0, layout).is_some() {
                break;
            }
            next += 1;
        }
        if next == blocks.len() {
            // Never smaller than the first block: an arena that overflowed
            // once by a little shouldn't do it again by a little more.
            let need = layout.size() + layout.align();
            let size = need.max(blocks[0].size);
            blocks.push(Block::new(size));
            self.grown.set(self.grown.get() + 1);
            next = blocks.len() - 1;
        }
        self.used_before
            .set(self.used_before.get() + self.offset.get());
        let b = &blocks[next];
        let start = b.fit(0, layout).expect("the block was chosen to fit");
        self.current.set(next);
        self.base.set(b.ptr);
        self.size.set(b.size);
        self.offset.set(start + layout.size());
        // SAFETY: `fit` checked that `start + size <= b.size`.
        unsafe { b.ptr.add(start) }
    }

    /// Moves `value` into the arena and returns it, for as long as the
    /// arena is borrowed.
    #[inline]
    #[allow(
        clippy::mut_from_ref,
        reason = "each call hands out fresh, disjoint memory, as bumpalo's alloc does"
    )]
    pub fn alloc<T: Copy>(&self, value: T) -> &mut T {
        let p = self.bump(Layout::new::<T>()).cast::<T>();
        // SAFETY: `p` is aligned for `T`, valid for `size_of::<T>()` bytes
        // (or dangling and aligned for a zero-sized `T`), and no other
        // reference to it exists: `bump` never hands out the same bytes
        // twice before a reset, and reset needs `&mut self`, which can't
        // happen while the returned borrow of `self` lives.
        unsafe {
            p.write(value);
            &mut *p.as_ptr()
        }
    }

    /// Copies `src` into the arena.
    #[inline]
    #[allow(clippy::mut_from_ref, reason = "fresh, disjoint memory, as for alloc")]
    pub fn alloc_slice_copy<T: Copy>(&self, src: &[T]) -> &mut [T] {
        let layout = Layout::for_value(src);
        let p = self.bump(layout).cast::<T>();
        // SAFETY: as for `alloc`, for `src.len()` values; the source is
        // other memory (a live `&[T]` can't point into bytes `bump` just
        // handed out).
        unsafe {
            std::ptr::copy_nonoverlapping(src.as_ptr(), p.as_ptr(), src.len());
            std::slice::from_raw_parts_mut(p.as_ptr(), src.len())
        }
    }

    /// A slice of `len` values in the arena, the `i`th being `f(i)`.
    #[inline]
    #[allow(clippy::mut_from_ref, reason = "fresh, disjoint memory, as for alloc")]
    pub fn alloc_slice_fill_with<T: Copy>(
        &self,
        len: usize,
        mut f: impl FnMut(usize) -> T,
    ) -> &mut [T] {
        let layout = Layout::array::<T>(len).expect("slice too large");
        let p = self.bump(layout).cast::<T>();
        for i in 0..len {
            // SAFETY: `i < len`, inside the room `bump` gave. If `f` panics
            // the slice is never handed out; `T: Copy` needs no clean-up.
            unsafe { p.add(i).write(f(i)) };
        }
        // SAFETY: all `len` values were written just above.
        unsafe { std::slice::from_raw_parts_mut(p.as_ptr(), len) }
    }

    /// A slice of `len` copies of `value` in the arena.
    #[inline]
    #[allow(clippy::mut_from_ref, reason = "fresh, disjoint memory, as for alloc")]
    pub fn alloc_slice_fill<T: Copy>(&self, len: usize, value: T) -> &mut [T] {
        self.alloc_slice_fill_with(len, |_| value)
    }

    /// Copies `s` into the arena: a label for one frame.
    #[inline]
    #[allow(clippy::mut_from_ref, reason = "fresh, disjoint memory, as for alloc")]
    pub fn alloc_str(&self, s: &str) -> &mut str {
        let bytes = self.alloc_slice_copy(s.as_bytes());
        // SAFETY: a copy of a `str`'s bytes is valid UTF-8.
        unsafe { std::str::from_utf8_unchecked_mut(bytes) }
    }

    /// An empty `Vec` that lives in the arena: `Vec::new_in(&arena)`.
    #[inline]
    #[must_use]
    pub fn vec<T>(&self) -> Vec<T, &Arena> {
        Vec::new_in(self)
    }

    /// A `Vec` in the arena with room for `capacity` values.
    #[inline]
    #[must_use]
    pub fn vec_with_capacity<T>(&self, capacity: usize) -> Vec<T, &Arena> {
        Vec::with_capacity_in(capacity, self)
    }

    /// Frees everything at once: the next allocation starts at the
    /// beginning of the first block again. Every block is kept. Takes
    /// `&mut self`, so the compiler refuses any use of arena memory after
    /// it.
    pub fn reset(&mut self) {
        let used = self.used();
        if used > self.high_water.get() {
            self.high_water.set(used);
        }
        let blocks = self.blocks.get_mut();
        self.current.set(0);
        self.base.set(blocks[0].ptr);
        self.size.set(blocks[0].size);
        self.offset.set(0);
        self.used_before.set(0);
    }

    /// Bytes handed out since the last reset, alignment padding included.
    /// (Space left at the end of a block that was full counts as unused.)
    #[must_use]
    pub fn used(&self) -> usize {
        self.used_before.get() + self.offset.get()
    }

    /// Bytes in all blocks together.
    #[must_use]
    pub fn capacity(&self) -> usize {
        self.blocks.borrow().iter().map(|b| b.size).sum()
    }

    /// The most bytes [`used`](Arena::used) held at any reset so far: how
    /// big the arena needs to be.
    #[must_use]
    pub fn high_water(&self) -> usize {
        self.high_water.get().max(self.used())
    }

    /// Blocks added since [`Arena::new`] because the arena was full. More
    /// than 0 means the starting size is too small.
    #[must_use]
    pub fn blocks_added(&self) -> u32 {
        self.grown.get()
    }

    /// Whether `ptr .. ptr + size` is the newest allocation in the current
    /// block: then it can grow, shrink or be freed in place.
    fn is_last(&self, ptr: NonNull<u8>, size: usize) -> Option<usize> {
        let base = self.base.get().as_ptr().addr();
        let start = ptr.as_ptr().addr().checked_sub(base)?;
        (start <= self.size.get() && start + size == self.offset.get()).then_some(start)
    }
}

impl Drop for Arena {
    fn drop(&mut self) {
        for b in self.blocks.get_mut().drain(..) {
            // SAFETY: each block came from `std::alloc::alloc` with exactly
            // this layout, and is freed once. Nothing borrows the arena
            // while it is dropped.
            unsafe { std::alloc::dealloc(b.ptr.as_ptr(), block_layout(b.size)) };
        }
    }
}

impl fmt::Debug for Arena {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Arena")
            .field("used", &self.used())
            .field("capacity", &self.capacity())
            .field("high_water", &self.high_water())
            .field("blocks_added", &self.blocks_added())
            .finish()
    }
}

// SAFETY (the `Allocator` contract):
// - Memory handed out stays valid until it is deallocated or the arena is
//   reset or dropped, and both of those need the arena itself, not `&Arena`:
//   impossible while any `Vec<T, &Arena>` (which holds a `&Arena`) lives.
// - Each call hands out fresh bytes; `deallocate` and `shrink` only give
//   bytes back when they are the newest in the current block, so nothing
//   handed out is ever handed out twice while still in use.
// - Copies of a `&Arena` are the same arena, so memory from one copy can
//   be passed to another, as the trait requires.
unsafe impl Allocator for &Arena {
    #[inline]
    fn allocate(&self, layout: Layout) -> Result<NonNull<[u8]>, AllocError> {
        Ok(NonNull::slice_from_raw_parts(
            self.bump(layout),
            layout.size(),
        ))
    }

    #[inline]
    unsafe fn deallocate(&self, ptr: NonNull<u8>, layout: Layout) {
        // The newest allocation is given back (a scratch `Vec` dropped
        // straight away costs nothing); anything else waits for the reset.
        if layout.size() > 0
            && let Some(start) = self.is_last(ptr, layout.size())
        {
            self.offset.set(start);
        }
    }

    unsafe fn grow(
        &self,
        ptr: NonNull<u8>,
        old: Layout,
        new: Layout,
    ) -> Result<NonNull<[u8]>, AllocError> {
        // In place, when it is the newest allocation and there is room.
        if old.size() > 0
            && ptr.as_ptr().addr().is_multiple_of(new.align())
            && let Some(start) = self.is_last(ptr, old.size())
            && start + new.size() <= self.size.get()
        {
            self.offset.set(start + new.size());
            return Ok(NonNull::slice_from_raw_parts(ptr, new.size()));
        }
        let fresh = self.bump(new);
        // SAFETY: the caller guarantees `ptr` holds `old.size()` bytes we
        // handed out; `fresh` is new room of `new.size() >= old.size()`
        // bytes, so the two don't overlap.
        unsafe { std::ptr::copy_nonoverlapping(ptr.as_ptr(), fresh.as_ptr(), old.size()) };
        Ok(NonNull::slice_from_raw_parts(fresh, new.size()))
    }

    unsafe fn shrink(
        &self,
        ptr: NonNull<u8>,
        old: Layout,
        new: Layout,
    ) -> Result<NonNull<[u8]>, AllocError> {
        if ptr.as_ptr().addr().is_multiple_of(new.align()) {
            if let Some(start) = self.is_last(ptr, old.size()) {
                self.offset.set(start + new.size());
            }
            return Ok(NonNull::slice_from_raw_parts(ptr, new.size()));
        }
        let fresh = self.bump(new);
        // SAFETY: `new.size() <= old.size()` bytes of ours, into new room.
        unsafe { std::ptr::copy_nonoverlapping(ptr.as_ptr(), fresh.as_ptr(), new.size()) };
        Ok(NonNull::slice_from_raw_parts(fresh, new.size()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::thread_stats;
    use kiln_math::Rng;

    #[test]
    fn values_and_slices_are_aligned_and_kept() {
        let arena = Arena::new(4096);
        let a = arena.alloc(1u8);
        let b = arena.alloc(2u64);
        let c = arena.alloc_slice_copy(&[3u16, 4, 5]);
        let d = arena.alloc([7u128; 2]);
        assert_eq!((std::ptr::from_mut(b).addr()) % 8, 0);
        assert_eq!((std::ptr::from_mut(d).addr()) % 16, 0);
        assert_eq!((*a, *b, &*c, d[1]), (1, 2, &[3, 4, 5][..], 7));
        *a = 9;
        c[0] = 10;
        assert_eq!((*a, c[0], *b), (9, 10, 2), "writes don't overlap");
        let s = arena.alloc_str("monster 12");
        assert_eq!(s, "monster 12");
        let z = arena.alloc(());
        assert_eq!(*z, ());
        assert_eq!(arena.alloc_slice_fill(4, 1.5f32), &[1.5; 4]);
    }

    #[test]
    fn reset_frees_everything_and_records_the_high_water() {
        let mut arena = Arena::new(1024);
        for _ in 0..3 {
            let _ = arena.alloc_slice_fill(100, 0u32);
            assert_eq!(arena.used(), 400);
            arena.reset();
            assert_eq!(arena.used(), 0);
        }
        assert_eq!(arena.high_water(), 400);
        assert_eq!(arena.blocks_added(), 0);
    }

    /// No heap allocation once made, until it is full; then one block, kept.
    #[test]
    fn overflow_adds_one_block_and_keeps_it() {
        let mut arena = Arena::new(1024);
        let before = thread_stats();
        let _ = arena.alloc_slice_fill(200, 0u32); // 800 bytes
        assert_eq!(thread_stats().since(before).allocs, 0);
        let _ = arena.alloc_slice_fill(200, 0u32); // doesn't fit: a new block
        assert_eq!(thread_stats().since(before).allocs, 1);
        assert_eq!(arena.blocks_added(), 1);
        assert_eq!(arena.used(), 1600);
        arena.reset();
        // The same frame again fits in the blocks it has.
        let before = thread_stats();
        let a = arena.alloc_slice_fill(200, 1u32);
        let b = arena.alloc_slice_fill(200, 2u32);
        assert_eq!((a[199], b[0]), (1, 2));
        assert_eq!(thread_stats().since(before).allocs, 0);
        assert_eq!(arena.blocks_added(), 1);
        // Bigger than any block: a block that size.
        let big = arena.alloc_slice_fill(10_000, 3u8);
        assert_eq!(big.len(), 10_000);
        assert_eq!(arena.blocks_added(), 2);
        assert!(arena.capacity() >= 1024 + 1024 + 10_000);
    }

    #[test]
    fn a_vec_grows_in_place_while_it_is_the_newest() {
        let arena = Arena::new(64 * 1024);
        let before = thread_stats();
        let mut v = arena.vec::<u32>();
        for i in 0..1000 {
            v.push(i);
        }
        // In place: the arena holds exactly the final capacity.
        assert_eq!(arena.used(), v.capacity() * 4);
        let first = v.as_ptr();
        v.extend(0..1000);
        assert_eq!(v.as_ptr(), first, "grew in place");
        // Something else allocated after it: growing copies.
        let other = arena.alloc(5u64);
        let room = u32::try_from(v.capacity()).unwrap();
        v.extend(0..room);
        assert_ne!(v.as_ptr(), first);
        assert_eq!(*other, 5);
        assert!(v[..1000].iter().copied().eq(0..1000));
        assert_eq!(thread_stats().since(before).allocs, 0, "never the heap");
    }

    #[test]
    fn dropping_the_newest_vec_gives_its_room_back() {
        let arena = Arena::new(4096);
        let _keep = arena.alloc(1u64); // 8 bytes: no padding before the u64s
        let used = arena.used();
        {
            let mut v = arena.vec_with_capacity::<u64>(100);
            v.push(1);
        }
        assert_eq!(arena.used(), used);
        let mut v = arena.vec_with_capacity::<u64>(100);
        v.extend(0..10);
        v.shrink_to_fit();
        assert_eq!(arena.used(), 8 + 10 * 8, "shrunk in place");
    }

    #[test]
    fn a_vec_drops_its_elements() {
        use std::rc::Rc;
        let arena = Arena::new(4096);
        let counted = Rc::new(());
        {
            let mut v = arena.vec();
            v.push(Rc::clone(&counted));
            v.push(Rc::clone(&counted));
            assert_eq!(Rc::strong_count(&counted), 3);
        }
        assert_eq!(Rc::strong_count(&counted), 1);
    }

    /// Random sizes, alignments and resets: every allocation stays where it
    /// was put, aligned, and never overlaps another.
    #[test]
    fn random_allocations_never_overlap() {
        let mut rng = Rng::new(0xA7E4A);
        let mut arena = Arena::new(2048);
        let mut live: Vec<(NonNull<u8>, usize, u8)> = Vec::new();
        for round in 0..50 {
            live.clear();
            for _ in 0..rng.below(200) {
                let align = 1 << rng.below(7);
                let size = rng.below(300) as usize;
                let layout = Layout::from_size_align(size, align).unwrap();
                let p = (&arena).allocate(layout).unwrap().cast::<u8>();
                assert_eq!(p.as_ptr().addr() % align, 0);
                let tag = rng.below(256) as u8;
                // SAFETY: `size` bytes were just handed out to us.
                unsafe { p.as_ptr().write_bytes(tag, size) };
                live.push((p, size, tag));
            }
            // A later allocation that overlapped an earlier one would have
            // overwritten its bytes.
            for &(p, size, tag) in &live {
                // SAFETY: still handed out (no reset since), `size` bytes.
                let bytes = unsafe { std::slice::from_raw_parts(p.as_ptr(), size) };
                assert!(bytes.iter().all(|&b| b == tag), "round {round}: overlap");
            }
            arena.reset();
        }
    }
}
