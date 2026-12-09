//! [`Pool`]: values in numbered slots, reached by [`Handle`].

use crate::Handle;
use std::num::NonZeroU32;

/// "No slot": the end of the free list.
const NONE: u32 = u32::MAX;

const ONE: NonZeroU32 = NonZeroU32::MIN;

/// What a slot holds.
#[derive(Clone, Debug)]
enum State<T> {
    /// A value. Handles with the slot's generation reach it.
    Full(T),
    /// Nothing; `next` is the next free slot (or [`NONE`]).
    Free { next: u32 },
    /// Nothing, for good: its generations are used up (D79).
    Retired,
}

#[derive(Clone, Debug)]
struct Slot<T> {
    /// Full: the generation of the value's handle. Free: the generation
    /// the next value put here will get.
    generation: NonZeroU32,
    state: State<T>,
}

/// A store of `T`s reached by [`Handle<T>`]: a `Vec` of slots, with the
/// empty ones reused before the `Vec` grows.
///
/// Removing a value bumps its slot's generation, so every handle to the
/// old value stops matching, even after the slot holds something new. A
/// slot that has run through all 4 billion generations is retired instead
/// of wrapping round, so a stale handle can never match again (D79).
///
/// See the [crate docs](crate) for an example.
#[derive(Debug)]
pub struct Pool<T> {
    slots: Vec<Slot<T>>,
    /// The most recently freed slot, or [`NONE`].
    free: u32,
    len: u32,
}

impl<T: Clone> Clone for Pool<T> {
    fn clone(&self) -> Pool<T> {
        Pool {
            slots: self.slots.clone(),
            free: self.free,
            len: self.len,
        }
    }

    /// Copies `source` into this pool's memory: no allocation when it
    /// already has as many slots. Snapshots rely on it (D113).
    fn clone_from(&mut self, source: &Pool<T>) {
        self.slots.clone_from(&source.slots);
        self.free = source.free;
        self.len = source.len;
    }
}

impl<T> Default for Pool<T> {
    fn default() -> Pool<T> {
        Pool::new()
    }
}

impl<T> Pool<T> {
    /// An empty pool. Allocates nothing yet.
    #[must_use]
    pub const fn new() -> Pool<T> {
        Pool {
            slots: Vec::new(),
            free: NONE,
            len: 0,
        }
    }

    /// An empty pool with room for `n` values before it allocates again.
    #[must_use]
    pub fn with_capacity(n: usize) -> Pool<T> {
        Pool {
            slots: Vec::with_capacity(n),
            free: NONE,
            len: 0,
        }
    }

    /// How many values are stored.
    #[must_use]
    #[inline]
    pub fn len(&self) -> usize {
        self.len as usize
    }

    /// Whether nothing is stored.
    #[must_use]
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// How many slots exist, full or empty: every live handle's
    /// [`index`](Handle::index) is below this. It never shrinks. Arrays
    /// kept beside the pool (one entry per slot) are this long.
    #[must_use]
    #[inline]
    pub fn slots(&self) -> usize {
        self.slots.len()
    }

    /// How many slots fit before the pool allocates again.
    #[must_use]
    pub fn capacity(&self) -> usize {
        self.slots.capacity()
    }

    /// Makes room for `n` more values: the free slots are reused first,
    /// so only the rest need new ones.
    pub fn reserve(&mut self, n: usize) {
        let free = self.slots.len() - self.len as usize;
        self.slots.reserve(n.saturating_sub(free));
    }

    /// Stores `value` and returns its handle. Reuses the most recently
    /// freed slot if there is one; otherwise adds a slot at the end, which
    /// allocates only if the pool is at capacity.
    ///
    /// # Panics
    /// If the pool already has `u32::MAX` slots.
    pub fn insert(&mut self, value: T) -> Handle<T> {
        if self.free == NONE {
            return self.insert_at_end(value);
        }
        self.len += 1;
        {
            let index = self.free;
            let slot = &mut self.slots[index as usize];
            let State::Free { next } = slot.state else {
                unreachable!("the free list only links free slots")
            };
            self.free = next;
            slot.state = State::Full(value);
            Handle::new(index, slot.generation)
        }
    }

