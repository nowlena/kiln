//! Shapes and the exact tests between them (D118): overlaps, closest
//! points, rays and sweeps.
//!
//! Every test is plain arithmetic (`+ − × ÷` and `sqrt`, D121): no
//! iteration, no tolerances that depend on the machine, so the same
//! inputs give the same bits everywhere.
//!
//! **Rays and sweeps** share one convention: a ray goes from `origin`
//! along `dir` (any length), and the answer is `t`, the hit point being
//! `origin + dir * t`, with `0 <= t <= max`. With a unit `dir`, `t` is a
//! distance; a sweep passes the whole motion as `dir` and `max = 1`, so
//! `t` is the fraction of the motion done before touching. A ray or sweep
//! that **starts inside** a shape hits at 0 if it moves further in, and
//! doesn't hit if it moves out: a sweep can always leave an overlap.

use kiln_math::{Aabb, Quat, Vec3};

/// Below this a squared length or a determinant counts as zero.
const EPS: f32 = 1e-12;

/// A ball: everything within `radius` of `center`. On the ground plane
/// it is a circle (D118).
#[derive(Clone, Copy, Debug, PartialEq, Default)]
pub struct Sphere {
    /// The middle.
    pub center: Vec3,
    /// How far it reaches.
    pub radius: f32,
}

/// Everything within `radius` of the segment from `a` to `b`: a cylinder
/// with round ends, the usual shape for characters and monsters.
#[derive(Clone, Copy, Debug, PartialEq, Default)]
pub struct Capsule {
    /// One end of the core segment.
    pub a: Vec3,
    /// The other end.
    pub b: Vec3,
    /// How far it reaches from the segment.
    pub radius: f32,
}

/// A box turned by `rotation`: its corners are `center +
/// rotation * (±half_extents)`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Obb {
    /// The middle.
    pub center: Vec3,
    /// Half its size along its own axes.
    pub half_extents: Vec3,
    /// Its turn from the world's axes.
    pub rotation: Quat,
}

/// A triangle of a static level. Its face points the way `(b − a) ×
/// (c − a)` does (counter-clockwise seen from the front), but every test
/// here treats both sides alike.
#[derive(Clone, Copy, Debug, PartialEq, Default)]
#[repr(C)]
pub struct Triangle {
    /// A corner.
    pub a: Vec3,
    /// A corner.
    pub b: Vec3,
    /// A corner.
    pub c: Vec3,
}

const _: () = assert!(size_of::<Triangle>() == 36);

impl Sphere {
    /// A sphere from its middle and reach.
    #[inline]
    #[must_use]
    pub const fn new(center: Vec3, radius: f32) -> Sphere {
        Sphere { center, radius }
    }

    /// The box round it.
    #[inline]
    #[must_use]
    pub fn bounds(self) -> Aabb {
        let r = Vec3::splat(self.radius);
        Aabb {
            min: self.center - r,
            max: self.center + r,
        }
    }

    /// True if the two overlap (touching doesn't count).
    #[inline]
    #[must_use]
    pub fn overlaps_sphere(self, o: Sphere) -> bool {
        let rr = self.radius + o.radius;
        (self.center - o.center).length_squared() < rr * rr
    }

    /// True if it overlaps the capsule.
    #[inline]
    #[must_use]
    pub fn overlaps_capsule(self, o: Capsule) -> bool {
        let (_, q) = closest_point_segment(self.center, o.a, o.b);
        let rr = self.radius + o.radius;
        (self.center - q).length_squared() < rr * rr
    }

    /// True if it overlaps the box.
    #[inline]
    #[must_use]
    pub fn overlaps_obb(self, o: &Obb) -> bool {
        let q = o.closest_point(self.center);
        (self.center - q).length_squared() < self.radius * self.radius
    }

    /// True if it overlaps the triangle.
    #[inline]
    #[must_use]
    pub fn overlaps_triangle(self, t: &Triangle) -> bool {
        let q = t.closest_point(self.center);
        (self.center - q).length_squared() < self.radius * self.radius
    }
}

impl Capsule {
    /// A capsule from its core segment and reach.
    #[inline]
    #[must_use]
    pub const fn new(a: Vec3, b: Vec3, radius: f32) -> Capsule {
        Capsule { a, b, radius }
    }

    /// An upright capsule: its core goes from `half_height` below
    /// `center` to `half_height` above. Its whole height is `2 *
    /// (half_height + radius)`.
    #[inline]
    #[must_use]
    pub fn upright(center: Vec3, half_height: f32, radius: f32) -> Capsule {
        let h = Vec3::new(0.0, half_height, 0.0);
        Capsule {
            a: center - h,
            b: center + h,
            radius,
        }
    }

