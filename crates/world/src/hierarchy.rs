//! [`Hierarchy`]: things attached to other things (a boss's turrets, a
//! weapon on a ship), their world transforms worked out parent first.

use kiln_core::{Handle, Pool};
use kiln_math::Transform;

/// What a [`NodeHandle`] names: a node of a [`Hierarchy`]. Never made;
/// only its handles exist.
#[derive(Debug)]
pub enum Node {}

/// Refers to one node of a [`Hierarchy`].
pub type NodeHandle = Handle<Node>;

/// "No parent".
const ROOT: u32 = u32::MAX;

/// Nodes with a parent: each has a transform relative to its parent
/// (`local`) and, after [`update`](Hierarchy::update), one in the world
/// (`world = parent's world * local`) (D111).
///
/// Most moving things (bullets, monsters) are not in a hierarchy: they
/// keep their own [`Transform`] and hand it to the renderer as it is. A
/// hierarchy is for the few things that are attached.
///
/// The nodes are kept in an order where a parent comes before its
/// children, so [`update`](Hierarchy::update) is one straight loop: each
/// node's parent is already done (2.8× faster than walking a tree, D111).
/// Only nodes whose own transform changed, or whose parent's did, are
/// recomputed: about 0.5 ns a node when little moved. Changing who is
/// attached to whom re-sorts the nodes, by depth, at the next update.
///
/// ```
/// use kiln_math::{Quat, Transform, Vec3};
/// use kiln_world::Hierarchy;
///
/// let mut h = Hierarchy::with_capacity(16);
/// let ship = h.add(None, Transform::from_translation(Vec3::new(10.0, 0.0, 0.0)));
/// let turret = h.add(Some(ship), Transform::from_translation(Vec3::new(0.0, 1.0, 0.0)));
/// assert_eq!(h.world(turret).unwrap().position, Vec3::new(10.0, 1.0, 0.0));
///
/// h.set_local(ship, Transform::from_translation(Vec3::new(20.0, 0.0, 0.0)));
/// h.update();
/// assert_eq!(h.world(turret).unwrap().position, Vec3::new(20.0, 1.0, 0.0));
/// assert!(h.moved(turret));
/// ```
#[derive(Debug, Default)]
pub struct Hierarchy {
    // By position: parents before their children.
    handles: Vec<NodeHandle>,
    /// The parent's position, or [`ROOT`].
    parent: Vec<u32>,
    local: Vec<Transform>,
    world: Vec<Transform>,
    /// `local` changed since the last update.
    dirty: Vec<bool>,
    /// `world` changed in the last update.
    moved: Vec<bool>,
    /// By handle slot: the node's position.
    index: Pool<u32>,
    /// A node's parent now comes after it: re-sort before the next pass.
    unsorted: bool,
    /// Scratch for re-sorting and removing, kept.
    scratch: Vec<u32>,
    scratch2: Vec<u32>,
}

impl Clone for Hierarchy {
    fn clone(&self) -> Hierarchy {
        let mut h = Hierarchy::default();
        h.clone_from(self);
        h
    }

    /// Copies `source` into this hierarchy's memory (snapshots, D113).
    fn clone_from(&mut self, s: &Hierarchy) {
        self.handles.clone_from(&s.handles);
        self.parent.clone_from(&s.parent);
        self.local.clone_from(&s.local);
        self.world.clone_from(&s.world);
        self.dirty.clone_from(&s.dirty);
        self.moved.clone_from(&s.moved);
        self.index.clone_from(&s.index);
        self.unsorted = s.unsorted;
    }
}

#[allow(clippy::cast_possible_truncation, reason = "positions are below 2^32")]
fn pos(i: usize) -> u32 {
    i as u32
}

impl Hierarchy {
    /// An empty hierarchy. Allocates as it grows.
    #[must_use]
    pub fn new() -> Hierarchy {
        Hierarchy::default()
    }

    /// An empty hierarchy with room for `n` nodes before it allocates.
    #[must_use]
    pub fn with_capacity(n: usize) -> Hierarchy {
        Hierarchy {
            handles: Vec::with_capacity(n),
            parent: Vec::with_capacity(n),
            local: Vec::with_capacity(n),
            world: Vec::with_capacity(n),
            dirty: Vec::with_capacity(n),
            moved: Vec::with_capacity(n),
            index: Pool::with_capacity(n),
            unsorted: false,
            scratch: Vec::with_capacity(n),
            scratch2: Vec::with_capacity(n),
        }
    }

