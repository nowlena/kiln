//! [`Handle`]: an index and a generation.

use std::cmp::Ordering;
use std::fmt;
use std::hash::{Hash, Hasher};
use std::marker::PhantomData;
use std::num::NonZeroU32;

/// A reference to a value in a [`Pool<T>`](crate::Pool): the slot's index
/// and the slot's generation when the value was put there.
///
/// 8 bytes and `Copy`; `Option<Handle<T>>` is 8 bytes too. The `T` only
/// stops a mesh handle being used where an instance handle is wanted: no
/// `T` is stored.
///
/// A handle is only meaningful to the pool that made it. Given to another
/// pool of the same type it may match a value there.
pub struct Handle<T> {
    index: u32,
    generation: NonZeroU32,
    /// `fn() -> T`: a handle is `Send`, `Sync` and `Copy` whatever `T` is.
    marker: PhantomData<fn() -> T>,
}

const _: () = assert!(size_of::<Handle<String>>() == 8);
const _: () = assert!(size_of::<Option<Handle<String>>>() == 8);

impl<T> Handle<T> {
    pub(crate) const fn new(index: u32, generation: NonZeroU32) -> Handle<T> {
        Handle {
            index,
            generation,
            marker: PhantomData,
        }
    }

    /// The slot's number in its pool. Slot numbers are reused, so two
    /// handles with the same index may name different values over time.
    /// GPU-side data is addressed by this (D74).
    #[must_use]
    #[inline]
    pub const fn index(self) -> u32 {
        self.index
    }

    /// The slot's generation when this handle was made, from 1.
    #[must_use]
    #[inline]
    pub const fn generation(self) -> u32 {
        self.generation.get()
    }

    /// The same slot and generation as a handle to another type. For a
    /// store that keeps its values in plain arrays, indexed by slot, beside
    /// a `Pool<()>` that only tracks which slots are alive: it hands out
    /// `Handle<Thing>`s made from the pool's `Handle<()>`s.
    #[must_use]
    #[inline]
    pub const fn cast<U>(self) -> Handle<U> {
        Handle::new(self.index, self.generation)
    }

    /// The handle as one number (generation in the high half), for save
    /// files and hashing. Never 0.
    #[must_use]
    #[inline]
    pub const fn to_bits(self) -> u64 {
        ((self.generation.get() as u64) << 32) | self.index as u64
    }

    /// The handle [`to_bits`](Handle::to_bits) came from, or `None` if the
    /// generation half is 0 (no handle has that).
    #[must_use]
    #[inline]
    pub const fn from_bits(bits: u64) -> Option<Handle<T>> {
        #[allow(clippy::cast_possible_truncation, reason = "the two halves")]
        match NonZeroU32::new((bits >> 32) as u32) {
            Some(generation) => Some(Handle::new(bits as u32, generation)),
            None => None,
        }
    }
}

// Written by hand: `#[derive]` would demand `T: Clone`, `T: PartialEq`, ...

impl<T> Clone for Handle<T> {
    #[inline]
    fn clone(&self) -> Handle<T> {
        *self
    }
}

impl<T> Copy for Handle<T> {}

impl<T> PartialEq for Handle<T> {
    #[inline]
    fn eq(&self, o: &Handle<T>) -> bool {
        self.index == o.index && self.generation == o.generation
    }
}

impl<T> Eq for Handle<T> {}

impl<T> Hash for Handle<T> {
    fn hash<H: Hasher>(&self, h: &mut H) {
        self.to_bits().hash(h);
    }
}

/// By index, then generation.
impl<T> Ord for Handle<T> {
    fn cmp(&self, o: &Handle<T>) -> Ordering {
        (self.index, self.generation).cmp(&(o.index, o.generation))
    }
}

impl<T> PartialOrd for Handle<T> {
    fn partial_cmp(&self, o: &Handle<T>) -> Option<Ordering> {
        Some(self.cmp(o))
    }
}

/// `Handle(7v2)`: slot 7, generation 2.
impl<T> fmt::Debug for Handle<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Handle({}v{})", self.index, self.generation)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn h(index: u32, generation: u32) -> Handle<u8> {
        Handle::new(index, NonZeroU32::new(generation).unwrap())
    }

    #[test]
    fn bits_round_trip() {
        for (i, g) in [(0, 1), (7, 2), (u32::MAX, u32::MAX), (123_456, 1)] {
            let a = h(i, g);
            assert_eq!(Handle::from_bits(a.to_bits()), Some(a));
            assert_ne!(a.to_bits(), 0);
        }
        assert_eq!(Handle::<u8>::from_bits(5), None, "generation 0");
    }

    #[test]
    fn equality_needs_both_parts() {
        assert_eq!(h(3, 1), h(3, 1));
        assert_ne!(h(3, 1), h(3, 2));
        assert_ne!(h(3, 1), h(4, 1));
        assert!(h(3, 9) < h(4, 1));
        assert!(h(3, 1) < h(3, 2));
    }

    #[test]
    fn debug_shows_slot_and_generation() {
        assert_eq!(format!("{:?}", h(7, 2)), "Handle(7v2)");
    }

    /// A handle to a type that is neither `Copy` nor `Send` is still both.
    #[test]
    fn a_handle_is_copy_and_send_whatever_it_names() {
        fn is_send_sync_copy<X: Send + Sync + Copy>() {}
        is_send_sync_copy::<Handle<std::rc::Rc<String>>>();
    }
}
