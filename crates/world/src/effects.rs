//! [`Effects`]: timed effects of one kind (a poison, a slow), each naming
//! the thing it is on.

use crate::Store;
use kiln_core::Handle;
use kiln_replay::StateHasher;

/// One effect on one thing: which thing, until when, and how strong.
#[derive(Debug)]
pub struct Effect<T, V> {
    /// The thing it is on.
    pub target: Handle<T>,
    /// The tick it stops at: it works on every tick before this one
    /// ([`Effect::new`] sets it to the tick it lands plus its duration).
    /// An end tick, not a countdown, so a tick only reads the list
    /// (D110). 32 bits of the tick number (`ctx.tick as u32`): an effect
    /// is 16 bytes, not 24, which ticks 10% faster; it wraps after 2^32
    /// ticks, 2.3 years at 60 a second.
    pub ends: u32,
    /// How strong: damage a tick, the share of speed taken, ...
    pub value: V,
}

impl<T, V> Effect<T, V> {
    /// An effect on `target` that lands at tick `now` (`ctx.tick`) and
    /// works for `ticks` ticks: on ticks `now` to `now + ticks - 1`.
    #[must_use]
    #[inline]
    pub fn new(target: Handle<T>, now: u64, ticks: u32, value: V) -> Effect<T, V> {
        Effect {
            target,
            ends: tick32(now).wrapping_add(ticks),
            value,
        }
    }
}

/// The low 32 bits of a tick number, as [`Effect::ends`] holds it.
#[allow(
    clippy::cast_possible_truncation,
    reason = "wraps after 2.3 years of ticks"
)]
#[inline]
fn tick32(now: u64) -> u32 {
    now as u32
}

// By hand: `#[derive]` would demand `T: Copy`.
impl<T, V: Copy> Clone for Effect<T, V> {
    fn clone(&self) -> Effect<T, V> {
        *self
    }
}

impl<T, V: Copy> Copy for Effect<T, V> {}

impl<T, V: PartialEq> PartialEq for Effect<T, V> {
    fn eq(&self, o: &Effect<T, V>) -> bool {
        self.target == o.target && self.ends == o.ends && self.value == o.value
    }
}

/// How effects of one kind on the same thing combine, after Unreal GAS's
/// stacking rules (D110).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stacking {
    /// Each one counts on its own: three poisons tick three times. A
    /// "only the strongest N count" rule (Path of Exile's) sits on top,
    /// in the game's code.
    Separate,
    /// At most one per thing: a new one replaces the old
    /// ([`add`](Effects::add): a refresh) or is merged into it
    /// ([`add_or_merge`](Effects::add_or_merge)).
    OnePerTarget,
}

/// Every live effect of one kind: one flat list, each entry naming its
/// target by handle and holding its end tick (D110).
///
/// A tick is one pass ([`tick`](Effects::tick), or
/// [`tick_sum`](Effects::tick_sum) / [`tick_max`](Effects::tick_max)) that
/// hands each live effect to the game, by its target's position in the
/// store, and drops the expired ones and those whose target is gone, in
/// place, keeping the order: the same result on every machine (D69).
/// One list per kind means no `match` on the kind in the loop: 0.7–0.85 ns
/// an effect, 4× the usual layouts (D110).
///
/// ```
/// use kiln_world::{Effect, Effects, Stacking, Store};
///
/// #[derive(Clone, Copy)]
/// struct Monster { hp: f32 }
///
/// let mut monsters = Store::with_capacity(16);
/// let m = monsters.add(Monster { hp: 100.0 });
/// let mut poison = Effects::with_capacity(Stacking::Separate, 64, 16);
/// poison.add(Effect::new(m, 0, 3, 2.0)); // from tick 0, for 3 ticks
/// poison.add(Effect::new(m, 0, 2, 5.0));
///
/// let mut damage = vec![0.0f32; 16];
/// for tick in 0..4 {
///     damage[..monsters.len()].fill(0.0);
///     poison.tick_sum(tick, &monsters, &mut damage);
///     for (monster, d) in monsters.as_mut_slice().iter_mut().zip(&damage) {
///         monster.hp -= d;
///     }
/// }
/// // Two ticks of both, a third of the first; then both are gone.
/// assert_eq!(monsters.get(m).unwrap().hp, 100.0 - 7.0 - 7.0 - 2.0);
/// assert!(poison.is_empty());
/// ```
#[derive(Debug)]
pub struct Effects<T, V> {
    list: Vec<Effect<T, V>>,
    stacking: Stacking,
    /// [`Stacking::OnePerTarget`]: by the target handle's slot, 1 + the
    /// entry's position in `list`, or 0. Kept by the list, so a merge
    /// finds the old entry without a search (D110).
    by_target: Vec<u32>,
}

