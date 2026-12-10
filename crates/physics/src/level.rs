//! The static level (D117): its triangles sorted once into a binary
//! bounding-volume hierarchy (BVH), a tree of boxes. A query walks down
//! only the boxes it touches, like an index on a table that never
//! changes.
//!
//! Built offline by `kiln-bake` (and loaded with the game's assets), or
//! at run time with [`Level::build`] for generated maps (5–15 ms for a
//! 64–128 m map, D117). Read-only once built: many movers can use one
//! level on every thread at once.

use crate::shapes::{
    Capsule, Sphere, Triangle, closest_points_segment_triangle, ray_triangle,
    sweep_capsule_triangle, sweep_sphere_triangle,
};
use kiln_format::FormatError;
use kiln_format::level::{LevelNode, LevelTriangle};
use kiln_math::{Aabb, Vec3};

/// The deepest a level's tree goes: queries keep their path in a fixed
/// stack this deep (no allocation). The build makes a leaf of whatever
/// is left at this depth; a loaded level deeper than this is refused.
pub const MAX_DEPTH: usize = 64;

/// Triangles a leaf holds at most, unless the build runs out of depth or
/// can't split them (all their centres in one place).
pub const LEAF_SIZE: usize = 4;

/// SAH bins per axis (Wald 2007).
const BINS: usize = 16;

/// One box of the tree, 32 bytes. A leaf (`count > 0`) holds triangles
/// `first..first + count`; an inner node's children are `first` and
/// `first + 1`, side by side.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
#[repr(C)]
pub struct Node {
    /// The box's low corner.
    pub min: Vec3,
    /// Leaf: the first triangle. Inner: the left child.
    pub first: u32,
    /// The box's high corner.
    pub max: Vec3,
    /// Triangles in a leaf; 0 for an inner node.
    pub count: u32,
}

const _: () = assert!(size_of::<Node>() == 32);

/// Where a ray hit the level.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RayHit {
    /// How far along the ray, in units of its direction.
    pub t: f32,
    /// The triangle hit ([`Level::triangle`]).
    pub triangle: u32,
    /// The point hit.
    pub point: Vec3,
    /// The triangle's face normal, turned to face the ray's start.
    pub normal: Vec3,
}

/// Where a sweep first touched the level.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SweepHit {
    /// The fraction of the motion done before touching (0..=1).
    pub t: f32,
    /// The triangle touched.
    pub triangle: u32,
    /// The point touched, on the triangle.
    pub point: Vec3,
    /// From the level towards the shape, unit length: the plane the shape
    /// slides along.
    pub normal: Vec3,
}

/// A triangle near a shape ([`Level::contacts`]).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Contact {
    /// The triangle.
    pub triangle: u32,
    /// Its point nearest the shape.
    pub point: Vec3,
    /// From the level towards the shape, unit length.
    pub normal: Vec3,
    /// The gap between them: negative when the shape is inside by that
    /// much.
    pub separation: f32,
}

/// A static level: see the [module docs](self).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Level {
    nodes: Vec<Node>,
    tris: Vec<Triangle>,
    depth: u32,
}

#[derive(Clone, Copy)]
struct Bin {
    min: Vec3,
    max: Vec3,
    n: u32,
}

const EMPTY_BIN: Bin = Bin {
    min: Vec3::splat(f32::MAX),
    max: Vec3::splat(f32::MIN),
    n: 0,
};

/// Half a box's surface area: what a ray's chance of hitting it is
/// proportional to.
fn area(min: Vec3, max: Vec3) -> f32 {
    let e = max - min;
    e.x * e.y + e.y * e.z + e.z * e.x
}

#[inline(always)]
fn axis(v: Vec3, a: usize) -> f32 {
    match a {
        0 => v.x,
        1 => v.y,
        _ => v.z,
    }
}

