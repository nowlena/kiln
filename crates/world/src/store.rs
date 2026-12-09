//! [`Store`]: one kind of thing, packed, reached by handle.

use kiln_core::Handle;
use kiln_replay::StateHasher;

/// Every thing of one kind (ships, bullets, monsters), packed in one
/// `Vec` with no holes, each reached by a [`Handle`] that stays valid
/// while the thing lives (D109).
///
/// Like a database table with a stable row id: the rows move (removing
/// one moves the last row into its place), the ids don't. A handle to a
/// removed thing reaches nothing, never the thing that took its place.
///
/// - **Loops run over a plain slice**: [`as_slice`](Store::as_slice) and
///   [`as_mut_slice`](Store::as_mut_slice) give the live things in one
///   piece, ready for `ctx.jobs.for_each_chunk(store.as_mut_slice(), ..)`.
/// - **The order is deterministic**: the same adds and removes give the
///   same order on every machine and any number of threads (D69). No
///   hashing, no addresses.
/// - **`T: Copy`**: no heap inside a stored thing, so a snapshot is one
///   copy of memory (D113) and nothing a tick does to a store allocates,
///   once room is reserved ([`with_capacity`](Store::with_capacity)).
///   Growing past the room allocates, and is counted
///   ([`grew`](Store::grew)).
/// - **Optional state goes in a store of its own**, naming its owner by
///   handle, not an `Option` field in every thing (D109, D110): a loop
///   then visits only the things that have it.
///
/// ```
/// use kiln_world::Store;
///
/// #[derive(Clone, Copy)]
/// struct Bullet { x: f32, vx: f32 }
///
/// let mut bullets = Store::with_capacity(1024);
/// let a = bullets.add(Bullet { x: 0.0, vx: 5.0 });
/// let b = bullets.add(Bullet { x: 1.0, vx: -5.0 });
///
/// for bullet in bullets.as_mut_slice() {
///     bullet.x += bullet.vx / 60.0;
/// }
/// bullets.remove(a);
/// assert!(bullets.get(a).is_none()); // stale: reaches nothing
/// assert_eq!(bullets.get(b).unwrap().vx, -5.0);
///
/// // Remove whatever left the screen.
/// bullets.retain(|_, b| b.x.abs() < 10.0);
/// ```
#[derive(Debug)]
pub struct Store<T> {
    /// The things, packed.
    items: Vec<T>,
    /// `items[i]`'s handle.
    handles: Vec<Handle<T>>,
    /// By handle slot: where the thing is in `items`.
    index: Index,
    /// Times `add` grew `items` past its room.
    grew: u32,
}

impl<T: Copy> Clone for Store<T> {
    fn clone(&self) -> Store<T> {
        Store {
            items: self.items.clone(),
            handles: self.handles.clone(),
            index: self.index.clone(),
            grew: self.grew,
        }
    }

    /// Copies `source` into this store's memory: no allocation once this
    /// store has held as many things before. A snapshot is this (D113).
    fn clone_from(&mut self, source: &Store<T>) {
        self.items.clone_from(&source.items);
        self.handles.clone_from(&source.handles);
        self.index.clone_from(&source.index);
        self.grew = source.grew;
    }
}

impl<T: Copy> Default for Store<T> {
    fn default() -> Store<T> {
        Store::new()
    }
}

impl<T: Copy> Store<T> {
    /// An empty store. Allocates as it grows: games use
    /// [`with_capacity`](Store::with_capacity).
    #[must_use]
    pub const fn new() -> Store<T> {
        Store {
            items: Vec::new(),
            handles: Vec::new(),
            index: Index::new(),
            grew: 0,
        }
    }

    /// An empty store with room for `n` things before it allocates.
    #[must_use]
    pub fn with_capacity(n: usize) -> Store<T> {
        Store {
            items: Vec::with_capacity(n),
            handles: Vec::with_capacity(n),
            index: Index::with_capacity(n),
            grew: 0,
        }
    }

    /// How many things there are.
    #[must_use]
    #[inline]
    pub fn len(&self) -> usize {
        self.items.len()
    }