impl<T, V: Copy> Clone for Effects<T, V> {
    fn clone(&self) -> Effects<T, V> {
        Effects {
            list: self.list.clone(),
            stacking: self.stacking,
            by_target: self.by_target.clone(),
        }
    }

    /// Copies `source` into this list's memory (snapshots, D113).
    fn clone_from(&mut self, source: &Effects<T, V>) {
        self.list.clone_from(&source.list);
        self.stacking = source.stacking;
        self.by_target.clone_from(&source.by_target);
    }
}

impl<T, V: Copy> Effects<T, V> {
    /// An empty list. Allocates as it grows.
    #[must_use]
    pub const fn new(stacking: Stacking) -> Effects<T, V> {
        Effects {
            list: Vec::new(),
            stacking,
            by_target: Vec::new(),
        }
    }

    /// An empty list with room for `effects` effects, on things whose
    /// handles' slots are below `targets` (the target store's capacity),
    /// before it allocates.
    #[must_use]
    pub fn with_capacity(stacking: Stacking, effects: usize, targets: usize) -> Effects<T, V> {
        Effects {
            list: Vec::with_capacity(effects),
            stacking,
            by_target: if stacking == Stacking::OnePerTarget {
                vec![0; targets]
            } else {
                Vec::new()
            },
        }
    }

    /// How effects on one thing combine.
    #[must_use]
    pub fn stacking(&self) -> Stacking {
        self.stacking
    }

    /// How many effects are alive (or expired but not yet dropped by a
    /// tick).
    #[must_use]
    pub fn len(&self) -> usize {
        self.list.len()
    }