impl Level {
    /// Builds a level from triangles: binned SAH (16 bins), leaves of up
    /// to 4 triangles, triangles stored in leaf order (D117). Triangles
    /// with a corner that isn't finite, or with no area, are left out.
    /// One thread: ~50 ms for 138,000 triangles, 5.6 ms for 15,500.
    #[must_use]
    pub fn build(triangles: &[Triangle]) -> Level {
        let src: Vec<Triangle> = triangles
            .iter()
            .filter(|t| {
                t.corners().iter().all(|c| c.is_finite())
                    && (t.b - t.a).cross(t.c - t.a).length_squared() > 0.0
            })
            .copied()
            .collect();
        let n = src.len();
        if n == 0 {
            return Level {
                nodes: vec![Node::default(); 2],
                tris: Vec::new(),
                depth: 0,
            };
        }
        assert!(n < u32::MAX as usize / 2, "{n} triangles in one level");
        #[allow(clippy::cast_possible_truncation, reason = "checked above")]
        let mut idx: Vec<u32> = (0..n as u32).collect();
        let cent: Vec<Vec3> = src.iter().map(Triangle::centroid).collect();
        let bounds: Vec<Aabb> = src.iter().map(Triangle::bounds).collect();
        let mut nodes = Vec::with_capacity(2 * n);
        // The root, and a pad so every pair of children starts on an even
        // index (a pair shares a 64-byte cache line when the array does).
        nodes.push(Node::default());
        nodes.push(Node::default());
        let mut depth = 0;
        // (node, first, count, depth)
        let mut stack = vec![(0usize, 0usize, n, 0usize)];
        while let Some((ni, first, count, d)) = stack.pop() {
            depth = depth.max(d);
            let (mut lo, mut hi) = (Vec3::splat(f32::MAX), Vec3::splat(f32::MIN));
            let (mut clo, mut chi) = (lo, hi);
            for &i in &idx[first..first + count] {
                let b = bounds[i as usize];
                lo = lo.min(b.min);
                hi = hi.max(b.max);
                clo = clo.min(cent[i as usize]);
                chi = chi.max(cent[i as usize]);
            }
            nodes[ni].min = lo;
            nodes[ni].max = hi;
            #[allow(clippy::cast_possible_truncation, reason = "checked above")]
            let make_leaf = |nodes: &mut Vec<Node>| {
                nodes[ni].first = first as u32;
                nodes[ni].count = count as u32;
            };
            if count <= 2 || d + 1 >= MAX_DEPTH {
                make_leaf(&mut nodes);
                continue;
            }
            let (best_cost, best_axis, split) =
                best_split(&idx[first..first + count], &cent, &bounds, clo, chi);
            #[allow(clippy::cast_precision_loss, reason = "a cost estimate")]
            let leaf_cost = area(lo, hi) * count as f32;
            if best_cost == f32::MAX || (best_cost >= leaf_cost && count <= LEAF_SIZE) {
                make_leaf(&mut nodes);
                continue;
            }
            let (a0, a1) = (axis(clo, best_axis), axis(chi, best_axis));
            #[allow(clippy::cast_precision_loss, reason = "16 bins")]
            let scale = BINS as f32 / (a1 - a0);
            // Partition in place.
            let (mut i, mut j) = (first, first + count);
            while i < j {
                if bin_of(axis(cent[idx[i] as usize], best_axis), a0, scale) < split {
                    i += 1;
                } else {
                    j -= 1;
                    idx.swap(i, j);
                }
            }
            let left = i - first;
            let l = nodes.len();
            nodes.push(Node::default());
            nodes.push(Node::default());
            #[allow(clippy::cast_possible_truncation, reason = "checked above")]
            {
                nodes[ni].first = l as u32;
            }
            nodes[ni].count = 0;
            stack.push((l + 1, i, count - left, d + 1));
            stack.push((l, first, left, d + 1));
        }
        let tris = idx.iter().map(|&i| src[i as usize]).collect();
        #[allow(clippy::cast_possible_truncation, reason = "under MAX_DEPTH")]
        Level {
            nodes,
            tris,
            depth: depth as u32,
        }
    }