    /// Whether there are none.
    #[must_use]
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    /// How many things fit before the store allocates again.
    #[must_use]
    pub fn capacity(&self) -> usize {
        self.items.capacity()
    }

    /// How many times [`add`](Store::add) has had to grow the store past
    /// its room: 0 in a game that reserved enough. Each time allocated.
    #[must_use]
    pub fn grew(&self) -> u32 {
        self.grew
    }

    /// Makes room for `n` more things.
    pub fn reserve(&mut self, n: usize) {
        self.items.reserve(n);
        self.handles.reserve(n);
        self.index.reserve(n);
    }

    /// Adds a thing at the end and returns its handle. Allocates only if
    /// the store is full (counted by [`grew`](Store::grew)).
    ///
    /// A thing added during a loop over [`as_slice`](Store::as_slice)
    /// isn't in that slice: it is in the store at once, its handle valid.
    pub fn add(&mut self, thing: T) -> Handle<T> {
        if self.items.len() == self.items.capacity() {
            self.grew += 1;
        }
        let at = u32::try_from(self.items.len()).expect("a store holds fewer than 2^32 things");
        let h = self.index.insert(at);
        self.items.push(thing);
        self.handles.push(h);
        h
    }

    /// Removes a thing and returns it, or `None` if the handle is stale.
    /// The last thing moves into its place (its handle still reaches it).
    pub fn remove(&mut self, handle: Handle<T>) -> Option<T> {
        let at = self.index.remove(handle)? as usize;
        Some(self.take(at))
    }

    /// Removes the thing at position `at`, whose handle was already freed.
    fn take(&mut self, at: usize) -> T {
        let thing = self.items.swap_remove(at);
        self.handles.swap_remove(at);
        if let Some(&moved) = self.handles.get(at) {
            #[allow(clippy::cast_possible_truncation, reason = "below len, a u32")]
            self.index.set(moved, at as u32);
        }
        thing
    }

    /// Removes the thing at position `i` (in [`as_slice`](Store::as_slice))
    /// and returns it. The last thing moves into position `i`.
    ///
    /// # Panics
    /// If `i` is past the end.
    pub fn remove_at(&mut self, i: usize) -> T {
        let h = self.handles[i];
        self.index.remove(h);
        self.take(i)
    }

    /// Keeps only the things `keep` says yes to, in one pass. Removing
    /// moves the last thing into the hole, as [`remove`](Store::remove)
    /// does, so the order stays deterministic. The usual way to remove
    /// things a tick marked (in a job, say) as dead.
    pub fn retain(&mut self, mut keep: impl FnMut(Handle<T>, &mut T) -> bool) {
        let mut i = 0;
        while i < self.items.len() {
            if keep(self.handles[i], &mut self.items[i]) {
                i += 1;
            } else {
                // The thing swapped in is looked at next, at `i`.
                self.remove_at(i);
            }
        }
    }

    /// Back to as new, handle generations included: the same adds after
    /// a reset give the same handles as after the first, which a game's
    /// `Game::reset`-style restart needs for replays (D57). Old handles
    /// may then name new things, so call it only when nothing keeps one.
    /// Use [`clear`](Store::clear) otherwise. Keeps the room.
    pub fn reset(&mut self) {
        self.items.clear();
        self.handles.clear();
        self.index.slots.clear();
        self.index.free = NONE;
    }

    /// Removes everything. Every handle is stale afterwards; the room
    /// stays.
    pub fn clear(&mut self) {
        for &h in &self.handles {
            self.index.remove(h);
        }
        self.items.clear();
        self.handles.clear();
    }

    /// The thing, or `None` if the handle is stale.
    #[must_use]
    #[inline]
    pub fn get(&self, handle: Handle<T>) -> Option<&T> {
        let at = self.index.get(handle)?;
        self.items.get(at as usize)
    }

    /// The thing, to change, or `None` if the handle is stale.
    #[must_use]
    #[inline]
    pub fn get_mut(&mut self, handle: Handle<T>) -> Option<&mut T> {
        let at = self.index.get(handle)?;
        self.items.get_mut(at as usize)
    }