    /// The same capsule moved by `d`.
    #[inline]
    #[must_use]
    pub fn translated(self, d: Vec3) -> Capsule {
        Capsule {
            a: self.a + d,
            b: self.b + d,
            radius: self.radius,
        }
    }

    /// The middle of its core.
    #[inline]
    #[must_use]
    pub fn center(self) -> Vec3 {
        (self.a + self.b) * 0.5
    }

    /// The box round it.
    #[inline]
    #[must_use]
    pub fn bounds(self) -> Aabb {
        let r = Vec3::splat(self.radius);
        Aabb {
            min: self.a.min(self.b) - r,
            max: self.a.max(self.b) + r,
        }
    }

    /// True if the two overlap.
    #[inline]
    #[must_use]
    pub fn overlaps_capsule(self, o: Capsule) -> bool {
        let p = closest_points_segments(self.a, self.b, o.a, o.b);
        let rr = self.radius + o.radius;
        (p.2 - p.3).length_squared() < rr * rr
    }

    /// True if it overlaps the box.
    #[must_use]
    pub fn overlaps_obb(self, o: &Obb) -> bool {
        segment_obb_distance_squared(self.a, self.b, o) < self.radius * self.radius
    }

    /// True if it overlaps the triangle.
    #[inline]
    #[must_use]
    pub fn overlaps_triangle(self, t: &Triangle) -> bool {
        closest_points_segment_triangle(self.a, self.b, t).0 < self.radius * self.radius
    }
}

impl Obb {
    /// A box from its middle, half-size and turn.
    #[inline]
    #[must_use]
    pub const fn new(center: Vec3, half_extents: Vec3, rotation: Quat) -> Obb {
        Obb {
            center,
            half_extents,
            rotation,
        }
    }

    /// A box that isn't turned.
    #[inline]
    #[must_use]
    pub fn from_aabb(b: Aabb) -> Obb {
        Obb::new(b.center(), b.half_extents(), Quat::IDENTITY)
    }

    /// Its three axes in the world: where its X, Y and Z point.
    #[inline]
    #[must_use]
    pub fn axes(&self) -> [Vec3; 3] {
        [
            self.rotation.mul_vec3(Vec3::X),
            self.rotation.mul_vec3(Vec3::Y),
            self.rotation.mul_vec3(Vec3::Z),
        ]
    }

    /// A world point in the box's own space (its middle at the origin,
    /// its axes the world's).
    #[inline]
    #[must_use]
    pub fn to_local(&self, p: Vec3) -> Vec3 {
        self.rotation.conjugate().mul_vec3(p - self.center)
    }

    /// The point in (or on) the box closest to `p`.
    #[inline]
    #[must_use]
    pub fn closest_point(&self, p: Vec3) -> Vec3 {
        let h = self.half_extents;
        let l = self.to_local(p).max(-h).min(h);
        self.center + self.rotation.mul_vec3(l)
    }

    /// The box round it.
    #[must_use]
    pub fn bounds(&self) -> Aabb {
        let [x, y, z] = self.axes();
        let h = self.half_extents;
        let e = (x * h.x).abs() + (y * h.y).abs() + (z * h.z).abs();
        Aabb {
            min: self.center - e,
            max: self.center + e,
        }
    }

    /// True if the two boxes overlap: the separating-axis test over the
    /// 15 axes that can part two boxes (Ericson, *Real-Time Collision
    /// Detection*, 4.4.1).
    #[must_use]
    pub fn overlaps_obb(&self, o: &Obb) -> bool {
        let a = self.axes();
        let b = o.axes();
        let (ea, eb) = (
            [
                self.half_extents.x,
                self.half_extents.y,
                self.half_extents.z,
            ],
            [o.half_extents.x, o.half_extents.y, o.half_extents.z],
        );
        // The rotation from b's frame into a's, and its absolute value
        // (plus a little, so parallel edges don't make a zero axis).
        let mut r = [[0.0f32; 3]; 3];
        let mut abs_r = [[0.0f32; 3]; 3];
        for i in 0..3 {
            for j in 0..3 {
                r[i][j] = a[i].dot(b[j]);
                abs_r[i][j] = r[i][j].abs() + 1e-6;
            }
        }
        let d = o.center - self.center;
        let t = [d.dot(a[0]), d.dot(a[1]), d.dot(a[2])];
        for i in 0..3 {
            let rb = eb[0] * abs_r[i][0] + eb[1] * abs_r[i][1] + eb[2] * abs_r[i][2];
            if t[i].abs() > ea[i] + rb {
                return false;
            }
        }
        for j in 0..3 {
            let ra = ea[0] * abs_r[0][j] + ea[1] * abs_r[1][j] + ea[2] * abs_r[2][j];
            let tj = t[0] * r[0][j] + t[1] * r[1][j] + t[2] * r[2][j];
            if tj.abs() > ra + eb[j] {
                return false;
            }
        }
        for i in 0..3 {
            let (i1, i2) = ((i + 1) % 3, (i + 2) % 3);
            for j in 0..3 {
                let (j1, j2) = ((j + 1) % 3, (j + 2) % 3);
                let ra = ea[i1] * abs_r[i2][j] + ea[i2] * abs_r[i1][j];
                let rb = eb[j1] * abs_r[i][j2] + eb[j2] * abs_r[i][j1];
                let tt = t[i2] * r[i1][j] - t[i1] * r[i2][j];
                if tt.abs() > ra + rb {
                    return false;
                }
            }
        }
        true
    }
}