    /// How many nodes there are.
    #[must_use]
    pub fn len(&self) -> usize {
        self.handles.len()
    }

    /// Whether there are none.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.handles.is_empty()
    }

    fn at(&self, node: NodeHandle) -> Option<usize> {
        self.index.get(node.cast()).map(|&p| p as usize)
    }

    /// Whether the handle reaches a node.
    #[must_use]
    pub fn contains(&self, node: NodeHandle) -> bool {
        self.index.contains(node.cast())
    }

    /// Adds a node under `parent` (or a root, with `None`), placed at
    /// `local` relative to it. Its world transform is worked out at once.
    ///
    /// # Panics
    /// If `parent` is a stale handle.
    pub fn add(&mut self, parent: Option<NodeHandle>, local: Transform) -> NodeHandle {
        let (parent_at, world) = match parent {
            None => (ROOT, local),
            Some(p) => {
                let at = self.at(p).expect("the parent node was removed");
                (pos(at), self.world[at] * local)
            }
        };
        let at = pos(self.handles.len());
        let h: NodeHandle = self.index.insert(at).cast();
        self.handles.push(h);
        self.parent.push(parent_at);
        self.local.push(local);
        self.world.push(world);
        self.dirty.push(false);
        self.moved.push(true);
        h
    }

    /// Removes a node and everything under it. `false` if the handle was
    /// stale. The order of the rest is kept.
    pub fn remove(&mut self, node: NodeHandle) -> bool {
        if !self.contains(node) {
            return false;
        }
        self.sort_if_needed();
        let start = self.at(node).expect("still there");
        // Parents come first, so one pass from the node marks everything
        // under it. `scratch[i]`: the new position, or ROOT if removed.
        let n = self.handles.len();
        let mut remap = std::mem::take(&mut self.scratch);
        remap.clear();
        remap.extend(0..pos(start));
        let mut next = pos(start);
        for i in start..n {
            let p = self.parent[i];
            let gone = i == start || (p != ROOT && remap[p as usize] == ROOT);
            if gone {
                remap.push(ROOT);
                self.index.remove(self.handles[i].cast());
            } else {
                remap.push(next);
                next += 1;
            }
        }
        let mut w = start;
        for i in start..n {
            if remap[i] == ROOT {
                continue;
            }
            self.handles[w] = self.handles[i];
            self.parent[w] = match self.parent[i] {
                ROOT => ROOT,
                p => remap[p as usize],
            };
            self.local[w] = self.local[i];
            self.world[w] = self.world[i];
            self.dirty[w] = self.dirty[i];
            self.moved[w] = self.moved[i];
            *self
                .index
                .get_mut(self.handles[w].cast())
                .expect("a kept node is live") = pos(w);
            w += 1;
        }
        self.truncate(w);
        self.scratch = remap;
        true
    }

    fn truncate(&mut self, n: usize) {
        self.handles.truncate(n);
        self.parent.truncate(n);
        self.local.truncate(n);
        self.world.truncate(n);
        self.dirty.truncate(n);
        self.moved.truncate(n);
    }

    /// Back to as new, handle generations included: the same adds after
    /// a reset give the same handles as after the first, which a game's
    /// `Game::reset`-style restart needs for replays (D57). Old handles
    /// may then name new things, so call it only when nothing keeps one.
    /// Use [`clear`](Hierarchy::clear) otherwise. Keeps the room.
    pub fn reset(&mut self) {
        self.truncate(0);
        self.index.reset();
        self.unsorted = false;
    }

    /// Removes every node. Every handle is stale afterwards.
    pub fn clear(&mut self) {
        self.truncate(0);
        self.index.clear();
        self.unsorted = false;
    }

    /// The node's transform relative to its parent.
    #[must_use]
    pub fn local(&self, node: NodeHandle) -> Option<Transform> {
        self.at(node).map(|i| self.local[i])
    }

    /// Moves a node relative to its parent; it and everything under it
    /// move in the world at the next [`update`](Hierarchy::update).
    /// `false` if the handle was stale.
    pub fn set_local(&mut self, node: NodeHandle, local: Transform) -> bool {
        let Some(i) = self.at(node) else {
            return false;
        };
        self.local[i] = local;
        self.dirty[i] = true;
        true
    }

    /// The node's transform in the world, as of the last
    /// [`update`](Hierarchy::update) (or its [`add`](Hierarchy::add)).
    #[must_use]
    pub fn world(&self, node: NodeHandle) -> Option<Transform> {
        self.at(node).map(|i| self.world[i])
    }

    /// Whether the node's world transform changed in the last
    /// [`update`](Hierarchy::update) (or it was added since): whether its
    /// instance needs writing.
    #[must_use]
    pub fn moved(&self, node: NodeHandle) -> bool {
        self.at(node).is_some_and(|i| self.moved[i])
    }

    /// The node's parent, or `None` for a root (or a stale handle).
    #[must_use]
    pub fn parent(&self, node: NodeHandle) -> Option<NodeHandle> {
        let i = self.at(node)?;
        match self.parent[i] {
            ROOT => None,
            p => Some(self.handles[p as usize]),
        }
    }

    /// Attaches a node (and everything under it) to another parent, or
    /// makes it a root with `None`. It keeps its local transform, so it
    /// moves in the world with its new parent. `false` if either handle
    /// is stale or `parent` is under `node` (a loop).
    pub fn set_parent(&mut self, node: NodeHandle, parent: Option<NodeHandle>) -> bool {
        let Some(i) = self.at(node) else {
            return false;
        };
        let new = match parent {
            None => ROOT,
            Some(p) => {
                let Some(mut up) = self.at(p) else {
                    return false;
                };
                // Walk up from the new parent: meeting `node` is a loop.
                loop {
                    if up == i {
                        return false;
                    }
                    match self.parent[up] {
                        ROOT => break,
                        q => up = q as usize,
                    }
                }
                let at = self.at(p).expect("checked");
                if at > i {
                    self.unsorted = true;
                }
                pos(at)
            }
        };
        self.parent[i] = new;
        self.dirty[i] = true;
        true
    }

    /// Works out every world transform that changed: each node whose own
    /// transform changed, and everything under it. Call once a tick,
    /// after moving things and before reading [`world`](Hierarchy::world).
    /// No allocation unless links changed since the last update.
    pub fn update(&mut self) {
        self.sort_if_needed();
        // Every array cut to one length up front: the loop then checks
        // only the parent's place.
        let n = self.handles.len();
        let (parent, local, dirty) = (&self.parent[..n], &self.local[..n], &self.dirty[..n]);
        let (world, moved) = (&mut self.world[..n], &mut self.moved[..n]);
        for i in 0..n {
            let p = parent[i];
            let m = dirty[i] || (p != ROOT && moved[p as usize]);
            moved[i] = m;
            if m {
                world[i] = if p == ROOT {
                    local[i]
                } else {
                    world[p as usize] * local[i]
                };
            }
        }
        self.dirty.fill(false);
    }

    /// Re-sorts the nodes by depth (roots, their children, theirs, ...),
    /// keeping the order within a level, if a parent came to follow its
    /// child.
    fn sort_if_needed(&mut self) {
        if !self.unsorted {
            return;
        }
        self.unsorted = false;
        let n = self.handles.len();
        // Depths, walking up (memoized; parents may come later for now).
        const UNKNOWN: u32 = u32::MAX;
        let mut depth = std::mem::take(&mut self.scratch);
        depth.clear();
        depth.resize(n, UNKNOWN);
        let mut chain = std::mem::take(&mut self.scratch2);
        for i in 0..n {
            chain.clear();
            let mut at = i;
            let mut d = loop {
                if depth[at] != UNKNOWN {
                    break depth[at];
                }
                match self.parent[at] {
                    ROOT => {
                        depth[at] = 0;
                        break 0;
                    }
                    p => {
                        chain.push(pos(at));
                        at = p as usize;
                    }
                }
            };
            for &c in chain.iter().rev() {
                d += 1;
                depth[c as usize] = d;
            }
        }
        // A counting sort by depth: `order[new] = old`.
        let levels = depth.iter().max().map_or(0, |&d| d as usize + 1);
        chain.clear();
        chain.resize(levels + 1, 0);
        for &d in &depth {
            chain[d as usize + 1] += 1;
        }
        for l in 0..levels {
            chain[l + 1] += chain[l];
        }
        let mut order = vec![0u32; n];
        let mut new_of = vec![0u32; n];
        for (old, &d) in depth.iter().enumerate() {
            let slot = &mut chain[d as usize];
            order[*slot as usize] = pos(old);
            new_of[old] = *slot;
            *slot += 1;
        }
        fn permute<X: Copy>(v: &mut [X], order: &[u32]) {
            let old = v.to_vec();
            for (new, &o) in order.iter().enumerate() {
                v[new] = old[o as usize];
            }
        }
        permute(&mut self.handles, &order);
        permute(&mut self.local, &order);
        permute(&mut self.world, &order);
        permute(&mut self.dirty, &order);
        permute(&mut self.moved, &order);
        let old_parent = self.parent.clone();
        for (new, &o) in order.iter().enumerate() {
            self.parent[new] = match old_parent[o as usize] {
                ROOT => ROOT,
                p => new_of[p as usize],
            };
            *self
                .index
                .get_mut(self.handles[new].cast())
                .expect("a node is live") = pos(new);
        }
        self.scratch = depth;
        self.scratch2 = chain;
    }

    /// Each node with its world transform, parents before children.
    pub fn iter(&self) -> impl ExactSizeIterator<Item = (NodeHandle, &Transform)> {
        self.handles.iter().copied().zip(&self.world)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kiln_math::{Quat, Vec3};

    fn at(x: f32) -> Transform {
        Transform::from_translation(Vec3::new(x, 0.0, 0.0))
    }

    #[test]
    fn worlds_follow_parents() {
        let mut h = Hierarchy::new();
        let a = h.add(None, at(1.0));
        let b = h.add(Some(a), at(10.0));
        let c = h.add(Some(b), at(100.0));
        let d = h.add(None, at(5.0));
        assert_eq!(h.world(c).unwrap().position.x, 111.0);
        h.update();
        h.update();
        assert!(!h.moved(c), "nothing changed");
        h.set_local(a, at(2.0));
        h.update();
        assert_eq!(h.world(c).unwrap().position.x, 112.0);
        assert!(h.moved(a) && h.moved(b) && h.moved(c) && !h.moved(d));
        h.set_local(
            b,
            at(10.0).with_rotation(Quat::from_rotation_z(std::f32::consts::FRAC_PI_2)),
        );
        h.update();
        let w = h.world(c).unwrap().position;
        assert!(w.abs_diff_eq(Vec3::new(12.0, 100.0, 0.0), 1e-4), "{w:?}");
        assert!(!h.moved(a));
    }

    #[test]
    fn removing_takes_the_subtree() {
        let mut h = Hierarchy::new();
        let a = h.add(None, at(1.0));
        let b = h.add(Some(a), at(1.0));
        let c = h.add(None, at(3.0));
        let d = h.add(Some(b), at(1.0));
        let e = h.add(Some(c), at(1.0));
        assert!(h.remove(b));
        assert!(!h.contains(b) && !h.contains(d));
        assert!(h.contains(a) && h.contains(c) && h.contains(e));
        assert_eq!(h.len(), 3);
        assert_eq!(h.parent(e), Some(c));
        h.set_local(c, at(10.0));
        h.update();
        assert_eq!(h.world(e).unwrap().position.x, 11.0);
        assert!(!h.remove(b));
    }

    #[test]
    fn reparenting_resorts_and_refuses_loops() {
        let mut h = Hierarchy::new();
        let a = h.add(None, at(1.0));
        let b = h.add(Some(a), at(1.0));
        let late = h.add(None, at(100.0));
        // `a` goes under a node that comes after it.
        assert!(h.set_parent(a, Some(late)));
        assert!(!h.set_parent(late, Some(b)), "a loop");
        assert!(!h.set_parent(a, Some(a)), "its own parent");
        h.update();
        assert_eq!(h.world(b).unwrap().position.x, 102.0);
        assert_eq!(h.parent(a), Some(late));
        assert_eq!(h.parent(b), Some(a));
        let order: Vec<_> = h.iter().map(|(n, _)| n).collect();
        assert_eq!(order, [late, a, b]);
        assert!(h.set_parent(a, None));
        h.update();
        assert_eq!(h.world(b).unwrap().position.x, 2.0);
    }
}