    /// A level from baked records (`kiln_format::level`), checked: a bad
    /// file is an error, never a crash or an endless query.
    ///
    /// # Errors
    /// The records don't form a tree of at most [`MAX_DEPTH`] levels over
    /// the triangles, or a number isn't finite.
    pub fn from_records(nodes: &[LevelNode], tris: &[LevelTriangle]) -> Result<Level, FormatError> {
        let depth = kiln_format::level::check(nodes, tris, MAX_DEPTH)?;
        let v = |a: [f32; 3]| Vec3::new(a[0], a[1], a[2]);
        Ok(Level {
            nodes: nodes
                .iter()
                .map(|n| Node {
                    min: v(n.min),
                    first: n.first,
                    max: v(n.max),
                    count: n.count,
                })
                .collect(),
            tris: tris
                .iter()
                .map(|t| {
                    let c = t.corners;
                    Triangle::new(
                        Vec3::new(c[0], c[1], c[2]),
                        Vec3::new(c[3], c[4], c[5]),
                        Vec3::new(c[6], c[7], c[8]),
                    )
                })
                .collect(),
            depth,
        })
    }

    /// The level as baked records, for `kiln_format::level::write`.
    #[must_use]
    pub fn to_records(&self) -> (Vec<LevelNode>, Vec<LevelTriangle>) {
        let a = |v: Vec3| [v.x, v.y, v.z];
        (
            self.nodes
                .iter()
                .map(|n| LevelNode {
                    min: a(n.min),
                    first: n.first,
                    max: a(n.max),
                    count: n.count,
                })
                .collect(),
            self.tris
                .iter()
                .map(|t| LevelTriangle {
                    corners: [
                        t.a.x, t.a.y, t.a.z, t.b.x, t.b.y, t.b.z, t.c.x, t.c.y, t.c.z,
                    ],
                })
                .collect(),
        )
    }

    /// Its triangles, in leaf order: a triangle's index here is what hits
    /// name.
    #[must_use]
    pub fn triangles(&self) -> &[Triangle] {
        &self.tris
    }

    /// Triangle `i` (from a hit).
    ///
    /// # Panics
    /// If `i` is out of range.
    #[must_use]
    pub fn triangle(&self, i: u32) -> &Triangle {
        &self.tris[i as usize]
    }

    /// The tree's boxes.
    #[must_use]
    pub fn nodes(&self) -> &[Node] {
        &self.nodes
    }

    /// The deepest leaf's depth (the root is 0).
    #[must_use]
    pub fn depth(&self) -> u32 {
        self.depth
    }