    /// Whether the handle reaches a thing.
    #[must_use]
    #[inline]
    pub fn contains(&self, handle: Handle<T>) -> bool {
        self.index.get(handle).is_some()
    }

    /// Where the thing is in [`as_slice`](Store::as_slice), or `None` if
    /// the handle is stale. Valid until the next add or remove: arrays the
    /// game keeps beside the store for one tick (an effect's
    /// accumulators, D110) are indexed by it.
    #[must_use]
    #[inline]
    pub fn index_of(&self, handle: Handle<T>) -> Option<usize> {
        self.index.get(handle).map(|at| at as usize)
    }

    /// The handle of the thing at position `i`.
    ///
    /// # Panics
    /// If `i` is past the end.
    #[must_use]
    #[inline]
    pub fn handle_at(&self, i: usize) -> Handle<T> {
        self.handles[i]
    }

    /// Every thing, packed, in the store's order.
    #[must_use]
    #[inline]
    pub fn as_slice(&self) -> &[T] {
        &self.items
    }

    /// Every thing, packed, to change in place: hand it to
    /// `ctx.jobs.for_each_chunk(..)` to spread the work over every core.
    #[must_use]
    #[inline]
    pub fn as_mut_slice(&mut self) -> &mut [T] {
        &mut self.items
    }

    /// Each thing's handle, in the same order as
    /// [`as_slice`](Store::as_slice).
    #[must_use]
    #[inline]
    pub fn handles(&self) -> &[Handle<T>] {
        &self.handles
    }

    /// Each thing with its handle.
    pub fn iter(&self) -> impl ExactSizeIterator<Item = (Handle<T>, &T)> {
        self.handles.iter().copied().zip(&self.items)
    }

    /// Each thing with its handle, to change.
    pub fn iter_mut(&mut self) -> impl ExactSizeIterator<Item = (Handle<T>, &mut T)> {
        self.handles.iter().copied().zip(&mut self.items)
    }

    /// Adds the whole store to a state hash (D59, D113): the things as
    /// one slice of 4-byte words (as floats: `-0.0` and every NaN hash as
    /// one value, D61), then their handles. For a store of plain data
    /// (`bytemuck::Pod`); otherwise [`hash_fields`](Store::hash_fields).
    pub fn hash_into(&self, h: &mut StateHasher)
    where
        T: bytemuck::Pod,
    {
        hash_pod(h, &self.items);
        self.hash_handles(h);
    }

    /// Adds the whole store to a state hash, each thing as the floats
    /// `fields` picks (everything that changes), then the handles. The
    /// floats are staged and written in bulk: the same speed as
    /// [`hash_into`](Store::hash_into).
    pub fn hash_fields<const N: usize>(
        &self,
        h: &mut StateHasher,
        fields: impl Fn(&T) -> [f32; N],
    ) {
        hash_fields(h, &self.items, fields);
        self.hash_handles(h);
    }

    fn hash_handles(&self, h: &mut StateHasher) {
        h.write_usize(self.items.len());
        for handle in &self.handles {
            h.write_u64(handle.to_bits());
        }
    }
}

/// "No slot": the end of the free list.
const NONE: u32 = u32::MAX;

/// A handle slot: the generation its live handle has (or the next one
/// will have, if free; 0 once retired), and where the thing is (or, if
/// free, the next free slot).
#[derive(Clone, Copy, Debug)]
struct Slot {
    generation: u32,
    at: u32,
}

/// Handle slot → position in the store: a leaner [`kiln_core::Pool<u32>`]
/// (8-byte slots, a lookup is one compare). Removing bumps the slot's
/// generation, so an old handle stops matching at once; a slot whose
/// generation would wrap is retired (D79).
#[derive(Debug, Default)]
struct Index {
    slots: Vec<Slot>,
    /// The most recently freed slot, or [`NONE`].
    free: u32,
}

impl Clone for Index {
    fn clone(&self) -> Index {
        Index {
            slots: self.slots.clone(),
            free: self.free,
        }
    }

    fn clone_from(&mut self, source: &Index) {
        self.slots.clone_from(&source.slots);
        self.free = source.free;
    }
}