    /// Stores `value` in a brand-new slot at the end, even if earlier
    /// slots are free: values added one after another this way sit in
    /// consecutive slots, which a store that uploads or processes runs of
    /// slots relies on (D84). Allocates only if the pool is at capacity.
    ///
    /// # Panics
    /// If the pool already has `u32::MAX` slots.
    pub fn insert_at_end(&mut self, value: T) -> Handle<T> {
        let index = u32::try_from(self.slots.len())
            .ok()
            .filter(|&i| i != NONE)
            .expect("a pool holds fewer than u32::MAX slots");
        self.len += 1;
        self.slots.push(Slot {
            generation: ONE,
            state: State::Full(value),
        });
        Handle::new(index, ONE)
    }

    /// Takes the value out, or returns `None` if the handle is stale
    /// (already removed). Every copy of the handle is stale afterwards.
    /// Never allocates.
    pub fn remove(&mut self, handle: Handle<T>) -> Option<T> {
        let index = handle.index();
        let slot = self.slots.get_mut(index as usize)?;
        if slot.generation.get() != handle.generation() || !matches!(slot.state, State::Full(_)) {
            return None;
        }
        // The last generation: leave the slot empty for good rather than
        // let a later value share a generation with an old handle.
        let next_state = match slot.generation.checked_add(1) {
            Some(g) => {
                slot.generation = g;
                let next = self.free;
                self.free = index;
                State::Free { next }
            }
            None => State::Retired,
        };
        self.len -= 1;
        match std::mem::replace(&mut slot.state, next_state) {
            State::Full(value) => Some(value),
            State::Free { .. } | State::Retired => unreachable!("checked above"),
        }
    }

    /// The value, or `None` if the handle is stale.
    #[must_use]
    #[inline]
    pub fn get(&self, handle: Handle<T>) -> Option<&T> {
        match self.slots.get(handle.index() as usize) {
            Some(Slot {
                generation,
                state: State::Full(value),
            }) if generation.get() == handle.generation() => Some(value),
            _ => None,
        }
    }

    /// The value, to change it, or `None` if the handle is stale.
    #[must_use]
    #[inline]
    pub fn get_mut(&mut self, handle: Handle<T>) -> Option<&mut T> {
        match self.slots.get_mut(handle.index() as usize) {
            Some(Slot {
                generation,
                state: State::Full(value),
            }) if generation.get() == handle.generation() => Some(value),
            _ => None,
        }
    }

    /// Whether the handle still names a value.
    #[must_use]
    #[inline]
    pub fn contains(&self, handle: Handle<T>) -> bool {
        self.get(handle).is_some()
    }

    /// The handle of whatever is in slot `index` now, if anything: for
    /// code that walks slot numbers (GPU-side tables are indexed by them).
    #[must_use]
    pub fn handle_at(&self, index: u32) -> Option<Handle<T>> {
        match self.slots.get(index as usize) {
            Some(Slot {
                generation,
                state: State::Full(_),
            }) => Some(Handle::new(index, *generation)),
            _ => None,
        }
    }

    /// Back to as new, handle generations included: the same adds after
    /// a reset give the same handles as after the first, which a game's
    /// `Game::reset`-style restart needs for replays (D57). Old handles
    /// may then name new things, so call it only when nothing keeps one.
    /// Use [`clear`](Pool::clear) otherwise. Keeps the room.
    pub fn reset(&mut self) {
        self.slots.clear();
        self.free = NONE;
        self.len = 0;
    }

