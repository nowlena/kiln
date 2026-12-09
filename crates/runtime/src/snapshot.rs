//! [`Snapshot`]: a copy of a game's simulation state, kept by the runtime
//! so a replay can start from it instead of from tick 0 (D113).

use std::any::Any;
use std::cell::Cell;

/// A copy of the simulation state at one tick, which the runtime keeps a
/// few of (every [`Config::snapshot_every`](crate::Config) ticks, in a
/// bounded ring) so rewinding and seeking restart from the nearest one
/// instead of from tick 0 (D113).
///
/// A game fills one in [`Game::save_snapshot`](crate::Game) and reads it
/// back in [`Game::load_snapshot`](crate::Game), **in the same order**:
///
/// ```ignore
/// fn save_snapshot(&self, s: &mut Snapshot) -> bool {
///     s.save(&self.world); // every store: a `#[derive(Clone)]` struct
///     s.save(&self.rng);
///     true
/// }
/// fn load_snapshot(&mut self, s: &Snapshot) {
///     s.load(&mut self.world);
///     s.load(&mut self.rng);
/// }
/// ```
///
/// Each part is a plain `clone` of the game's own value, kept in memory:
/// stores are `Copy` items, so that is a `memcpy` (~0.1 ms for 100,000
/// monsters). A snapshot is reused, so after the first few, saving copies
/// into memory already there (`clone_from`) and allocates nothing. It is
/// only ever read back by the same running program: no file format, no
/// versions (save games are another thing: `kiln_world::save`).
#[derive(Default)]
pub struct Snapshot {
    parts: Vec<Box<dyn Any>>,
    /// The next part `save` writes or `load` reads.
    at: Cell<usize>,
}

impl std::fmt::Debug for Snapshot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Snapshot")
            .field("parts", &self.parts.len())
            .finish_non_exhaustive()
    }
}

impl Snapshot {
    /// An empty snapshot.
    #[must_use]
    pub fn new() -> Snapshot {
        Snapshot::default()
    }

    /// Copies `value` in as the next part. A part of the same type kept
    /// from before is overwritten in place (`clone_from`, reusing its
    /// memory).
    pub fn save<T: Clone + 'static>(&mut self, value: &T) {
        let i = self.at.get();
        self.at.set(i + 1);
        match self.parts.get_mut(i) {
            Some(part) => match part.downcast_mut::<T>() {
                Some(kept) => kept.clone_from(value),
                None => *part = Box::new(value.clone()),
            },
            None => self.parts.push(Box::new(value.clone())),
        }
    }

    /// Copies the next part back into `into`, reusing its memory.
    ///
    /// # Panics
    /// If the next part isn't a `T`: load the parts in the order they
    /// were saved.
    pub fn load<T: Clone + 'static>(&self, into: &mut T) {
        let i = self.at.get();
        self.at.set(i + 1);
        let part = self
            .parts
            .get(i)
            .and_then(|p| p.downcast_ref::<T>())
            .unwrap_or_else(|| {
                panic!(
                    "snapshot part {i} isn't a {}: load the parts in the order they were saved",
                    std::any::type_name::<T>()
                )
            });
        into.clone_from(part);
    }

    /// The next part, without copying it: `None` if it isn't a `T`.
    #[must_use]
    pub fn peek<T: 'static>(&self) -> Option<&T> {
        let i = self.at.get();
        self.at.set(i + 1);
        self.parts.get(i).and_then(|p| p.downcast_ref::<T>())
    }

    /// Back to the first part. The runtime calls it before each save and
    /// load; code that saves or loads a snapshot itself calls it first.
    pub fn rewind(&self) {
        self.at.set(0);
    }

    /// Drops parts past the last one saved (a game that saved fewer this
    /// time).
    pub(crate) fn trim(&mut self) {
        let n = self.at.get();
        self.parts.truncate(n);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parts_come_back_in_order_and_reuse_memory() {
        let mut s = Snapshot::new();
        let mut world = vec![1u32, 2, 3];
        let mut seed = 7u64;
        s.save(&world);
        s.save(&seed);
        s.trim();
        world.push(4);
        seed = 9;
        s.rewind();
        s.load(&mut world);
        s.load(&mut seed);
        assert_eq!((world.as_slice(), seed), (&[1, 2, 3][..], 7));
        // Saved again: the kept vector is overwritten in place.
        let kept = s.parts[0].downcast_ref::<Vec<u32>>().unwrap().as_ptr();
        s.rewind();
        s.save(&vec![5u32, 6]);
        assert_eq!(
            s.parts[0].downcast_ref::<Vec<u32>>().unwrap().as_ptr(),
            kept
        );
        s.rewind();
        assert_eq!(s.peek::<Vec<u32>>(), Some(&vec![5, 6]));
    }

    #[test]
    #[should_panic(expected = "in the order they were saved")]
    fn loading_out_of_order_says_so() {
        let mut s = Snapshot::new();
        s.save(&1u32);
        s.rewind();
        let mut x = 0u64;
        s.load(&mut x);
    }
}