impl Triangle {
    /// A triangle from its corners.
    #[inline]
    #[must_use]
    pub const fn new(a: Vec3, b: Vec3, c: Vec3) -> Triangle {
        Triangle { a, b, c }
    }

    /// Its corners in order.
    #[inline]
    #[must_use]
    pub const fn corners(&self) -> [Vec3; 3] {
        [self.a, self.b, self.c]
    }

    /// The unit normal of its face (zero for a degenerate triangle).
    #[inline]
    #[must_use]
    pub fn normal(&self) -> Vec3 {
        (self.b - self.a).cross(self.c - self.a).normalize_or_zero()
    }

    /// The box round it.
    #[inline]
    #[must_use]
    pub fn bounds(&self) -> Aabb {
        Aabb {
            min: self.a.min(self.b).min(self.c),
            max: self.a.max(self.b).max(self.c),
        }
    }

    /// The average of its corners.
    #[inline]
    #[must_use]
    pub fn centroid(&self) -> Vec3 {
        (self.a + self.b + self.c) * (1.0 / 3.0)
    }

    /// The point on the triangle closest to `p` (Ericson 5.1.5).
    #[must_use]
    pub fn closest_point(&self, p: Vec3) -> Vec3 {
        let (a, b, c) = (self.a, self.b, self.c);
        let (ab, ac, ap) = (b - a, c - a, p - a);
        let (d1, d2) = (ab.dot(ap), ac.dot(ap));
        if d1 <= 0.0 && d2 <= 0.0 {
            return a;
        }
        let bp = p - b;
        let (d3, d4) = (ab.dot(bp), ac.dot(bp));
        if d3 >= 0.0 && d4 <= d3 {
            return b;
        }
        let vc = d1 * d4 - d3 * d2;
        if vc <= 0.0 && d1 >= 0.0 && d3 <= 0.0 {
            return a + ab * (d1 / (d1 - d3));
        }
        let cp = p - c;
        let (d5, d6) = (ab.dot(cp), ac.dot(cp));
        if d6 >= 0.0 && d5 <= d6 {
            return c;
        }
        let vb = d5 * d2 - d1 * d6;
        if vb <= 0.0 && d2 >= 0.0 && d6 <= 0.0 {
            return a + ac * (d2 / (d2 - d6));
        }
        let va = d3 * d6 - d5 * d4;
        if va <= 0.0 && (d4 - d3) >= 0.0 && (d5 - d6) >= 0.0 {
            return b + (c - b) * ((d4 - d3) / ((d4 - d3) + (d5 - d6)));
        }
        let den = va + vb + vc;
        if den.abs() <= EPS {
            // Degenerate (a line or a point): the nearest of its edges.
            let mut best = a;
            for (s, e) in [(a, b), (b, c), (c, a)] {
                let (_, q) = closest_point_segment(p, s, e);
                if (q - p).length_squared() < (best - p).length_squared() {
                    best = q;
                }
            }
            return best;
        }
        let den = 1.0 / den;
        a + ab * (vb * den) + ac * (vc * den)
    }
}

// ---------------------------------------------------------------- closest points

/// The point on the segment `a`–`b` closest to `p`, and how far along it
/// is (0 at `a`, 1 at `b`).
#[inline]
#[must_use]
pub fn closest_point_segment(p: Vec3, a: Vec3, b: Vec3) -> (f32, Vec3) {
    let ab = b - a;
    let len2 = ab.dot(ab);
    if len2 <= EPS {
        return (0.0, a);
    }
    let t = ((p - a).dot(ab) / len2).clamp(0.0, 1.0);
    (t, a + ab * t)
}

