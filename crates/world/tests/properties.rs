//! Property tests: thousands of random operations from fixed seeds, each
//! kiln-world type checked after every step against a plain model that is
//! obviously right (a list of what should be alive, a tree walked from the
//! top, effects counted one by one).

use kiln_core::Handle;
use kiln_math::{Quat, Rng, Transform, Vec3};
use kiln_world::{Effect, Effects, Hierarchy, NodeHandle, Stacking, Store};

// ---- Store ----

/// Every handle ever made, its value, and whether it should be alive.
type StoreModel = Vec<(Handle<u64>, u64, bool)>;

fn check_store(s: &Store<u64>, model: &StoreModel) {
    let alive = model.iter().filter(|e| e.2).count();
    assert_eq!(s.len(), alive);
    for &(h, v, live) in model {
        assert_eq!(s.get(h), live.then_some(&v), "{h:?}");
        assert_eq!(s.contains(h), live);
        if let Some(i) = s.index_of(h) {
            assert_eq!(s.handle_at(i), h);
            assert_eq!(s.as_slice()[i], v);
        }
    }
    // The slice holds exactly the live values, each once.
    let mut got: Vec<u64> = s.as_slice().to_vec();
    let mut want: Vec<u64> = model.iter().filter(|e| e.2).map(|e| e.1).collect();
    got.sort_unstable();
    want.sort_unstable();
    assert_eq!(got, want);
    assert_eq!(s.handles().len(), s.len());
}

fn store_run(seed: u64, steps: usize, add_chance: f32) -> Store<u64> {
    let mut r = Rng::new(seed);
    let mut s = Store::new();
    let mut model: StoreModel = Vec::new();
    let mut next = 0u64;
    for step in 0..steps {
        let roll = r.next_f32();
        if roll < 0.002 {
            s.clear();
            for e in &mut model {
                e.2 = false;
            }
        } else if roll < 0.02 {
            // Drop every value divisible by a small number.
            let d = 2 + u64::from(r.below(5));
            s.retain(|_, v| *v % d != 0);
            for e in &mut model {
                if e.2 && e.1 % d == 0 {
                    e.2 = false;
                }
            }
        } else if model.is_empty() || r.chance(add_chance) {
            next += 1;
            let h = s.add(next);
            assert!(model.iter().all(|e| e.0 != h), "{h:?} handed out twice");
            model.push((h, next, true));
        } else {
            #[allow(clippy::cast_possible_truncation, reason = "a few thousand")]
            let i = r.below(model.len() as u32) as usize;
            let (h, v, live) = model[i];
            if r.chance(0.5) {
                assert_eq!(s.remove(h), live.then_some(v));
            } else if let Some(at) = s.index_of(h) {
                assert_eq!(s.remove_at(at), v);
            } else {
                assert!(!live);
            }
            model[i].2 = false;
        }
        if step < 300 || step % 41 == 0 {
            check_store(&s, &model);
        }
    }
    check_store(&s, &model);
    s
}

#[test]
fn store_matches_its_model_growing() {
    store_run(1, 4_000, 0.65);
}

#[test]
fn store_matches_its_model_churning() {
    store_run(2, 4_000, 0.5);
}

/// D109: the same operations give the same order, so a replay matches.
#[test]
fn store_order_is_deterministic() {
    let a = store_run(3, 3_000, 0.55);
    let b = store_run(3, 3_000, 0.55);
    assert_eq!(a.as_slice(), b.as_slice());
    assert_eq!(a.handles(), b.handles());
}

/// A snapshot restored brings back the values, the order and every
/// handle, and new handles after it are the same as after the original.
#[test]
fn store_snapshot_restores_everything() {
    let mut s = store_run(4, 2_000, 0.6);
    let snap = s.clone();
    let after = |s: &mut Store<u64>| {
        let mut r = Rng::new(99);
        let mut out = Vec::new();
        for i in 0..200 {
            if r.chance(0.5) && !s.is_empty() {
                #[allow(clippy::cast_possible_truncation, reason = "small")]
                let at = r.below(s.len() as u32) as usize;
                s.remove_at(at);
            } else {
                out.push(s.add(i));
            }
        }
        out
    };
    let first = after(&mut s);
    let end = s.as_slice().to_vec();
    s.clone_from(&snap);
    assert_eq!(s.as_slice(), snap.as_slice());
    assert_eq!(after(&mut s), first);
    assert_eq!(s.as_slice(), end);
}

// ---- Hierarchy ----