    /// Whether there are none.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.list.is_empty()
    }

    /// Every effect, in the list's order.
    #[must_use]
    pub fn as_slice(&self) -> &[Effect<T, V>] {
        &self.list
    }

    /// Removes every effect.
    pub fn clear(&mut self) {
        self.list.clear();
        self.by_target.fill(0);
    }

    /// The position in `list` of the entry on `target`'s slot, whichever
    /// generation it names ([`Stacking::OnePerTarget`]: one per slot).
    fn in_slot(&self, target: Handle<T>) -> Option<usize> {
        let at = *self.by_target.get(target.index() as usize)?;
        Some(at.checked_sub(1)? as usize)
    }

    /// The position in `list` of `target`'s entry ([`Stacking::OnePerTarget`]).
    fn find(&self, target: Handle<T>) -> Option<usize> {
        self.in_slot(target)
            .filter(|&at| self.list[at].target == target)
    }

    fn mark(&mut self, target: Handle<T>, at: usize) {
        let slot = target.index() as usize;
        if slot >= self.by_target.len() {
            self.by_target.resize(slot + 1, 0);
        }
        #[allow(clippy::cast_possible_truncation, reason = "a list under 2^32")]
        {
            self.by_target[slot] = at as u32 + 1;
        }
    }

    /// Adds an effect. [`Stacking::Separate`]: it joins the list.
    /// [`Stacking::OnePerTarget`]: it replaces the thing's current one, if
    /// any (a refresh: its value and end tick win).
    pub fn add(&mut self, effect: Effect<T, V>) {
        self.add_or_merge(effect, |old, new| *old = new);
    }

    /// Adds an effect. [`Stacking::OnePerTarget`] with one already on the
    /// thing: `merge(old, new)` decides what stays (the stronger, the
    /// later end, the two added). [`Stacking::Separate`]: it joins the
    /// list, as with [`add`](Effects::add).
    pub fn add_or_merge(
        &mut self,
        effect: Effect<T, V>,
        merge: impl FnOnce(&mut Effect<T, V>, Effect<T, V>),
    ) {
        if self.stacking == Stacking::OnePerTarget {
            if let Some(at) = self.in_slot(effect.target) {
                if self.list[at].target == effect.target {
                    merge(&mut self.list[at], effect);
                    // A merge may not move it to another thing.
                    self.list[at].target = effect.target;
                } else {
                    // The entry of a thing that is gone: reused in place,
                    // so a slot never has two.
                    self.list[at] = effect;
                }
                return;
            }
            self.mark(effect.target, self.list.len());
        }
        self.list.push(effect);
    }

    /// The effect on `target` ([`Stacking::OnePerTarget`] only: with
    /// separate effects there may be many; look through
    /// [`as_slice`](Effects::as_slice)).
    #[must_use]
    pub fn get(&self, target: Handle<T>) -> Option<&Effect<T, V>> {
        self.find(target).map(|at| &self.list[at])
    }

    /// Removes every effect on `target` (a cleanse). Searches the list.
    pub fn remove_target(&mut self, target: Handle<T>) {
        self.retain(|e| e.target != target);
    }

    /// Keeps only the effects `keep` says yes to, in order.
    pub fn retain(&mut self, mut keep: impl FnMut(&Effect<T, V>) -> bool) {
        let one = self.stacking == Stacking::OnePerTarget;
        let mut w = 0;
        for r in 0..self.list.len() {
            let e = self.list[r];
            if keep(&e) {
                self.list[w] = e;
                if one {
                    self.mark(e.target, w);
                }
                w += 1;
            } else if one {
                self.by_target[e.target.index() as usize] = 0;
            }
        }
        self.list.truncate(w);
    }

    /// One tick of the effects at tick `now` (`ctx.tick`): calls `apply(position, value)`
    /// for each live effect, `position` being its target's place in
    /// `targets` ([`Store::index_of`]), in the list's order; drops the
    /// expired ones (`ends <= now`) and those whose target was removed.
    /// One pass, no allocation (D110).
    ///
    /// The positions index arrays the game keeps beside the store for the
    /// tick (one accumulator per thing); they hold until the store next
    /// changes.
    pub fn tick(&mut self, now: u64, targets: &Store<T>, mut apply: impl FnMut(usize, &V))
    where
        T: Copy,
    {
        let now = tick32(now);
        if self.stacking == Stacking::Separate {
            let mut w = 0;
            let n = self.list.len();
            let list = &mut self.list[..n];
            for r in 0..n {
                let e = list[r];
                if e.ends <= now {
                    continue;
                }
                let Some(at) = targets.index_of(e.target) else {
                    continue;
                };
                apply(at, &e.value);
                list[w] = e;
                w += 1;
            }
            self.list.truncate(w);
            return;
        }
        let mut w = 0;
        for r in 0..self.list.len() {
            let e = self.list[r];
            let at = if e.ends > now {
                targets.index_of(e.target)
            } else {
                None
            };
            let Some(at) = at else {
                self.by_target[e.target.index() as usize] = 0;
                continue;
            };
            apply(at, &e.value);
            self.list[w] = e;
            if w != r {
                self.mark(e.target, w);
            }
            w += 1;
        }
        self.list.truncate(w);
    }

    /// [`tick`](Effects::tick), adding each live effect's value to its
    /// target's entry in `acc` (damage over time: two kinds may add into
    /// one array). `acc` is indexed like `targets.as_slice()`; clear it
    /// first.
    ///
    /// # Panics
    /// If `acc` is shorter than `targets`.
    pub fn tick_sum(&mut self, now: u64, targets: &Store<T>, acc: &mut [V])
    where
        T: Copy,
        V: core::ops::AddAssign,
    {
        assert!(acc.len() >= targets.len(), "one accumulator per thing");
        self.tick(now, targets, |at, &v| acc[at] += v);
    }

    /// [`tick`](Effects::tick), keeping the strongest live value per
    /// target in `acc` (slows: the strongest wins). `acc` is indexed like
    /// `targets.as_slice()`; fill it with the weakest value first.
    ///
    /// # Panics
    /// If `acc` is shorter than `targets`.
    pub fn tick_max(&mut self, now: u64, targets: &Store<T>, acc: &mut [V])
    where
        T: Copy,
        V: PartialOrd,
    {
        assert!(acc.len() >= targets.len(), "one accumulator per thing");
        self.tick(now, targets, |at, &v| {
            if v > acc[at] {
                acc[at] = v;
            }
        });
    }

    /// Adds every effect (target, end tick, value) to a state hash, as
    /// words in bulk (~0.9 ns an effect). Like
    /// [`Store::hash_into`](crate::Store::hash_into), words that read as
    /// `-0.0` or NaN are made canonical, so two states may (rarely) hash
    /// alike, never two equal ones differently (D113).
    pub fn hash_into(&self, h: &mut StateHasher)
    where
        V: bytemuck::Pod,
    {
        h.write_usize(self.list.len());
        // Staged as words and written in bulk, as `hash_pod` does (D92,
        // D113): 3 + the value's words per effect.
        const STAGE: usize = 480;
        let size = size_of::<V>();
        let per = 3 + size / 4;
        if !size.is_multiple_of(4) || per > STAGE {
            for e in &self.list {
                h.write_u64(e.target.to_bits());
                h.write_u32(e.ends);
                crate::hash_pod(h, core::slice::from_ref(&e.value));
            }
            return;
        }
        let mut stage = [0.0f32; STAGE];
        let mut n = 0;
        for e in &self.list {
            if n + per > STAGE {
                h.write_f32s(&stage[..n]);
                n = 0;
            }
            let bits = e.target.to_bits();
            #[allow(clippy::cast_possible_truncation, reason = "the low word")]
            let low = bits as u32;
            let d = &mut stage[n..n + per];
            d[0] = f32::from_bits(low);
            d[1] = f32::from_bits((bits >> 32) as u32);
            d[2] = f32::from_bits(e.ends);
            let value = bytemuck::bytes_of(&e.value);
            for (w, b) in d[3..].iter_mut().zip(value.as_chunks::<4>().0) {
                *w = f32::from_bits(u32::from_le_bytes(*b));
            }
            n += per;
        }
        h.write_f32s(&stage[..n]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Clone, Copy, Debug, PartialEq)]
    struct M(u32);

    #[test]
    fn expired_and_orphaned_effects_drop() {
        let mut s = Store::new();
        let a = s.add(M(0));
        let b = s.add(M(1));
        let mut e = Effects::new(Stacking::Separate);
        e.add(Effect {
            target: a,
            ends: 2,
            value: 1.0f32,
        });
        e.add(Effect {
            target: b,
            ends: 5,
            value: 10.0,
        });
        let mut acc = [0.0; 2];
        e.tick_sum(0, &s, &mut acc);
        assert_eq!(acc, [1.0, 10.0]);
        s.remove(a);
        // b is at position 0 now.
        let mut acc = [0.0; 2];
        e.tick_sum(1, &s, &mut acc);
        assert_eq!(acc, [10.0, 0.0]);
        assert_eq!(e.len(), 1, "a's poison went with a");
        let mut acc = [0.0; 2];
        e.tick_sum(5, &s, &mut acc);
        assert_eq!(acc, [0.0, 0.0]);
        assert!(e.is_empty());
    }

    #[test]
    fn one_per_target_refreshes_or_merges() {
        let mut s = Store::new();
        let a = s.add(M(0));
        let b = s.add(M(1));
        let mut slow = Effects::with_capacity(Stacking::OnePerTarget, 8, 8);
        slow.add(Effect {
            target: a,
            ends: 10,
            value: 0.3f32,
        });
        slow.add(Effect {
            target: b,
            ends: 4,
            value: 0.5,
        });
        slow.add(Effect {
            target: a,
            ends: 20,
            value: 0.1,
        });
        assert_eq!(slow.len(), 2);
        assert_eq!(slow.get(a).map(|e| (e.ends, e.value)), Some((20, 0.1)));
        slow.add_or_merge(
            Effect {
                target: a,
                ends: 15,
                value: 0.6,
            },
            |old, new| {
                old.value = old.value.max(new.value);
                old.ends = old.ends.max(new.ends);
            },
        );
        assert_eq!(slow.get(a).map(|e| (e.ends, e.value)), Some((20, 0.6)));
        // b expires: a's entry moves to position 0 and is still found.
        let mut acc = [0.0; 2];
        slow.tick_max(5, &s, &mut acc);
        assert_eq!(acc, [0.6, 0.0]);
        assert_eq!(slow.as_slice()[0].target, a);
        assert!(slow.get(b).is_none());
        assert_eq!(slow.get(a).map(|e| e.value), Some(0.6));
        // A new thing in a dead one's slot doesn't inherit its effect.
        s.remove(a);
        let c = s.add(M(2));
        assert_eq!(c.index(), a.index());
        assert!(slow.get(c).is_none());
        slow.add(Effect {
            target: c,
            ends: 30,
            value: 0.2,
        });
        assert_eq!(slow.len(), 1, "a's stale entry was replaced in place");
        assert_eq!(slow.get(c).map(|e| e.value), Some(0.2));
    }

    #[test]
    fn retain_keeps_the_index() {
        let mut s = Store::new();
        let hs: Vec<_> = (0..6).map(|i| s.add(M(i))).collect();
        let mut e = Effects::new(Stacking::OnePerTarget);
        for (i, &h) in hs.iter().enumerate() {
            e.add(Effect {
                target: h,
                ends: 100,
                value: i as u32,
            });
        }
        e.remove_target(hs[1]);
        e.retain(|x| x.value != 4);
        for (i, &h) in hs.iter().enumerate() {
            let want = (i != 1 && i != 4).then_some(i as u32);
            assert_eq!(e.get(h).map(|x| x.value), want);
        }
    }
}