/// The closest points of the segments `p1`–`q1` and `p2`–`q2` (Ericson
/// 5.1.9): `(s, t, c1, c2)` with `c1 = p1 + (q1 − p1) s` and
/// `c2 = p2 + (q2 − p2) t`.
#[must_use]
pub fn closest_points_segments(p1: Vec3, q1: Vec3, p2: Vec3, q2: Vec3) -> (f32, f32, Vec3, Vec3) {
    let (d1, d2, r) = (q1 - p1, q2 - p2, p1 - p2);
    let (a, e, f) = (d1.dot(d1), d2.dot(d2), d2.dot(r));
    if a <= EPS && e <= EPS {
        return (0.0, 0.0, p1, p2);
    }
    let (s, t);
    if a <= EPS {
        s = 0.0;
        t = (f / e).clamp(0.0, 1.0);
    } else {
        let c = d1.dot(r);
        if e <= EPS {
            t = 0.0;
            s = (-c / a).clamp(0.0, 1.0);
        } else {
            let b = d1.dot(d2);
            let den = a * e - b * b;
            let mut ss = if den > EPS * a * e {
                ((b * f - c * e) / den).clamp(0.0, 1.0)
            } else {
                0.0
            };
            let mut tt = (b * ss + f) / e;
            if tt < 0.0 {
                tt = 0.0;
                ss = (-c / a).clamp(0.0, 1.0);
            } else if tt > 1.0 {
                tt = 1.0;
                ss = ((b - c) / a).clamp(0.0, 1.0);
            }
            s = ss;
            t = tt;
        }
    }
    (s, t, p1 + d1 * s, p2 + d2 * t)
}

/// The closest points of a segment and a triangle: `(distance squared,
/// on the segment, on the triangle)`. A segment through the triangle has
/// distance 0 at the crossing.
#[must_use]
pub fn closest_points_segment_triangle(a: Vec3, b: Vec3, t: &Triangle) -> (f32, Vec3, Vec3) {
    let d = b - a;
    if let Some(s) = ray_triangle(a, d, t, 1.0) {
        let p = a + d * s;
        return (0.0, p, p);
    }
    let pa = t.closest_point(a);
    let mut best = ((a - pa).length_squared(), a, pa);
    let pb = t.closest_point(b);
    let db = (b - pb).length_squared();
    if db < best.0 {
        best = (db, b, pb);
    }
    for (e0, e1) in [(t.a, t.b), (t.b, t.c), (t.c, t.a)] {
        let (_, _, c1, c2) = closest_points_segments(a, b, e0, e1);
        let dd = (c1 - c2).length_squared();
        if dd < best.0 {
            best = (dd, c1, c2);
        }
    }
    best
}

/// The squared distance from the segment `a`–`b` to the box (0 if they
/// meet). Exact: the distance along the segment is a piecewise quadratic,
/// minimized on each piece between the places where the segment crosses
/// a face's plane.
#[must_use]
pub fn segment_obb_distance_squared(a: Vec3, b: Vec3, o: &Obb) -> f32 {
    let p0 = o.to_local(a);
    let u = o.to_local(b) - p0;
    let h = [o.half_extents.x, o.half_extents.y, o.half_extents.z];
    let p = [p0.x, p0.y, p0.z];
    let d = [u.x, u.y, u.z];
    // Where the distance's formula changes: t = 0, 1, and each crossing.
    let mut ts = [0.0f32; 8];
    ts[1] = 1.0;
    let mut n = 2;
    for i in 0..3 {
        if d[i] != 0.0 {
            for side in [-h[i], h[i]] {
                let t = (side - p[i]) / d[i];
                if t > 0.0 && t < 1.0 {
                    ts[n] = t;
                    n += 1;
                }
            }
        }
    }
    let ts = &mut ts[..n];
    // Insertion sort: at most 8 values.
    for i in 1..ts.len() {
        let mut j = i;
        while j > 0 && ts[j - 1] > ts[j] {
            ts.swap(j - 1, j);
            j -= 1;
        }
    }
    let dist2 = |t: f32| {
        let mut s = 0.0;
        for i in 0..3 {
            let x = p[i] + d[i] * t;
            let e = if x > h[i] {
                x - h[i]
            } else if x < -h[i] {
                x + h[i]
            } else {
                0.0
            };
            s += e * e;
        }
        s
    };
    let mut best = dist2(0.0).min(dist2(1.0));
    for w in ts.windows(2) {
        let (t0, t1) = (w[0], w[1]);
        let mid = (t0 + t1) * 0.5;
        // On this piece each axis is above, below or inside its slab:
        // the sum is A t² + B t + C.
        let (mut qa, mut qb) = (0.0f32, 0.0f32);
        for i in 0..3 {
            let x = p[i] + d[i] * mid;
            let off = if x > h[i] {
                p[i] - h[i]
            } else if x < -h[i] {
                p[i] + h[i]
            } else {
                continue;
            };
            qa += d[i] * d[i];
            qb += 2.0 * d[i] * off;
        }
        if qa > 0.0 {
            let t = (-qb / (2.0 * qa)).clamp(t0, t1);
            best = best.min(dist2(t));
        }
    }
    best
}