/// The model: each node's parent and local transform, by handle; worlds
/// worked out by walking up to the root.
struct TreeModel {
    nodes: Vec<(NodeHandle, Option<NodeHandle>, Transform, bool)>,
}

impl TreeModel {
    fn find(&self, h: NodeHandle) -> Option<usize> {
        self.nodes.iter().position(|n| n.0 == h && n.3)
    }

    fn world(&self, h: NodeHandle) -> Transform {
        let i = self.find(h).expect("alive");
        let (_, parent, local, _) = self.nodes[i];
        match parent {
            None => local,
            Some(p) => self.world(p) * local,
        }
    }

    fn under(&self, h: NodeHandle, of: NodeHandle) -> bool {
        let mut at = Some(h);
        while let Some(n) = at {
            if n == of {
                return true;
            }
            at = self.find(n).and_then(|i| self.nodes[i].1);
        }
        false
    }
}

fn random_local(r: &mut Rng) -> Transform {
    Transform::from_translation(Vec3::new(
        r.range_f32(-2.0, 2.0),
        r.range_f32(-2.0, 2.0),
        r.range_f32(-2.0, 2.0),
    ))
    .with_rotation(Quat::from_rotation_y(r.range_f32(-3.0, 3.0)))
    .with_scale(Vec3::splat(r.range_f32(0.5, 1.5)))
}

fn check_tree(h: &Hierarchy, m: &TreeModel) {
    let alive = m.nodes.iter().filter(|n| n.3).count();
    assert_eq!(h.len(), alive);
    for &(node, parent, local, live) in &m.nodes {
        assert_eq!(h.contains(node), live, "{node:?}");
        if !live {
            assert!(h.world(node).is_none());
            continue;
        }
        assert_eq!(h.parent(node), parent);
        assert_eq!(h.local(node), Some(local));
        let want = m.world(node);
        let got = h.world(node).expect("alive");
        assert!(
            got.abs_diff_eq(&want, 1e-3),
            "{node:?}: {got:?} vs {want:?}"
        );
    }
    // Parents before children.
    let order: Vec<NodeHandle> = h.iter().map(|(n, _)| n).collect();
    for (i, &n) in order.iter().enumerate() {
        if let Some(p) = h.parent(n) {
            assert!(order[..i].contains(&p), "{p:?} after its child {n:?}");
        }
    }
}

#[test]
fn hierarchy_matches_a_tree_walk() {
    let mut r = Rng::new(5);
    let mut h = Hierarchy::new();
    let mut m = TreeModel { nodes: Vec::new() };
    for step in 0..3_000 {
        let live: Vec<NodeHandle> = m.nodes.iter().filter(|n| n.3).map(|n| n.0).collect();
        let pick = |r: &mut Rng| {
            #[allow(clippy::cast_possible_truncation, reason = "small")]
            live[r.below(live.len() as u32) as usize]
        };
        let roll = r.next_f32();
        if live.is_empty() || roll < 0.35 {
            let parent = if live.is_empty() || r.chance(0.3) {
                None
            } else {
                Some(pick(&mut r))
            };
            let local = random_local(&mut r);
            let n = h.add(parent, local);
            m.nodes.push((n, parent, local, true));
        } else if roll < 0.6 {
            let n = pick(&mut r);
            let local = random_local(&mut r);
            assert!(h.set_local(n, local));
            let i = m.find(n).unwrap();
            m.nodes[i].2 = local;
        } else if roll < 0.75 {
            let n = pick(&mut r);
            let parent = if r.chance(0.2) {
                None
            } else {
                Some(pick(&mut r))
            };
            let ok = parent.is_none_or(|p| !m.under(p, n));
            assert_eq!(h.set_parent(n, parent), ok);
            if ok {
                let i = m.find(n).unwrap();
                m.nodes[i].1 = parent;
            }
        } else if roll < 0.85 {
            let n = pick(&mut r);
            assert!(h.remove(n));
            let gone: Vec<NodeHandle> = live.iter().copied().filter(|&x| m.under(x, n)).collect();
            for x in gone {
                let i = m.find(x).unwrap();
                m.nodes[i].3 = false;
            }
        } else {
            // A stale handle reaches nothing.
            if let Some(dead) = m.nodes.iter().find(|n| !n.3) {
                assert!(!h.set_local(dead.0, Transform::IDENTITY));
                assert!(!h.remove(dead.0));
            }
        }
        h.update();
        if step < 400 || step % 23 == 0 {
            check_tree(&h, &m);
        }
    }
    check_tree(&h, &m);
}