    /// True if it has no triangles.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.tris.is_empty()
    }

    /// The box round every triangle (an empty box at the origin when
    /// there are none).
    #[must_use]
    pub fn bounds(&self) -> Aabb {
        let r = &self.nodes[0];
        if self.tris.is_empty() {
            Aabb::default()
        } else {
            Aabb {
                min: r.min,
                max: r.max,
            }
        }
    }

    /// The memory it holds, in bytes.
    #[must_use]
    pub fn memory(&self) -> usize {
        self.nodes.len() * size_of::<Node>() + self.tris.len() * size_of::<Triangle>()
    }

    /// The nearest triangle along the ray from `origin` along `dir` (any
    /// length), up to `max` (in units of `dir`). Both sides of a triangle
    /// count.
    #[must_use]
    pub fn ray(&self, origin: Vec3, dir: Vec3, max: f32) -> Option<RayHit> {
        if self.tris.is_empty() {
            return None;
        }
        let inv = Vec3::new(1.0 / dir.x, 1.0 / dir.y, 1.0 / dir.z);
        let mut best = max;
        let mut hit = u32::MAX;
        let mut stack = [(0u32, 0.0f32); MAX_DEPTH];
        let mut sp = 0;
        if slab(origin, inv, &self.nodes[0], best) == f32::MAX {
            return None;
        }
        let mut ni = 0usize;
        loop {
            let n = &self.nodes[ni];
            if n.count > 0 {
                for k in n.first..n.first + n.count {
                    if let Some(t) = ray_triangle(origin, dir, &self.tris[k as usize], best)
                        && (t < best || hit == u32::MAX)
                    {
                        best = t;
                        hit = k;
                    }
                }
            } else {
                let (a, b) = (n.first as usize, n.first as usize + 1);
                let ta = slab(origin, inv, &self.nodes[a], best);
                let tb = slab(origin, inv, &self.nodes[b], best);
                let (near, far, tn, tf) = if ta <= tb {
                    (a, b, ta, tb)
                } else {
                    (b, a, tb, ta)
                };
                if tn != f32::MAX {
                    if tf != f32::MAX {
                        #[allow(clippy::cast_possible_truncation, reason = "node indices")]
                        {
                            stack[sp] = (far as u32, tf);
                        }
                        sp += 1;
                    }
                    ni = near;
                    continue;
                }
            }
            // The next waiting box that a closer hit hasn't ruled out.
            loop {
                if sp == 0 {
                    return (hit != u32::MAX).then(|| self.ray_hit(origin, dir, best, hit));
                }
                sp -= 1;
                if stack[sp].1 <= best {
                    break;
                }
            }
            ni = stack[sp].0 as usize;
        }
    }

    fn ray_hit(&self, origin: Vec3, dir: Vec3, t: f32, k: u32) -> RayHit {
        let n = self.tris[k as usize].normal();
        RayHit {
            t,
            triangle: k,
            point: origin + dir * t,
            normal: if n.dot(dir) > 0.0 { -n } else { n },
        }
    }

    /// True if anything lies along the ray within `max`: a line of sight
    /// test, stopping at the first triangle found.
    #[must_use]
    pub fn ray_any(&self, origin: Vec3, dir: Vec3, max: f32) -> bool {
        if self.tris.is_empty() {
            return false;
        }
        let inv = Vec3::new(1.0 / dir.x, 1.0 / dir.y, 1.0 / dir.z);
        let mut stack = [0u32; MAX_DEPTH];
        let mut sp = 0;
        let mut ni = 0usize;
        if slab(origin, inv, &self.nodes[0], max) == f32::MAX {
            return false;
        }
        loop {
            let n = &self.nodes[ni];
            if n.count > 0 {
                for k in n.first..n.first + n.count {
                    if ray_triangle(origin, dir, &self.tris[k as usize], max).is_some() {
                        return true;
                    }
                }
            } else {
                let (a, b) = (n.first as usize, n.first as usize + 1);
                let ta = slab(origin, inv, &self.nodes[a], max);
                let tb = slab(origin, inv, &self.nodes[b], max);
                match (ta != f32::MAX, tb != f32::MAX) {
                    (true, true) => {
                        #[allow(clippy::cast_possible_truncation, reason = "node indices")]
                        {
                            stack[sp] = b as u32;
                        }
                        sp += 1;
                        ni = a;
                        continue;
                    }
                    (true, false) => {
                        ni = a;
                        continue;
                    }
                    (false, true) => {
                        ni = b;
                        continue;
                    }
                    (false, false) => {}
                }
            }
            if sp == 0 {
                return false;
            }
            sp -= 1;
            ni = stack[sp] as usize;
        }
    }

    /// Calls `f` with every triangle whose box touches the box `lo`..`hi`,
    /// in tree order (the same order every time).
    #[inline]
    pub fn for_each_in_box(&self, lo: Vec3, hi: Vec3, mut f: impl FnMut(u32, &Triangle)) {
        if self.tris.is_empty() {
            return;
        }
        let mut stack = [0u32; MAX_DEPTH];
        let mut sp = 0;
        let mut ni = 0usize;
        loop {
            let n = &self.nodes[ni];
            let touches = n.min.x <= hi.x
                && n.max.x >= lo.x
                && n.min.y <= hi.y
                && n.max.y >= lo.y
                && n.min.z <= hi.z
                && n.max.z >= lo.z;
            if touches {
                if n.count > 0 {
                    for k in n.first..n.first + n.count {
                        let t = &self.tris[k as usize];
                        let (a, b) = (t.a.min(t.b).min(t.c), t.a.max(t.b).max(t.c));
                        if a.x <= hi.x
                            && b.x >= lo.x
                            && a.y <= hi.y
                            && b.y >= lo.y
                            && a.z <= hi.z
                            && b.z >= lo.z
                        {
                            f(k, t);
                        }
                    }
                } else {
                    stack[sp] = n.first + 1;
                    sp += 1;
                    ni = n.first as usize;
                    continue;
                }
            }
            if sp == 0 {
                return;
            }
            sp -= 1;
            ni = stack[sp] as usize;
        }
    }

    /// Every triangle whose box touches `b`, pushed onto `out` in tree
    /// order.
    pub fn query(&self, b: Aabb, out: &mut Vec<u32>) {
        self.for_each_in_box(b.min, b.max, |k, _| out.push(k));
    }

    /// The first triangle a capsule moving by `d` touches (D118). Ties go
    /// to the first in tree order.
    #[must_use]
    pub fn sweep_capsule(&self, c: &Capsule, d: Vec3) -> Option<SweepHit> {
        let b = c.bounds();
        let (lo, hi) = (b.min.min(b.min + d), b.max.max(b.max + d));
        let mut best: Option<(f32, u32)> = None;
        self.for_each_in_box(lo, hi, |k, t| {
            if let Some(tt) = sweep_capsule_triangle(c, d, t)
                && best.is_none_or(|b| tt < b.0)
            {
                best = Some((tt, k));
            }
        });
        let (t, k) = best?;
        let moved = c.translated(d * t);
        let (_, on_seg, on_tri) =
            closest_points_segment_triangle(moved.a, moved.b, &self.tris[k as usize]);
        Some(SweepHit {
            t,
            triangle: k,
            point: on_tri,
            normal: self.away(k, on_seg, on_tri, moved.center(), d),
        })
    }

    /// The first triangle a sphere moving by `d` touches.
    #[must_use]
    pub fn sweep_sphere(&self, s: Sphere, d: Vec3) -> Option<SweepHit> {
        let b = s.bounds();
        let (lo, hi) = (b.min.min(b.min + d), b.max.max(b.max + d));
        let mut best: Option<(f32, u32)> = None;
        self.for_each_in_box(lo, hi, |k, t| {
            if let Some(tt) = sweep_sphere_triangle(s, d, t)
                && best.is_none_or(|b| tt < b.0)
            {
                best = Some((tt, k));
            }
        });
        let (t, k) = best?;
        let c = s.center + d * t;
        let q = self.tris[k as usize].closest_point(c);
        Some(SweepHit {
            t,
            triangle: k,
            point: q,
            normal: self.away(k, c, q, c, d),
        })
    }

    /// The unit direction from the level's point `q` to the shape's point
    /// `p`; if they coincide, the face normal turned towards `center` (or
    /// against the motion).
    fn away(&self, k: u32, p: Vec3, q: Vec3, center: Vec3, d: Vec3) -> Vec3 {
        let v = p - q;
        let l2 = v.length_squared();
        if l2 > 1e-12 {
            return v * (1.0 / l2.sqrt());
        }
        let t = &self.tris[k as usize];
        let n = t.normal();
        let side = (center - t.a).dot(n);
        if side > 0.0 || (side == 0.0 && d.dot(n) < 0.0) {
            n
        } else {
            -n
        }
    }

    /// Every triangle within `margin` of the capsule, pushed onto `out`
    /// in tree order: the planes a character touches (D119).
    pub fn contacts(&self, c: &Capsule, margin: f32, out: &mut Vec<Contact>) {
        let b = c.bounds();
        let m = Vec3::splat(margin);
        let reach = c.radius + margin;
        let center = c.center();
        self.for_each_in_box(b.min - m, b.max + m, |k, t| {
            let (d2, on_seg, on_tri) = closest_points_segment_triangle(c.a, c.b, t);
            if d2 < reach * reach {
                out.push(Contact {
                    triangle: k,
                    point: on_tri,
                    normal: self.away(k, on_seg, on_tri, center, Vec3::ZERO),
                    separation: d2.sqrt() - c.radius,
                });
            }
        });
    }

    /// The deepest place the capsule is inside the level: the contact
    /// with the most negative separation, if any is below `-tolerance`.
    #[must_use]
    pub fn deepest(&self, c: &Capsule, tolerance: f32) -> Option<Contact> {
        let b = c.bounds();
        let center = c.center();
        let mut best: Option<Contact> = None;
        let limit = c.radius - tolerance;
        if limit <= 0.0 {
            return None;
        }
        self.for_each_in_box(b.min, b.max, |k, t| {
            let (d2, on_seg, on_tri) = closest_points_segment_triangle(c.a, c.b, t);
            if d2 < limit * limit {
                let sep = d2.sqrt() - c.radius;
                if best.is_none_or(|b| sep < b.separation) {
                    best = Some(Contact {
                        triangle: k,
                        point: on_tri,
                        normal: self.away(k, on_seg, on_tri, center, Vec3::ZERO),
                        separation: sep,
                    });
                }
            }
        });
        best
    }

    /// True if the capsule overlaps any triangle.
    #[must_use]
    pub fn overlaps_capsule(&self, c: &Capsule) -> bool {
        let b = c.bounds();
        let mut any = false;
        self.for_each_in_box(b.min, b.max, |_, t| {
            any = any || c.overlaps_triangle(t);
        });
        any
    }

    /// True if the sphere overlaps any triangle.
    #[must_use]
    pub fn overlaps_sphere(&self, s: Sphere) -> bool {
        let b = s.bounds();
        let mut any = false;
        self.for_each_in_box(b.min, b.max, |_, t| {
            any = any || s.overlaps_triangle(t);
        });
        any
    }
}