// ---------------------------------------------------------------- rays

/// Where a ray meets a triangle, from either side (Möller–Trumbore).
#[must_use]
pub fn ray_triangle(origin: Vec3, dir: Vec3, t: &Triangle, max: f32) -> Option<f32> {
    let e1 = t.b - t.a;
    let e2 = t.c - t.a;
    let p = dir.cross(e2);
    let det = e1.dot(p);
    // Parallel (or degenerate): compared with the lengths involved, so
    // the test doesn't depend on units.
    if det * det <= EPS * e1.length_squared() * e2.length_squared() * dir.length_squared()
        || det == 0.0
    {
        return None;
    }
    let inv = 1.0 / det;
    let s = origin - t.a;
    let u = s.dot(p) * inv;
    if !(0.0..=1.0).contains(&u) {
        return None;
    }
    let q = s.cross(e1);
    let v = dir.dot(q) * inv;
    if v < 0.0 || u + v > 1.0 {
        return None;
    }
    let dist = e2.dot(q) * inv;
    (dist >= 0.0 && dist <= max).then_some(dist)
}

/// Where a ray enters a sphere of `radius` round `center`.
#[must_use]
pub fn ray_sphere(origin: Vec3, dir: Vec3, center: Vec3, radius: f32, max: f32) -> Option<f32> {
    let m = origin - center;
    let b = m.dot(dir);
    let c = m.dot(m) - radius * radius;
    if c > 0.0 && b > 0.0 {
        return None;
    }
    if c <= 0.0 {
        // Inside: a hit at 0 only when moving further in.
        return (b < 0.0).then_some(0.0);
    }
    let a = dir.dot(dir);
    if a <= EPS {
        return None;
    }
    let disc = b * b - a * c;
    if disc < 0.0 {
        return None;
    }
    let t = (-b - disc.sqrt()) / a;
    (t <= max).then_some(t.max(0.0))
}

/// Where a ray enters a capsule.
#[must_use]
pub fn ray_capsule(origin: Vec3, dir: Vec3, c: &Capsule, max: f32) -> Option<f32> {
    let (p, q, r) = (c.a, c.b, c.radius);
    // The infinite cylinder round the axis, kept to the axis's span.
    let ax = q - p;
    let aa = ax.dot(ax);
    let m = origin - p;
    let (md, nd, mn) = (m.dot(ax), dir.dot(ax), m.dot(dir));
    let dd = dir.dot(dir);
    let a = dd * aa - nd * nd;
    let k = m.dot(m) - r * r;
    let cc = aa * k - md * md;
    let mut best: Option<f32> = None;
    if aa > EPS && a > EPS * dd * aa {
        let b = aa * mn - nd * md;
        if cc <= 0.0 {
            // Inside the infinite cylinder: only an inward move counts.
            if md >= 0.0 && md <= aa && b < 0.0 {
                return Some(0.0);
            }
        } else {
            let disc = b * b - a * cc;
            if disc >= 0.0 {
                let t = (-b - disc.sqrt()) / a;
                if t >= 0.0 && t <= max {
                    let y = md + t * nd;
                    if y >= 0.0 && y <= aa {
                        best = Some(t);
                    }
                }
            }
        }
    }
    for end in [p, q] {
        if let Some(t) = ray_sphere(origin, dir, end, r, max)
            && best.is_none_or(|b| t < b)
        {
            best = Some(t);
        }
    }
    best
}

/// Where a ray enters an axis-aligned box (the slab test). A ray that
/// starts inside hits at 0.
#[must_use]
pub fn ray_aabb(origin: Vec3, dir: Vec3, b: Aabb, max: f32) -> Option<f32> {
    let mut t0 = 0.0f32;
    let mut t1 = max;
    for (o, d, lo, hi) in [
        (origin.x, dir.x, b.min.x, b.max.x),
        (origin.y, dir.y, b.min.y, b.max.y),
        (origin.z, dir.z, b.min.z, b.max.z),
    ] {
        if d == 0.0 {
            if o < lo || o > hi {
                return None;
            }
            continue;
        }
        let inv = 1.0 / d;
        let (mut a, mut c) = ((lo - o) * inv, (hi - o) * inv);
        if a > c {
            std::mem::swap(&mut a, &mut c);
        }
        t0 = t0.max(a);
        t1 = t1.min(c);
        if t0 > t1 {
            return None;
        }
    }
    Some(t0)
}

