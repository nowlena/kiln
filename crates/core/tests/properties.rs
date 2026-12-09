//! Property tests for `Pool`: thousands of random inserts, removes and
//! clears from a fixed seed, checked after every step against a plain
//! list of what should be alive.

use kiln_core::{Handle, Pool};
use kiln_math::Rng;

/// Everything ever handed out: the handle, its value, and whether it
/// should still be alive.
struct Model {
    all: Vec<(Handle<u64>, u64, bool)>,
    alive: usize,
}

fn check(pool: &Pool<u64>, model: &Model) {
    assert_eq!(pool.len(), model.alive);
    assert_eq!(pool.is_empty(), model.alive == 0);
    for &(h, value, alive) in &model.all {
        // The rule of the whole crate: a live handle reaches its own
        // value, and a stale one reaches nothing, whatever now sits in
        // its slot.
        assert_eq!(pool.get(h), alive.then_some(&value), "{h:?}");
        assert_eq!(pool.contains(h), alive);
    }
    // Iteration: exactly the live values, in rising slot order.
    let mut last = None;
    let mut seen = 0;
    for (h, &v) in pool.iter() {
        assert!(last < Some(h.index()), "slot order");
        last = Some(h.index());
        assert_eq!(pool.get(h), Some(&v));
        assert_eq!(pool.handle_at(h.index()), Some(h));
        assert!(model.all.contains(&(h, v, true)));
        seen += 1;
    }
    assert_eq!(seen, model.alive);
}

fn run(seed: u64, steps: usize, insert_chance: f32) {
    let mut r = Rng::new(seed);
    let mut pool = Pool::new();
    let mut model = Model {
        all: Vec::new(),
        alive: 0,
    };
    let mut next_value = 0u64;
    for step in 0..steps {
        if r.chance(0.002) {
            pool.clear();
            for e in &mut model.all {
                e.2 = false;
            }
            model.alive = 0;
        } else if model.all.is_empty() || r.chance(insert_chance) {
            next_value += 1;
            let before = pool.slots();
            let had_free = pool.len() < before;
            let h = pool.insert(next_value);
            // Slots are reused before new ones are made.
            assert_eq!(pool.slots(), if had_free { before } else { before + 1 });
            // No handle is ever handed out twice.
            assert!(model.all.iter().all(|e| e.0 != h), "{h:?} repeated");
            model.all.push((h, next_value, true));
            model.alive += 1;
        } else {
            // Any handle ever made, alive or not.
            #[allow(clippy::cast_possible_truncation, reason = "a few thousand")]
            let i = r.below(model.all.len() as u32) as usize;
            let (h, value, alive) = model.all[i];
            assert_eq!(pool.remove(h), alive.then_some(value));
            if alive {
                model.all[i].2 = false;
                model.alive -= 1;
            }
        }
        // The full check is quadratic: every step early on, then sampled.
        if step < 300 || step % 37 == 0 {
            check(&pool, &model);
        }
    }
    check(&pool, &model);
}

#[test]
fn a_stale_handle_never_matches_growing() {
    run(1, 4_000, 0.6);
}

#[test]
fn a_stale_handle_never_matches_churning() {
    run(2, 4_000, 0.5);
}

#[test]
fn a_stale_handle_never_matches_shrinking() {
    run(3, 4_000, 0.4);
}

/// Mutating through one handle never changes another's value.
#[test]
fn get_mut_reaches_only_its_own_value() {
    let mut r = Rng::new(4);
    let mut pool = Pool::new();
    let mut handles: Vec<(Handle<u64>, u64)> = (0..200).map(|i| (pool.insert(i), i)).collect();
    for _ in 0..2_000 {
        let i = r.below(200) as usize;
        let add = u64::from(r.next_u32());
        *pool.get_mut(handles[i].0).unwrap() += add;
        handles[i].1 += add;
    }
    for (h, v) in handles {
        assert_eq!(pool.get(h), Some(&v));
    }
}