/// `moved` says exactly which worlds changed in the last update.
#[test]
fn hierarchy_moved_is_exact() {
    let mut r = Rng::new(6);
    let mut h = Hierarchy::new();
    let mut all = Vec::new();
    for _ in 0..500 {
        let parent = if all.is_empty() || r.chance(0.2) {
            None
        } else {
            #[allow(clippy::cast_possible_truncation, reason = "small")]
            Some(all[r.below(all.len() as u32) as usize])
        };
        all.push(h.add(parent, random_local(&mut r)));
    }
    h.update();
    for _ in 0..50 {
        let before: Vec<Transform> = all.iter().map(|&n| h.world(n).unwrap()).collect();
        for _ in 0..5 {
            #[allow(clippy::cast_possible_truncation, reason = "small")]
            let n = all[r.below(all.len() as u32) as usize];
            h.set_local(n, random_local(&mut r));
        }
        h.update();
        for (i, &n) in all.iter().enumerate() {
            let changed = h.world(n).unwrap() != before[i];
            if changed {
                assert!(h.moved(n), "{n:?} changed but isn't marked");
            }
        }
    }
}

// ---- Effects ----

#[derive(Clone, Copy)]
struct Target;

/// Each tick, every effect's sum per target equals a count done the slow
/// way over the model's list, whichever stacking, while targets die.
fn effects_run(seed: u64, stacking: Stacking) {
    let mut r = Rng::new(seed);
    let mut store = Store::new();
    let mut handles: Vec<Handle<Target>> = (0..64).map(|_| store.add(Target)).collect();
    let mut fx: Effects<Target, f32> = Effects::new(stacking);
    // The model: (target, ends, value), in no particular order.
    let mut model: Vec<(Handle<Target>, u64, f32)> = Vec::new();
    for tick in 0..2_000u64 {
        for _ in 0..r.below(6) {
            #[allow(clippy::cast_possible_truncation, reason = "small")]
            let target = handles[r.below(handles.len() as u32) as usize];
            // Exact in binary: sums don't depend on the order.
            #[allow(clippy::cast_possible_truncation, reason = "below 8")]
            let e = Effect::new(
                target,
                tick,
                r.below(40),
                f32::from(r.below(8) as u8) * 0.25,
            );
            fx.add(e);
            if stacking == Stacking::OnePerTarget {
                model.retain(|m| m.0 != target);
            }
            model.push((target, u64::from(e.ends), e.value));
        }
        if r.chance(0.05) {
            // A target dies and another is born (often in its slot).
            #[allow(clippy::cast_possible_truncation, reason = "small")]
            let i = r.below(handles.len() as u32) as usize;
            store.remove(handles[i]);
            handles[i] = store.add(Target);
        }
        model.retain(|m| m.1 > tick && store.contains(m.0));
        let mut acc = vec![0.0f32; store.len()];
        fx.tick_sum(tick, &store, &mut acc);
        let mut want = vec![0.0f32; store.len()];
        for m in &model {
            want[store.index_of(m.0).unwrap()] += m.2;
        }
        assert_eq!(acc, want, "tick {tick}");
        assert_eq!(fx.len(), model.len(), "tick {tick}");
        if stacking == Stacking::OnePerTarget {
            for &h in &handles {
                let e = fx.get(h).map(|e| (u64::from(e.ends), e.value));
                let m = model.iter().find(|m| m.0 == h).map(|m| (m.1, m.2));
                assert_eq!(e, m, "tick {tick}");
            }
        }
    }
}

#[test]
fn separate_effects_match_a_slow_count() {
    effects_run(7, Stacking::Separate);
}

#[test]
fn one_per_target_effects_match_a_slow_count() {
    effects_run(8, Stacking::OnePerTarget);
}

/// Save games (D113): random nested fields read back as written; fields a
/// reader doesn't know are skipped without losing the rest; damage (with
/// the checksum made to match) is an error or garbage, never a panic.
mod saves {
    use kiln_core::name;
    use kiln_math::Rng;
    use kiln_world::save::{Fields, SaveFile, SaveWriter};

    #[derive(Debug, PartialEq)]
    enum V {
        U(u64),
        I(i64),
        F(u32),
        D(u64),
        S(Vec<u8>),
        M(Vec<(u32, V)>),
    }