/// Where a ray enters a box.
#[must_use]
pub fn ray_obb(origin: Vec3, dir: Vec3, o: &Obb, max: f32) -> Option<f32> {
    let inv = o.rotation.conjugate();
    let lo = inv.mul_vec3(origin - o.center);
    let ld = inv.mul_vec3(dir);
    ray_aabb(
        lo,
        ld,
        Aabb {
            min: -o.half_extents,
            max: o.half_extents,
        },
        max,
    )
}

// ---------------------------------------------------------------- sweeps

/// The first `t` in `0..=1` at which a sphere moving by `d` touches the
/// triangle.
#[must_use]
pub fn sweep_sphere_triangle(s: Sphere, d: Vec3, t: &Triangle) -> Option<f32> {
    let (c, r) = (s.center, s.radius);
    let n = (t.b - t.a).cross(t.c - t.a);
    let nl = n.length();
    if nl <= EPS {
        return None;
    }
    let mut n = n / nl;
    let mut dist = (c - t.a).dot(n);
    if dist < 0.0 {
        n = -n;
        dist = -dist;
    }
    let den = d.dot(n);
    if dist >= r && den < 0.0 {
        // The face: where the sphere's lowest point reaches the plane.
        let tt = (dist - r) / -den;
        if tt > 1.0 {
            return None;
        }
        let p = c + d * tt - n * r;
        let q = t.closest_point(p);
        if (p - q).length_squared() <= 1e-10 {
            return Some(tt);
        }
    }
    if dist < r && den < 0.0 && (c - t.closest_point(c)).length_squared() < r * r {
        // Already touching and moving closer.
        return Some(0.0);
    }
    // The edges (and so the corners): rays against capsules round them.
    let mut best: Option<f32> = None;
    for (e0, e1) in [(t.a, t.b), (t.b, t.c), (t.c, t.a)] {
        if let Some(tt) = ray_capsule(c, d, &Capsule::new(e0, e1, r), 1.0)
            && best.is_none_or(|b| tt < b)
        {
            best = Some(tt);
        }
    }
    best
}

/// The first `t` in `0..=1` at which a capsule moving by `d` touches the
/// triangle. Exact, from small pieces (D118): the end spheres swept
/// against the triangle, each corner as a ray against the moving capsule,
/// and each edge against the capsule's side.
#[must_use]
pub fn sweep_capsule_triangle(c: &Capsule, d: Vec3, t: &Triangle) -> Option<f32> {
    let mut best: Option<f32> = None;
    let mut take = |x: Option<f32>| {
        if let Some(x) = x
            && best.is_none_or(|b| x < b)
        {
            best = Some(x);
        }
    };
    let r = c.radius;
    take(sweep_sphere_triangle(Sphere::new(c.a, r), d, t));
    take(sweep_sphere_triangle(Sphere::new(c.b, r), d, t));
    let corners = t.corners();
    for k in 0..3 {
        let (e0, e1) = (corners[k], corners[(k + 1) % 3]);
        // A corner meeting the capsule's side.
        take(ray_capsule(e0, -d, c, 1.0));
        take(sweep_segment_edge(c, d, e0, e1));
    }
    best
}

/// A capsule's side (its core's interior) meeting the inside of the
/// segment `e0`–`e1`: where the two lines come within the radius, if the
/// closest points then lie inside both segments.
fn sweep_segment_edge(c: &Capsule, d: Vec3, e0: Vec3, e1: Vec3) -> Option<f32> {
    let r = c.radius;
    let m = (c.b - c.a).cross(e1 - e0);
    let ml = m.length();
    if ml <= 1e-9 {
        return None;
    }
    let m = m / ml;
    let h0 = (c.a - e0).dot(m);
    let dm = d.dot(m);
    let tt = if h0 >= r && dm < 0.0 {
        (h0 - r) / -dm
    } else if h0 <= -r && dm > 0.0 {
        (-r - h0) / dm
    } else {
        return None;
    };
    if tt > 1.0 {
        return None;
    }
    let (s, u, _, _) = closest_points_segments(c.a + d * tt, c.b + d * tt, e0, e1);
    (s > 0.0 && s < 1.0 && u > 0.0 && u < 1.0).then_some(tt)
}