/// The best SAH split of these triangles over the three axes: (cost,
/// axis, bin index the right side starts at), or a cost of `f32::MAX`.
fn best_split(
    idx: &[u32],
    cent: &[Vec3],
    bounds: &[Aabb],
    clo: Vec3,
    chi: Vec3,
) -> (f32, usize, usize) {
    let mut best = (f32::MAX, 0usize, 0usize);
    for ax in 0..3 {
        let (a0, a1) = (axis(clo, ax), axis(chi, ax));
        if a1 <= a0 {
            continue;
        }
        #[allow(clippy::cast_precision_loss, reason = "16 bins")]
        let scale = BINS as f32 / (a1 - a0);
        let mut bins = [EMPTY_BIN; BINS];
        for &i in idx {
            let b = &mut bins[bin_of(axis(cent[i as usize], ax), a0, scale)];
            b.n += 1;
            b.min = b.min.min(bounds[i as usize].min);
            b.max = b.max.max(bounds[i as usize].max);
        }
        let mut left = [0.0f32; BINS];
        let mut lcount = [0u32; BINS];
        let (mut l0, mut l1, mut ln) = (Vec3::splat(f32::MAX), Vec3::splat(f32::MIN), 0);
        for k in 0..BINS - 1 {
            ln += bins[k].n;
            l0 = l0.min(bins[k].min);
            l1 = l1.max(bins[k].max);
            left[k] = if ln > 0 { area(l0, l1) } else { 0.0 };
            lcount[k] = ln;
        }
        let (mut r0, mut r1, mut rn) = (Vec3::splat(f32::MAX), Vec3::splat(f32::MIN), 0);
        for k in (1..BINS).rev() {
            rn += bins[k].n;
            r0 = r0.min(bins[k].min);
            r1 = r1.max(bins[k].max);
            if lcount[k - 1] == 0 || rn == 0 {
                continue;
            }
            #[allow(clippy::cast_precision_loss, reason = "a cost estimate")]
            let cost = left[k - 1] * lcount[k - 1] as f32 + area(r0, r1) * rn as f32;
            if cost < best.0 {
                best = (cost, ax, k);
            }
        }
    }
    best
}