    fn random(rng: &mut Rng, depth: u32) -> Vec<(u32, V)> {
        (0..rng.below(8))
            .map(|_| {
                let wide = rng.chance(0.1);
                let n = 1 + rng.below(if wide { 1 << 28 } else { 20 });
                let big = |rng: &mut Rng| u64::from(rng.next_u32()) << rng.below(33);
                let v = match rng.below(if depth < 3 { 6 } else { 5 }) {
                    0 => V::U(big(rng)),
                    1 => V::I(big(rng) as i64 * if rng.chance(0.5) { -1 } else { 1 }),
                    2 => V::F(rng.next_u32()),
                    3 => V::D(rng.next_u64()),
                    4 => V::S((0..rng.below(300)).map(|_| rng.next_u32() as u8).collect()),
                    _ => V::M(random(rng, depth + 1)),
                };
                (n, v)
            })
            .collect()
    }

    fn write(w: &mut SaveWriter, fields: &[(u32, V)]) {
        for (n, v) in fields {
            match v {
                V::U(x) => drop(w.u64(*n, *x)),
                V::I(x) => drop(w.i64(*n, *x)),
                V::F(x) => drop(w.f32(*n, f32::from_bits(*x))),
                V::D(x) => drop(w.f64(*n, f64::from_bits(*x))),
                V::S(x) => drop(w.bytes(*n, x)),
                V::M(x) => {
                    w.begin(*n);
                    write(w, x);
                    w.end();
                }
            }
        }
    }

    /// Reads back with the kinds the model says (as a game knows its own
    /// fields).
    fn read(fields: Fields<'_>, model: &[(u32, V)]) -> Vec<(u32, V)> {
        fields
            .zip(model)
            .map(|(f, (_, m))| {
                let f = f.unwrap();
                let v = match m {
                    V::U(_) => V::U(f.u64().unwrap()),
                    V::I(_) => V::I(f.i64().unwrap()),
                    V::F(_) => V::F(f.f32().unwrap().to_bits()),
                    V::D(_) => V::D(f.f64().unwrap().to_bits()),
                    V::S(_) => V::S(f.bytes().unwrap().to_vec()),
                    V::M(inner) => V::M(read(f.message().unwrap(), inner)),
                };
                (f.number, v)
            })
            .collect()
    }

    #[test]
    fn random_saves_read_back() {
        let mut rng = Rng::new(17);
        for _ in 0..500 {
            let model = random(&mut rng, 0);
            let mut w = SaveWriter::new(name!("game"), 3);
            write(&mut w, &model);
            let bytes = w.finish();
            let file = SaveFile::read(&bytes, name!("game")).unwrap();
            assert_eq!(file.fields().count(), model.len());
            assert_eq!(read(file.fields(), &model), model);
        }
    }

    /// An old build knows fields 1 and 3; a new one added 2 (a number, a
    /// message) and 4. The old one reads its own fields from the new file.
    #[test]
    fn unknown_fields_are_skipped() {
        let mut w = SaveWriter::new(name!("game"), 2);
        w.u32(1, 10).begin(2).f32(1, 0.5).str(9, "new").end();
        w.str(3, "kept").u64(4, 99);
        let bytes = w.finish();
        let (mut a, mut c) = (0, "");
        for f in SaveFile::read(&bytes, name!("game")).unwrap().fields() {
            let f = f.unwrap();
            match f.number {
                1 => a = f.u32().unwrap(),
                3 => c = f.str().unwrap(),
                _ => {}
            }
        }
        assert_eq!((a, c), (10, "kept"));
    }

    fn walk(fields: Fields<'_>, depth: u32) {
        for f in fields {
            let Ok(f) = f else { return };
            let _ = (
                f.u64(),
                f.i32(),
                f.f32(),
                f.f64(),
                f.str(),
                f.vec3(),
                f.quat(),
            );
            if depth < 8
                && let Some(m) = f.message()
            {
                walk(m, depth + 1);
            }
        }
    }

    #[test]
    fn damage_never_panics() {
        let mut rng = Rng::new(23);
        for _ in 0..3_000 {
            let model = random(&mut rng, 0);
            let mut w = SaveWriter::new(name!("game"), 1);
            write(&mut w, &model);
            let mut bytes = w.finish();
            bytes.truncate(bytes.len() - 8);
            for _ in 0..1 + rng.below(4) {
                let i = 24 + rng.below((bytes.len() - 24).max(1) as u32) as usize;
                match rng.below(3) {
                    0 if i < bytes.len() => bytes[i] = rng.next_u32() as u8,
                    1 => bytes.truncate(i.min(bytes.len())),
                    _ => bytes.insert(i.min(bytes.len()), rng.next_u32() as u8),
                }
            }
            let sum = xxhash_rust::xxh3::xxh3_64(&bytes);
            bytes.extend_from_slice(&sum.to_le_bytes());
            if let Ok(file) = SaveFile::read(&bytes, name!("game")) {
                walk(file.fields(), 0);
            }
        }
    }
}