impl Index {
    const fn new() -> Index {
        Index {
            slots: Vec::new(),
            free: NONE,
        }
    }

    fn with_capacity(n: usize) -> Index {
        Index {
            slots: Vec::with_capacity(n),
            free: NONE,
        }
    }

    fn reserve(&mut self, n: usize) {
        self.slots.reserve(n);
    }

    fn insert<T>(&mut self, at: u32) -> Handle<T> {
        let index = if self.free == NONE {
            let index = u32::try_from(self.slots.len())
                .ok()
                .filter(|&i| i != NONE)
                .expect("a store holds fewer than u32::MAX slots");
            self.slots.push(Slot { generation: 1, at });
            index
        } else {
            let index = self.free;
            let slot = &mut self.slots[index as usize];
            self.free = slot.at;
            slot.at = at;
            index
        };
        let generation = self.slots[index as usize].generation;
        Handle::from_bits((u64::from(generation) << 32) | u64::from(index))
            .expect("a live slot's generation isn't 0")
    }

    #[inline]
    fn get<T>(&self, h: Handle<T>) -> Option<u32> {
        let slot = self.slots.get(h.index() as usize)?;
        (slot.generation == h.generation()).then_some(slot.at)
    }

    #[inline]
    fn set<T>(&mut self, h: Handle<T>, at: u32) {
        self.slots[h.index() as usize].at = at;
    }

    fn remove<T>(&mut self, h: Handle<T>) -> Option<u32> {
        let slot = self.slots.get_mut(h.index() as usize)?;
        if slot.generation != h.generation() {
            return None;
        }
        let at = slot.at;
        match slot.generation.checked_add(1) {
            Some(g) => {
                slot.generation = g;
                slot.at = self.free;
                self.free = h.index();
            }
            // Retired: no handle has generation 0.
            None => slot.generation = 0,
        }
        Some(at)
    }
}

/// Hashes plain-data things as 4-byte words, as floats (D113): one bulk
/// write. Things whose size isn't a multiple of 4 are hashed as bytes.
/// For a chunk of a store hashed in a job (D92).
pub fn hash_pod<T: bytemuck::Pod>(h: &mut StateHasher, things: &[T]) {
    match bytemuck::try_cast_slice::<T, f32>(things) {
        Ok(words) => h.write_f32s(words),
        Err(_) => h.write_bytes(bytemuck::cast_slice(things)),
    }
}