/// The first `t` in `0..=1` at which a sphere moving by `d` touches
/// another sphere.
#[inline]
#[must_use]
pub fn sweep_sphere_sphere(s: Sphere, d: Vec3, o: Sphere) -> Option<f32> {
    ray_sphere(s.center, d, o.center, s.radius + o.radius, 1.0)
}

/// The first `t` in `0..=1` at which a sphere moving by `d` touches a
/// capsule.
#[inline]
#[must_use]
pub fn sweep_sphere_capsule(s: Sphere, d: Vec3, o: &Capsule) -> Option<f32> {
    ray_capsule(
        s.center,
        d,
        &Capsule::new(o.a, o.b, o.radius + s.radius),
        1.0,
    )
}

/// The first `t` in `0..=1` at which a capsule moving by `d` touches a
/// sphere.
#[inline]
#[must_use]
pub fn sweep_capsule_sphere(c: &Capsule, d: Vec3, o: Sphere) -> Option<f32> {
    ray_capsule(
        o.center,
        -d,
        &Capsule::new(c.a, c.b, c.radius + o.radius),
        1.0,
    )
}

/// The first `t` in `0..=1` at which a capsule moving by `d` touches
/// another capsule: its core's ends against the other (rays), the
/// other's ends against it (rays the other way), and the two cores'
/// insides.
#[must_use]
pub fn sweep_capsule_capsule(c: &Capsule, d: Vec3, o: &Capsule) -> Option<f32> {
    let r = c.radius + o.radius;
    let wide_o = Capsule::new(o.a, o.b, r);
    let wide_c = Capsule::new(c.a, c.b, r);
    let mut best: Option<f32> = None;
    let mut take = |x: Option<f32>| {
        if let Some(x) = x
            && best.is_none_or(|b| x < b)
        {
            best = Some(x);
        }
    };
    take(ray_capsule(c.a, d, &wide_o, 1.0));
    take(ray_capsule(c.b, d, &wide_o, 1.0));
    take(ray_capsule(o.a, -d, &wide_c, 1.0));
    take(ray_capsule(o.b, -d, &wide_c, 1.0));
    take(sweep_segment_edge(&wide_c, d, o.a, o.b));
    best
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tri() -> Triangle {
        Triangle::new(
            Vec3::new(-1.0, 0.0, -1.0),
            Vec3::new(1.0, 0.0, -1.0),
            Vec3::new(0.0, 0.0, 1.0),
        )
    }

    #[test]
    fn closest_point_regions() {
        let t = tri();
        assert_eq!(t.closest_point(Vec3::new(0.0, 5.0, 0.0)), Vec3::ZERO);
        assert_eq!(
            t.closest_point(Vec3::new(-3.0, 1.0, -3.0)),
            Vec3::new(-1.0, 0.0, -1.0)
        );
        assert_eq!(
            t.closest_point(Vec3::new(0.0, 1.0, -3.0)),
            Vec3::new(0.0, 0.0, -1.0)
        );
        // Degenerate triangles don't divide by zero.
        let line = Triangle::new(Vec3::ZERO, Vec3::X, Vec3::X * 2.0);
        assert!(
            line.closest_point(Vec3::new(1.0, 1.0, 0.0))
                .abs_diff_eq(Vec3::X, 1e-6)
        );
    }

    #[test]
    fn rays() {
        let t = tri();
        assert_eq!(
            ray_triangle(Vec3::new(0.0, 2.0, 0.0), Vec3::NEG_Y, &t, 10.0),
            Some(2.0)
        );
        assert_eq!(
            ray_triangle(Vec3::new(0.0, -2.0, 0.0), Vec3::Y, &t, 10.0),
            Some(2.0),
            "both sides"
        );
        assert_eq!(
            ray_triangle(Vec3::new(0.0, 2.0, 0.0), Vec3::NEG_Y, &t, 1.0),
            None
        );
        assert_eq!(
            ray_sphere(Vec3::new(-5.0, 0.0, 0.0), Vec3::X, Vec3::ZERO, 1.0, 10.0),
            Some(4.0)
        );
        // Inside: 0 moving in, nothing moving out.
        assert_eq!(
            ray_sphere(Vec3::new(0.5, 0.0, 0.0), Vec3::NEG_X, Vec3::ZERO, 1.0, 10.0),
            Some(0.0)
        );
        assert_eq!(
            ray_sphere(Vec3::new(0.5, 0.0, 0.0), Vec3::X, Vec3::ZERO, 1.0, 10.0),
            None
        );
        let cap = Capsule::new(Vec3::new(0.0, -1.0, 0.0), Vec3::new(0.0, 1.0, 0.0), 0.5);
        assert_eq!(
            ray_capsule(Vec3::new(-5.0, 0.5, 0.0), Vec3::X, &cap, 10.0),
            Some(4.5)
        );
        assert_eq!(
            ray_capsule(Vec3::new(0.0, 5.0, 0.0), Vec3::NEG_Y, &cap, 10.0),
            Some(3.5)
        );
        let b = Aabb::new(Vec3::splat(-1.0), Vec3::splat(1.0));
        assert_eq!(
            ray_aabb(Vec3::new(-3.0, 0.0, 0.0), Vec3::X, b, 10.0),
            Some(2.0)
        );
        assert_eq!(ray_aabb(Vec3::ZERO, Vec3::X, b, 10.0), Some(0.0));
        let o = Obb::new(
            Vec3::ZERO,
            Vec3::new(2.0, 1.0, 1.0),
            Quat::from_rotation_y(std::f32::consts::FRAC_PI_2),
        );
        // Turned 90°: its long side lies along Z now.
        let hit = ray_obb(Vec3::new(0.0, 0.0, -5.0), Vec3::Z, &o, 10.0).unwrap();
        assert!((hit - 3.0).abs() < 1e-5, "{hit}");
    }

    #[test]
    fn sweeps() {
        let t = tri();
        let s = Sphere::new(Vec3::new(0.0, 3.0, 0.0), 0.5);
        let hit = sweep_sphere_triangle(s, Vec3::new(0.0, -5.0, 0.0), &t).unwrap();
        assert!((hit - 0.5).abs() < 1e-6, "{hit}");
        // Past the edge: the edge's capsule.
        let s = Sphere::new(Vec3::new(0.0, 3.0, -1.3), 0.5);
        let hit = sweep_sphere_triangle(s, Vec3::new(0.0, -5.0, 0.0), &t).unwrap();
        assert!(hit > 0.5 && hit < 0.6, "{hit}");
        let c = Capsule::upright(Vec3::new(0.0, 3.0, 0.0), 0.5, 0.25);
        let hit = sweep_capsule_triangle(&c, Vec3::new(0.0, -5.0, 0.0), &t).unwrap();
        assert!((hit - 0.45).abs() < 1e-6, "{hit}");
        // Side on into a wall's edge.
        let wall = Triangle::new(
            Vec3::new(0.0, -2.0, -2.0),
            Vec3::new(0.0, 2.0, -2.0),
            Vec3::new(0.0, 0.0, 2.0),
        );
        let c = Capsule::upright(Vec3::new(-2.0, 0.0, 0.0), 0.5, 0.25);
        let hit = sweep_capsule_triangle(&c, Vec3::new(4.0, 0.0, 0.0), &wall).unwrap();
        assert!((hit - 1.75 / 4.0).abs() < 1e-6, "{hit}");
        let a = Capsule::upright(Vec3::new(-3.0, 0.0, 0.0), 1.0, 0.5);
        let b = Capsule::new(Vec3::new(0.0, 0.0, -2.0), Vec3::new(0.0, 0.0, 2.0), 0.5);
        let hit = sweep_capsule_capsule(&a, Vec3::new(6.0, 0.0, 0.0), &b).unwrap();
        assert!((hit - 2.0 / 6.0).abs() < 1e-6, "{hit}");
    }

    #[test]
    fn boxes() {
        let a = Obb::new(Vec3::ZERO, Vec3::ONE, Quat::IDENTITY);
        let turned = Quat::from_rotation_y(std::f32::consts::FRAC_PI_4);
        let b = Obb::new(Vec3::new(2.3, 0.0, 0.0), Vec3::ONE, turned);
        // A diamond reaches 1.414 towards the square: they overlap.
        assert!(a.overlaps_obb(&b));
        let c = Obb::new(Vec3::new(2.5, 0.0, 0.0), Vec3::ONE, turned);
        assert!(!a.overlaps_obb(&c));
        let cap = Capsule::new(Vec3::new(-3.0, 1.5, 0.0), Vec3::new(3.0, 1.5, 0.0), 0.6);
        assert!(cap.overlaps_obb(&a));
        let cap = Capsule::new(Vec3::new(-3.0, 1.7, 0.0), Vec3::new(3.0, 1.7, 0.0), 0.6);
        assert!(!cap.overlaps_obb(&a));
        let d =
            segment_obb_distance_squared(Vec3::new(2.0, 2.0, 0.0), Vec3::new(4.0, 4.0, 0.0), &a);
        assert!((d - 2.0).abs() < 1e-6, "{d}");
    }
}