#[inline(always)]
fn bin_of(c: f32, a0: f32, scale: f32) -> usize {
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "clamped"
    )]
    let b = ((c - a0) * scale) as usize;
    b.min(BINS - 1)
}

/// Where a ray enters a node's box, or `f32::MAX` for a miss.
#[inline(always)]
fn slab(o: Vec3, inv: Vec3, n: &Node, max: f32) -> f32 {
    let (tx0, tx1) = ((n.min.x - o.x) * inv.x, (n.max.x - o.x) * inv.x);
    let (ty0, ty1) = ((n.min.y - o.y) * inv.y, (n.max.y - o.y) * inv.y);
    let (tz0, tz1) = ((n.min.z - o.z) * inv.z, (n.max.z - o.z) * inv.z);
    let tmin = tx0.min(tx1).max(ty0.min(ty1)).max(tz0.min(tz1)).max(0.0);
    let tmax = tx0.max(tx1).min(ty0.max(ty1)).min(tz0.max(tz1)).min(max);
    if tmin <= tmax { tmin } else { f32::MAX }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kiln_math::Rng;

    fn soup(n: usize, seed: u64) -> Vec<Triangle> {
        let mut rng = Rng::new(seed);
        (0..n)
            .map(|_| {
                let c = Vec3::new(
                    rng.range_f32(-20.0, 20.0),
                    rng.range_f32(-5.0, 5.0),
                    rng.range_f32(-20.0, 20.0),
                );
                let mut p = || {
                    c + Vec3::new(
                        rng.range_f32(-1.5, 1.5),
                        rng.range_f32(-1.5, 1.5),
                        rng.range_f32(-1.5, 1.5),
                    )
                };
                Triangle::new(p(), p(), p())
            })
            .collect()
    }

    #[test]
    fn rays_match_brute_force() {
        let tris = soup(2000, 1);
        let level = Level::build(&tris);
        assert!(level.depth() < MAX_DEPTH as u32);
        let mut rng = Rng::new(2);
        for _ in 0..500 {
            let o = Vec3::new(
                rng.range_f32(-25.0, 25.0),
                rng.range_f32(-8.0, 8.0),
                rng.range_f32(-25.0, 25.0),
            );
            let d = Vec3::new(
                rng.range_f32(-1.0, 1.0),
                rng.range_f32(-1.0, 1.0),
                rng.range_f32(-1.0, 1.0),
            );
            let want = tris
                .iter()
                .filter_map(|t| ray_triangle(o, d, t, 30.0))
                .fold(None, |b: Option<f32>, t| Some(b.map_or(t, |b| b.min(t))));
            let got = level.ray(o, d, 30.0).map(|h| h.t);
            assert_eq!(got, want);
            assert_eq!(level.ray_any(o, d, 30.0), want.is_some());
        }
    }

    #[test]
    fn records_round_trip_and_bad_ones_are_refused() {
        let level = Level::build(&soup(300, 3));
        let (nodes, tris) = level.to_records();
        assert_eq!(Level::from_records(&nodes, &tris).unwrap(), level);
        // A child pointing back at the root: a loop.
        let mut bad = nodes.clone();
        let inner = bad.iter().position(|n| n.count == 0).unwrap();
        bad[inner].first = 0;
        assert!(Level::from_records(&bad, &tris).is_err());
        // A leaf past the triangles.
        let mut bad = nodes.clone();
        let leaf = bad.iter().position(|n| n.count > 0).unwrap();
        bad[leaf].first = u32::MAX - 1;
        assert!(Level::from_records(&bad, &tris).is_err());
        // Empty is fine.
        let empty = Level::build(&[]);
        assert!(empty.ray(Vec3::ZERO, Vec3::X, 10.0).is_none());
        let (n, t) = empty.to_records();
        assert!(Level::from_records(&n, &t).unwrap().is_empty());
    }

    #[test]
    fn degenerate_input_stays_shallow() {
        // Every centre in one place: no split possible, one leaf.
        let t = Triangle::new(Vec3::ZERO, Vec3::X, Vec3::Z);
        let level = Level::build(&vec![t; 100]);
        assert_eq!(level.depth(), 0);
        assert!(
            level
                .ray(Vec3::new(0.2, 1.0, 0.2), Vec3::NEG_Y, 2.0)
                .is_some()
        );
        // Bad triangles are left out.
        let nan = Triangle::new(Vec3::splat(f32::NAN), Vec3::X, Vec3::Z);
        let flat = Triangle::new(Vec3::ZERO, Vec3::X, Vec3::X * 2.0);
        assert!(Level::build(&[nan, flat]).is_empty());
    }
}