/// Hashes each thing as the floats `fields` picks, staged in a buffer
/// and written in bulk (1.4× faster than a write per thing, D90). For a
/// chunk of a store hashed in a job (D92).
pub fn hash_fields<T, const N: usize>(
    h: &mut StateHasher,
    things: &[T],
    fields: impl Fn(&T) -> [f32; N],
) {
    const STAGE: usize = 512;
    let per = (STAGE / N.max(1)).max(1);
    let mut stage = [0.0f32; STAGE];
    if N > STAGE {
        for t in things {
            h.write_f32s(&fields(t));
        }
        return;
    }
    for group in things.chunks(per) {
        for (i, t) in group.iter().enumerate() {
            stage[i * N..(i + 1) * N].copy_from_slice(&fields(t));
        }
        h.write_f32s(&stage[..group.len() * N]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn add_get_remove() {
        let mut s = Store::with_capacity(4);
        let a = s.add(1u32);
        let b = s.add(2);
        let c = s.add(3);
        assert_eq!(s.as_slice(), [1, 2, 3]);
        assert_eq!(s.remove(a), Some(1));
        // The last moved into the hole; its handle follows it.
        assert_eq!(s.as_slice(), [3, 2]);
        assert_eq!(s.get(c), Some(&3));
        assert_eq!(s.index_of(c), Some(0));
        assert_eq!(s.handle_at(0), c);
        assert_eq!(s.get(a), None);
        assert_eq!(s.remove(a), None);
        *s.get_mut(b).unwrap() = 20;
        assert_eq!(s.as_slice(), [3, 20]);
        let d = s.add(4);
        assert_eq!(d.index(), a.index(), "the slot is reused");
        assert_ne!(d, a);
        assert_eq!(s.get(a), None);
        assert_eq!(s.grew(), 0);
    }

    #[test]
    fn retain_removes_in_one_pass() {
        let mut s = Store::new();
        let hs: Vec<_> = (0..10u32).map(|i| s.add(i)).collect();
        s.retain(|_, v| !v.is_multiple_of(3));
        let mut left: Vec<u32> = s.as_slice().to_vec();
        left.sort_unstable();
        assert_eq!(left, [1, 2, 4, 5, 7, 8]);
        for (i, h) in hs.iter().enumerate() {
            #[allow(clippy::cast_possible_truncation, reason = "small")]
            let i = i as u32;
            assert_eq!(s.get(*h).copied(), (!i.is_multiple_of(3)).then_some(i));
        }
    }

    #[test]
    fn clear_makes_every_handle_stale() {
        let mut s = Store::new();
        let a = s.add(1u8);
        s.clear();
        assert!(s.is_empty() && s.get(a).is_none());
        let b = s.add(2);
        assert!(s.get(a).is_none() && s.get(b) == Some(&2));
    }

    #[test]
    fn growing_is_counted() {
        let mut s = Store::with_capacity(2);
        s.add(1u8);
        s.add(2);
        assert_eq!(s.grew(), 0);
        s.add(3);
        assert_eq!(s.grew(), 1);
    }

    #[test]
    fn clone_from_copies_handles_too() {
        let mut s = Store::new();
        let a = s.add(1u32);
        let b = s.add(2);
        let mut snap = Store::new();
        snap.clone_from(&s);
        s.remove(a);
        s.add(9);
        *s.get_mut(b).unwrap() = 7;
        s.clone_from(&snap);
        assert_eq!(s.get(a), Some(&1));
        assert_eq!(s.get(b), Some(&2));
        assert_eq!(s.as_slice(), [1, 2]);
    }

    #[test]
    fn hashing_sees_values_and_handles() {
        let hash = |s: &Store<[f32; 2]>| {
            let mut h = StateHasher::new();
            s.hash_into(&mut h);
            h.finish()
        };
        let fields = |s: &Store<[f32; 2]>| {
            let mut h = StateHasher::new();
            s.hash_fields(&mut h, |v| *v);
            h.finish()
        };
        let mut s = Store::new();
        let a = s.add([1.0, 2.0]);
        s.add([3.0, 4.0]);
        let first = hash(&s);
        assert_eq!(first, fields(&s), "the same words either way");
        *s.get_mut(a).unwrap() = [1.0, 2.5];
        assert_ne!(hash(&s), first);
        // Same values, other handles: differs.
        let mut t = Store::new();
        let x = t.add([0.0, 0.0]);
        t.remove(x);
        t.add([1.0, 2.0]);
        t.add([3.0, 4.0]);
        assert_eq!(t.as_slice(), [[1.0, 2.0], [3.0, 4.0]]);
        assert_ne!(hash(&t), first);
        // -0.0 and 0.0 hash alike (D61).
        let mut z = Store::new();
        z.add([0.0f32, 1.0]);
        let mut n = Store::new();
        n.add([-0.0f32, 1.0]);
        assert_eq!(hash(&z), hash(&n));
    }

    #[test]
    fn reserve_makes_room_for_new_slots() {
        let mut s: Store<u64> = Store::new();
        s.reserve(100);
        assert!(s.capacity() >= 100);
        for i in 0..100 {
            s.add(i);
        }
        assert_eq!(s.grew(), 0);
    }

    /// `reset` gives the same handles again; `clear` never does.
    #[test]
    fn reset_starts_handles_over() {
        let mut s: Store<u32> = Store::with_capacity(4);
        let first: Vec<_> = (0..3).map(|i| s.add(i)).collect();
        s.remove(first[1]);
        s.clear();
        let cleared: Vec<_> = (0..3).map(|i| s.add(i)).collect();
        assert!(cleared.iter().all(|h| !first.contains(h)));
        s.reset();
        let again: Vec<_> = (0..3).map(|i| s.add(i)).collect();
        assert_eq!(again, first);
        assert_eq!(s.capacity(), 4, "the room stays");
    }
}