    /// Removes every value. Every handle is stale afterwards; the slots
    /// are kept for reuse, lowest first.
    pub fn clear(&mut self) {
        self.free = NONE;
        self.len = 0;
        for (index, slot) in self.slots.iter_mut().enumerate().rev() {
            let was_full = matches!(slot.state, State::Full(_));
            if matches!(slot.state, State::Retired) {
                continue;
            }
            if was_full {
                match slot.generation.checked_add(1) {
                    Some(g) => slot.generation = g,
                    None => {
                        slot.state = State::Retired;
                        continue;
                    }
                }
            }
            #[allow(
                clippy::cast_possible_truncation,
                reason = "insert keeps it below u32::MAX"
            )]
            let index = index as u32;
            slot.state = State::Free { next: self.free };
            self.free = index;
        }
    }

    /// Every value with its handle, in slot order (the same order on every
    /// machine, whatever was removed and reused).
    pub fn iter(&self) -> impl Iterator<Item = (Handle<T>, &T)> {
        self.slots.iter().enumerate().filter_map(|(i, slot)| {
            #[allow(
                clippy::cast_possible_truncation,
                reason = "insert keeps it below u32::MAX"
            )]
            match &slot.state {
                State::Full(value) => Some((Handle::new(i as u32, slot.generation), value)),
                State::Free { .. } | State::Retired => None,
            }
        })
    }

    /// Every value, to change it, with its handle, in slot order.
    pub fn iter_mut(&mut self) -> impl Iterator<Item = (Handle<T>, &mut T)> {
        self.slots.iter_mut().enumerate().filter_map(|(i, slot)| {
            #[allow(
                clippy::cast_possible_truncation,
                reason = "insert keeps it below u32::MAX"
            )]
            match &mut slot.state {
                State::Full(value) => Some((Handle::new(i as u32, slot.generation), value)),
                State::Free { .. } | State::Retired => None,
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn insert_get_remove() {
        let mut p = Pool::new();
        assert!(p.is_empty());
        let a = p.insert(10);
        let b = p.insert(20);
        assert_eq!((a.index(), a.generation()), (0, 1));
        assert_eq!((b.index(), b.generation()), (1, 1));
        assert_eq!(p.len(), 2);
        *p.get_mut(a).unwrap() += 1;
        assert_eq!(p.get(a), Some(&11));
        assert_eq!(p.remove(a), Some(11));
        assert_eq!(p.remove(a), None, "removing twice does nothing");
        assert!(!p.contains(a));
        assert_eq!(p.get_mut(a), None);
        assert_eq!(p.len(), 1);
        assert_eq!(p.get(b), Some(&20));
    }

    #[test]
    fn a_reused_slot_gets_a_new_generation() {
        let mut p = Pool::new();
        let a = p.insert('a');
        p.remove(a);
        let b = p.insert('b');
        assert_eq!(b.index(), a.index());
        assert_eq!(b.generation(), 2);
        assert_eq!(p.get(a), None);
        assert_eq!(p.get(b), Some(&'b'));
        assert_eq!(p.slots(), 1, "no new slot was made");
    }

    #[test]
    fn the_most_recently_freed_slot_is_reused_first() {
        let mut p = Pool::new();
        let h: Vec<_> = (0..4).map(|i| p.insert(i)).collect();
        p.remove(h[1]);
        p.remove(h[3]);
        assert_eq!(p.insert(9).index(), 3);
        assert_eq!(p.insert(9).index(), 1);
        assert_eq!(p.insert(9).index(), 4);
    }

    #[test]
    fn insert_at_end_skips_free_slots() {
        let mut p = Pool::new();
        let a = p.insert(1);
        p.insert(2);
        p.remove(a);
        let run: Vec<_> = (0..3).map(|i| p.insert_at_end(i).index()).collect();
        assert_eq!(run, [2, 3, 4]);
        assert_eq!(p.len(), 4);
        // The free slot is still there for `insert`.
        assert_eq!(p.insert(9).index(), 0);
        let h = p.handle_at(3).unwrap();
        assert_eq!(p.get(h.cast::<u8>().cast()), Some(&1));
    }

    #[test]
    fn a_handle_past_the_end_is_stale() {
        let mut a = Pool::new();
        let mut b = Pool::<u8>::new();
        a.insert(1);
        let far = a.insert(2);
        assert_eq!(b.get(far), None);
        assert_eq!(b.remove(far), None);
    }

    /// D79: a slot on its last generation is never handed out again.
    #[test]
    fn a_slot_is_retired_instead_of_wrapping() {
        let mut p = Pool::new();
        let first = p.insert(1);
        p.remove(first);
        // Jump the slot to its last generation.
        p.slots[0].generation = NonZeroU32::MAX;
        let last = p.insert(2);
        assert_eq!((last.index(), last.generation()), (0, u32::MAX));
        assert_eq!(p.remove(last), Some(2));
        assert_eq!(p.len(), 0);
        let next = p.insert(3);
        assert_eq!(next.index(), 1, "slot 0 is retired");
        assert_eq!(p.get(first), None);
        assert_eq!(p.get(last), None);
        assert_eq!(p.handle_at(0), None);
        assert_eq!(p.iter().count(), 1);
        // And `clear` doesn't bring it back.
        p.clear();
        assert_eq!(p.insert(4).index(), 1);
        // A full slot on its last generation is retired by `clear` too.
        p.slots[1].generation = NonZeroU32::MAX;
        p.clear();
        assert_eq!(p.insert(5).index(), 2);
    }

    #[test]
    fn clear_makes_every_handle_stale_and_reuses_from_the_start() {
        let mut p = Pool::new();
        let h: Vec<_> = (0..5).map(|i| p.insert(i)).collect();
        p.remove(h[2]);
        p.clear();
        assert!(p.is_empty());
        assert!(h.iter().all(|&x| !p.contains(x)));
        let again: Vec<_> = (0..5).map(|i| p.insert(i)).collect();
        assert_eq!(
            again.iter().map(|x| x.index()).collect::<Vec<_>>(),
            [0, 1, 2, 3, 4]
        );
        assert!(again.iter().all(|x| x.generation() == 2));
        assert_eq!(p.slots(), 5);
    }

    #[test]
    fn iteration_is_in_slot_order() {
        let mut p = Pool::new();
        let h: Vec<_> = (0..6).map(|i| p.insert(i * 10)).collect();
        p.remove(h[1]);
        p.remove(h[4]);
        let c = p.insert(99); // into slot 4
        let seen: Vec<_> = p.iter().map(|(h, v)| (h.index(), *v)).collect();
        assert_eq!(seen, [(0, 0), (2, 20), (3, 30), (4, 99), (5, 50)]);
        for (_, v) in p.iter_mut() {
            *v += 1;
        }
        assert_eq!(p.get(c), Some(&100));
        assert_eq!(p.handle_at(4), Some(c));
        assert_eq!(p.handle_at(1), None);
        assert_eq!(p.handle_at(77), None);
    }

    #[test]
    fn with_capacity_holds_that_many_without_growing() {
        let mut p = Pool::with_capacity(100);
        let cap = p.capacity();
        assert!(cap >= 100);
        let h: Vec<_> = (0..100).map(|i| p.insert(i)).collect();
        for x in h {
            p.remove(x);
        }
        for i in 0..100 {
            p.insert(i);
        }
        assert_eq!(p.capacity(), cap);
        assert_eq!(p.slots(), 100);
    }

    /// Values are dropped exactly once, by `remove`, `clear` or the pool.
    #[test]
    fn values_are_dropped_once() {
        use std::rc::Rc;
        let token = Rc::new(());
        let mut p = Pool::new();
        let a = p.insert(token.clone());
        let _b = p.insert(token.clone());
        let _c = p.insert(token.clone());
        assert_eq!(Rc::strong_count(&token), 4);
        drop(p.remove(a));
        assert_eq!(Rc::strong_count(&token), 3);
        p.clear();
        assert_eq!(Rc::strong_count(&token), 1);
        p.insert(token.clone());
        drop(p);
        assert_eq!(Rc::strong_count(&token), 1);
    }
}
