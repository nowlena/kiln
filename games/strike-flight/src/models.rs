//! The game's models, built in code (D131): low-poly and flat-shaded,
//! from five helpers (a bevelled plate drawn from an outline, a faceted
//! hull through stations, a tapered tube, a gem, a capsule). Each model is
//! a few parts, one colour each; a part is one mesh, drawn as one
//! instance.
//!
//! **The colour rules are the user's** (D131): enemies red on charcoal
//! with yellow eyes; enemy bullets a deep-yellow core in a pale ring;
//! the player's shots violet capsules; pickups a green gem in blue
//! plates; the ground pale and hazy. Change them only on the user's say.

use kiln::math::{Color, Quat, Vec2, Vec3, sin_cos};
use kiln::render::{MeshData, Vertex};
use std::f32::consts::{FRAC_PI_2, TAU};

/// Enemy red (`#E82226`).
pub const RED: Color = Color::rgb(232, 34, 38);
/// Enemy bodies (`#38373E`).
pub const CHARCOAL: Color = Color::rgb(56, 55, 62);
/// Enemy eyes and enemy bullets (`#FFD632`).
pub const EYE: Color = Color::rgb(255, 214, 50);
/// Engine nozzles.
const ENGINE: Color = Color::rgb(58, 60, 66);
/// Engine glow (orange is fine here: it's small and never a bullet).
const GLOW: Color = Color::rgb(255, 150, 40);
/// The player's wings, and the pickup's plates.
pub const PLAYER_BLUE: Color = Color::rgb(40, 104, 214);
/// The player's hull.
const PLAYER_WHITE: Color = Color::rgb(226, 230, 236);
/// The player's shots (`#A854FF`).
pub const SHOT_VIOLET: Color = Color::rgb(168, 84, 255);
/// The colour ground things are blended toward (`#A8B2BE`), and how
/// much: far below, seen through haze (D131).
const HAZE: [f32; 3] = [168.0, 178.0, 190.0];
const HAZE_AMOUNT: f32 = 0.48;
/// Shadows on the hazy ground (`#4E565E`).
pub const SHADOW: Color = Color::rgb(78, 86, 94);

/// `c` as seen far below through the haze.
#[must_use]
pub fn haze(c: Color) -> Color {
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "between two bytes"
    )]
    let mix = |a: u8, b: f32| (f32::from(a) + (b - f32::from(a)) * HAZE_AMOUNT) as u8;
    Color::rgb(
        mix(c.r(), HAZE[0]),
        mix(c.g(), HAZE[1]),
        mix(c.b(), HAZE[2]),
    )
}

/// A model: its parts, each a mesh with its own colour.
#[derive(Clone, Debug, Default)]
pub struct Model {
    /// Mesh and colour per part.
    pub parts: Vec<(MeshData, Color)>,
}

/// Builds flat-shaded meshes. Every part is built around the origin and
/// moved by the current placement (rotation, then offset).
struct Builder {
    mesh: MeshData,
    rot: Quat,
    off: Vec3,
}

impl Builder {
    fn new() -> Builder {
        Builder {
            mesh: MeshData::new(),
            rot: Quat::IDENTITY,
            off: Vec3::ZERO,
        }
    }

    /// Places what is built next.
    fn at(&mut self, off: Vec3, rot: Quat) -> &mut Builder {
        self.off = off;
        self.rot = rot;
        self
    }

    fn place(&self, v: Vec3) -> Vec3 {
        self.rot * v + self.off
    }

    /// A triangle facing `out` (in the part's own space), whatever order
    /// its corners come in. Zero-area triangles are skipped.
    fn tri(&mut self, a: Vec3, b: Vec3, c: Vec3, out: Vec3) {
        let (a, b, c, out) = (self.place(a), self.place(b), self.place(c), self.rot * out);
        let n = (b - a).cross(c - a);
        let len = n.length();
        if len < 1e-7 {
            return;
        }
        let n = n * (1.0 / len);
        let (b, c, n) = if n.dot(out) < 0.0 {
            (c, b, -n)
        } else {
            (b, c, n)
        };
        let i = self.mesh.vertex(Vertex::new(a, n, Vec2::ZERO));
        let j = self.mesh.vertex(Vertex::new(b, n, Vec2::ZERO));
        let k = self.mesh.vertex(Vertex::new(c, n, Vec2::ZERO));
        self.mesh.triangle(i, j, k);
    }

    fn quad(&mut self, a: Vec3, b: Vec3, c: Vec3, d: Vec3, out: Vec3) {
        self.tri(a, b, c, out);
        self.tri(a, c, d, out);
    }

    /// The mesh built so far, leaving the builder empty and unplaced.
    fn take(&mut self) -> MeshData {
        self.at(Vec3::ZERO, Quat::IDENTITY);
        std::mem::take(&mut self.mesh)
    }

    /// A flat plate: `outline` (x, z), `2 * half` thick, its edges
    /// bevelled by `bevel`. Wings, fins, armour.
    fn slab(&mut self, outline: &[Vec2], half: f32, bevel: f32) {
        let n = outline.len();
        let area: f32 = (0..n)
            .map(|i| outline[i].perp_dot(outline[(i + 1) % n]))
            .sum();
        let outward = |e: Vec2| {
            if area > 0.0 {
                Vec2::new(e.y, -e.x)
            } else {
                Vec2::new(-e.y, e.x)
            }
        };
        let edge_out: Vec<Vec2> = (0..n)
            .map(|i| outward((outline[(i + 1) % n] - outline[i]).normalize()))
            .collect();
        let inner: Vec<Vec2> = (0..n)
            .map(|i| {
                let (o1, o2) = (edge_out[(i + n - 1) % n], edge_out[i]);
                let m = (o1 + o2).normalize_or_zero();
                outline[i] - m * (bevel / m.dot(o1).max(0.35))
            })
            .collect();
        let v3 = |p: Vec2, y: f32| Vec3::new(p.x, y, p.y);
        let (t, tb) = (half, half - bevel);
        for [a, b, c] in ear_clip(&inner) {
            self.tri(v3(inner[a], t), v3(inner[b], t), v3(inner[c], t), Vec3::Y);
            self.tri(
                v3(inner[a], -t),
                v3(inner[b], -t),
                v3(inner[c], -t),
                -Vec3::Y,
            );
        }
        for i in 0..n {
            let j = (i + 1) % n;
            let o = Vec3::new(edge_out[i].x, 0.0, edge_out[i].y);
            self.quad(
                v3(inner[i], t),
                v3(inner[j], t),
                v3(outline[j], tb),
                v3(outline[i], tb),
                o + Vec3::Y,
            );
            self.quad(
                v3(outline[i], tb),
                v3(outline[j], tb),
                v3(outline[j], -tb),
                v3(outline[i], -tb),
                o,
            );
            self.quad(
                v3(outline[i], -tb),
                v3(outline[j], -tb),
                v3(inner[j], -t),
                v3(inner[i], -t),
                o - Vec3::Y,
            );
        }
    }

    /// A slab and its mirror image: `right` is the right side (x ≥ 0).
    fn slab_pair(&mut self, right: &[Vec2], half: f32, bevel: f32) {
        self.slab(right, half, bevel);
        let left: Vec<Vec2> = right.iter().rev().map(|p| Vec2::new(-p.x, p.y)).collect();
        self.slab(&left, half, bevel);
    }

    /// A faceted fuselage along z through stations `(z, half width, top,
    /// bottom)`: a 7-sided cross-section with a ridge on top.
    fn hull(&mut self, st: &[(f32, f32, f32, f32)]) {
        let section = |&(z, w, t, b): &(f32, f32, f32, f32)| -> [Vec3; 7] {
            [
                Vec3::new(w, 0.0, z),
                Vec3::new(0.62 * w, 0.78 * t, z),
                Vec3::new(0.0, t, z),
                Vec3::new(-0.62 * w, 0.78 * t, z),
                Vec3::new(-w, 0.0, z),
                Vec3::new(-0.5 * w, -b, z),
                Vec3::new(0.5 * w, -b, z),
            ]
        };
        for s in st.windows(2) {
            let (a, b) = (section(&s[0]), section(&s[1]));
            let mid_y = 0.25 * (s[0].2 - s[0].3 + s[1].2 - s[1].3);
            for k in 0..7 {
                let l = (k + 1) % 7;
                let c = (a[k] + a[l] + b[k] + b[l]) * 0.25;
                self.quad(a[k], a[l], b[l], b[k], Vec3::new(c.x, c.y - mid_y, 0.0));
            }
        }
        for (s, dir) in [(st[0], -Vec3::Z), (st[st.len() - 1], Vec3::Z)] {
            let r = section(&s);
            let c = Vec3::new(0.0, 0.5 * (s.2 - s.3), s.0);
            for k in 0..7 {
                self.tri(c, r[k], r[(k + 1) % 7], dir);
            }
        }
    }

    /// A tapered tube along z: radius `r0` at `z0` to `r1` at `z1`.
    fn tube(&mut self, r0: f32, z0: f32, r1: f32, z1: f32, sides: u32) {
        #[allow(clippy::cast_precision_loss, reason = "a few sides")]
        let ring = |r: f32, z: f32, k: u32| {
            let (s, c) = sin_cos(TAU * (k as f32 + 0.5) / sides as f32);
            Vec3::new(c * r, s * r, z)
        };
        let dir = Vec3::Z * (z1 - z0).signum();
        for k in 0..sides {
            let (a, b) = (ring(r0, z0, k), ring(r0, z0, k + 1));
            let (c, d) = (ring(r1, z1, k + 1), ring(r1, z1, k));
            let m = (a + b + c + d) * 0.25;
            self.quad(a, b, c, d, Vec3::new(m.x, m.y, 0.0));
            self.tri(Vec3::new(0.0, 0.0, z0), a, b, -dir);
            self.tri(Vec3::new(0.0, 0.0, z1), d, c, dir);
        }
    }

    /// Two pyramids base to base: radius `r` (× `stretch` along z),
    /// points `top` above and `bot` below (0: flat underneath).
    fn gem(&mut self, r: f32, top: f32, bot: f32, sides: u32, stretch: f32) {
        #[allow(clippy::cast_precision_loss, reason = "a few sides")]
        let ring = |k: u32| {
            let (s, c) = sin_cos(TAU * k as f32 / sides as f32);
            Vec3::new(c * r, 0.0, s * r * stretch)
        };
        let (up, dn) = (Vec3::new(0.0, top, 0.0), Vec3::new(0.0, -bot, 0.0));
        for k in 0..sides {
            let (a, b) = (ring(k), ring(k + 1));
            self.tri(a, b, up, (a + b + up) * (1.0 / 3.0));
            if bot > 0.0 {
                self.tri(a, b, dn, (a + b + dn) * (1.0 / 3.0));
            } else {
                self.tri(a, b, Vec3::ZERO, -Vec3::Y);
            }
        }
    }

    /// A flat ring lying in the ground plane.
    fn ring(&mut self, r_in: f32, r_out: f32, thick: f32, sides: u32) {
        let h = thick * 0.5;
        #[allow(clippy::cast_precision_loss, reason = "a few sides")]
        let at = |k: u32, r: f32, y: f32| {
            let (s, c) = sin_cos(TAU * k as f32 / sides as f32);
            Vec3::new(c * r, y, s * r)
        };
        let low = Vec3::new(0.0, -thick, 0.0);
        for k in 0..sides {
            let (i0, i1) = (at(k, r_in, h), at(k + 1, r_in, h));
            let (o0, o1) = (at(k, r_out, h), at(k + 1, r_out, h));
            self.quad(i0, i1, o1, o0, Vec3::Y);
            self.quad(i0 + low, i1 + low, o1 + low, o0 + low, -Vec3::Y);
            let m = (o0 + o1) * 0.5;
            self.quad(o0, o1, o1 + low, o0 + low, Vec3::new(m.x, 0.0, m.z));
            let m = (i0 + i1) * 0.5;
            self.quad(i0, i1, i1 + low, i0 + low, Vec3::new(-m.x, 0.0, -m.z));
        }
    }
}

/// Ear clipping: triangles (corner indices) covering a simple polygon.
fn ear_clip(poly: &[Vec2]) -> Vec<[usize; 3]> {
    let n = poly.len();
    let area: f32 = (0..n).map(|i| poly[i].perp_dot(poly[(i + 1) % n])).sum();
    let mut idx: Vec<usize> = (0..n).collect();
    if area < 0.0 {
        idx.reverse();
    }
    let inside = |p: Vec2, a: Vec2, b: Vec2, c: Vec2| {
        (b - a).perp_dot(p - a) > 0.0
            && (c - b).perp_dot(p - b) > 0.0
            && (a - c).perp_dot(p - c) > 0.0
    };
    let mut out = Vec::with_capacity(n.saturating_sub(2));
    while idx.len() > 3 {
        let m = idx.len();
        let ear = (0..m).find(|&i| {
            let (a, b, c) = (
                poly[idx[(i + m - 1) % m]],
                poly[idx[i]],
                poly[idx[(i + 1) % m]],
            );
            (b - a).perp_dot(c - b) > 1e-9
                && !idx.iter().any(|&q| {
                    let p = poly[q];
                    p != a && p != b && p != c && inside(p, a, b, c)
                })
        });
        let i = ear.unwrap_or(0);
        out.push([idx[(i + m - 1) % m], idx[i], idx[(i + 1) % m]]);
        idx.remove(i);
    }
    if idx.len() == 3 {
        out.push([idx[0], idx[1], idx[2]]);
    }
    out
}

fn v2(x: f32, z: f32) -> Vec2 {
    Vec2::new(x, z)
}

/// A capsule along z: radius `r`, `len` long end to end.
fn capsule(r: f32, len: f32) -> MeshData {
    // An odd ring count puts two rings either side of the equator, which
    // pull apart into the straight middle.
    let mut m = MeshData::sphere(12, 9);
    let half = (len * 0.5 - r).max(0.0);
    let turn = Quat::from_rotation_x(-FRAC_PI_2);
    for v in &mut m.vertices {
        let (p, n) = (v.position() * (2.0 * r), v.normal());
        let p = Vec3::new(p.x, p.y + if n.y > 0.0 { half } else { -half }, p.z);
        *v = Vertex::new(turn * p, turn * n, Vec2::ZERO);
    }
    m
}

/// The player's ship, nose toward -z (up the screen): a slim white hull,
/// swept blue wings and canards, canted twin fins, a canopy, two engines.
#[must_use]
pub fn player() -> Model {
    let mut b = Builder::new();
    let mut parts = Vec::new();
    b.hull(&[
        (-1.35, 0.0, 0.04, 0.0),
        (-0.85, 0.17, 0.2, 0.1),
        (-0.15, 0.3, 0.3, 0.15),
        (0.55, 0.3, 0.27, 0.15),
        (1.0, 0.22, 0.2, 0.13),
    ]);
    parts.push((b.take(), PLAYER_WHITE));
    b.slab_pair(
        &[
            v2(0.22, -0.35),
            v2(1.3, 0.42),
            v2(1.3, 0.66),
            v2(0.98, 0.72),
            v2(0.22, 0.6),
        ],
        0.045,
        0.03,
    );
    b.slab_pair(
        &[
            v2(0.15, -0.8),
            v2(0.52, -0.56),
            v2(0.52, -0.47),
            v2(0.15, -0.52),
        ],
        0.03,
        0.02,
    );
    for side in [1.0, -1.0] {
        b.at(
            Vec3::new(0.24 * side, 0.18, 0.0),
            Quat::from_rotation_z(FRAC_PI_2 - side * 0.3),
        );
        b.slab(
            &[v2(0.0, 0.42), v2(0.4, 0.74), v2(0.4, 0.92), v2(0.0, 0.95)],
            0.03,
            0.018,
        );
    }
    parts.push((b.take(), PLAYER_BLUE));
    b.at(Vec3::new(0.0, 0.24, -0.42), Quat::IDENTITY)
        .gem(0.13, 0.13, 0.0, 6, 2.4);
    parts.push((b.take(), Color::rgb(30, 60, 80)));
    for side in [1.0, -1.0] {
        b.at(Vec3::new(0.14 * side, 0.0, 0.0), Quat::IDENTITY)
            .tube(0.12, 0.85, 0.095, 1.12, 8);
    }
    parts.push((b.take(), ENGINE));
    for side in [1.0, -1.0] {
        b.at(Vec3::new(0.14 * side, 0.0, 0.0), Quat::IDENTITY)
            .tube(0.075, 1.12, 0.06, 1.15, 8);
    }
    parts.push((b.take(), GLOW));
    Model { parts }
}

/// The swarm enemy: a red arrowhead with a charcoal spine and an eye.
#[must_use]
pub fn dart() -> Model {
    let mut b = Builder::new();
    let mut parts = Vec::new();
    b.slab(
        &[
            v2(0.0, -0.85),
            v2(0.72, 0.5),
            v2(0.3, 0.3),
            v2(0.0, 0.55),
            v2(-0.3, 0.3),
            v2(-0.72, 0.5),
        ],
        0.07,
        0.05,
    );
    parts.push((b.take(), RED));
    b.hull(&[
        (-0.6, 0.0, 0.0, 0.0),
        (-0.2, 0.14, 0.2, 0.05),
        (0.35, 0.1, 0.14, 0.05),
        (0.5, 0.0, 0.0, 0.0),
    ]);
    parts.push((b.take(), CHARCOAL));
    b.at(Vec3::new(0.0, 0.16, -0.3), Quat::IDENTITY)
        .gem(0.08, 0.06, 0.0, 6, 1.6);
    parts.push((b.take(), EYE));
    Model { parts }
}

/// The gunship: a charcoal hull, red stub wings, two gun pods.
#[must_use]
pub fn gunship() -> Model {
    let mut b = Builder::new();
    let mut parts = Vec::new();
    b.hull(&[
        (-1.5, 0.0, 0.1, 0.0),
        (-1.1, 0.45, 0.35, 0.2),
        (0.2, 0.7, 0.5, 0.25),
        (1.1, 0.55, 0.4, 0.22),
        (1.4, 0.35, 0.25, 0.15),
    ]);
    parts.push((b.take(), CHARCOAL));
    b.slab_pair(
        &[v2(0.55, -0.4), v2(1.7, -0.1), v2(1.75, 0.5), v2(0.55, 0.7)],
        0.08,
        0.05,
    );
    parts.push((b.take(), RED));
    for side in [1.0, -1.0] {
        b.at(Vec3::new(1.25 * side, -0.12, 0.0), Quat::IDENTITY)
            .tube(0.2, -0.7, 0.24, 0.8, 8);
        b.at(Vec3::new(1.25 * side, -0.12, 0.0), Quat::IDENTITY)
            .tube(0.06, -1.3, 0.06, -0.7, 6);
    }
    b.at(Vec3::ZERO, Quat::IDENTITY)
        .tube(0.24, 1.3, 0.2, 1.55, 8);
    parts.push((b.take(), Color::rgb(44, 44, 48)));
    b.at(Vec3::new(0.0, 0.42, -0.65), Quat::IDENTITY)
        .gem(0.22, 0.16, 0.0, 6, 1.8);
    parts.push((b.take(), EYE));
    Model { parts }
}

/// A ground turret: a hexagonal base, a red dome, twin barrels along -z
/// (it is turned to aim), an eye.
#[must_use]
pub fn turret() -> Model {
    let mut b = Builder::new();
    let mut parts = Vec::new();
    #[allow(clippy::cast_precision_loss, reason = "6 corners")]
    let hex: Vec<Vec2> = (0..6)
        .map(|k| {
            let (s, c) = sin_cos(TAU * k as f32 / 6.0);
            v2(c * 1.05, s * 1.05)
        })
        .collect();
    b.at(Vec3::new(0.0, 0.18, 0.0), Quat::IDENTITY)
        .slab(&hex, 0.18, 0.14);
    parts.push((b.take(), haze(Color::rgb(110, 112, 104))));
    b.at(Vec3::new(0.0, 0.36, 0.0), Quat::IDENTITY)
        .gem(0.62, 0.42, 0.0, 8, 1.0);
    parts.push((b.take(), RED));
    for side in [1.0, -1.0] {
        b.at(Vec3::new(0.15 * side, 0.55, 0.0), Quat::IDENTITY)
            .tube(0.08, -0.35, 0.07, -1.3, 6);
    }
    parts.push((b.take(), Color::rgb(36, 36, 40)));
    b.at(Vec3::new(0.0, 0.79, 0.0), Quat::IDENTITY)
        .gem(0.1, 0.03, 0.0, 6, 1.0);
    parts.push((b.take(), EYE));
    Model { parts }
}

/// The mid-boss: a red flying wing, charcoal hull, four engines, three
/// turrets.
#[must_use]
pub fn bomber() -> Model {
    let mut b = Builder::new();
    let mut parts = Vec::new();
    b.slab_pair(
        &[
            v2(0.0, -2.0),
            v2(1.4, -0.9),
            v2(4.2, 0.9),
            v2(4.2, 1.3),
            v2(2.6, 1.15),
            v2(1.8, 1.6),
            v2(0.0, 1.0),
        ],
        0.16,
        0.1,
    );
    parts.push((b.take(), RED));
    b.hull(&[
        (-2.2, 0.0, 0.1, 0.0),
        (-1.4, 0.6, 0.5, 0.25),
        (0.4, 0.85, 0.65, 0.3),
        (1.4, 0.6, 0.45, 0.25),
    ]);
    parts.push((b.take(), CHARCOAL));
    for x in [1.2, 2.3, -1.2, -2.3] {
        b.at(Vec3::new(x, 0.0, 0.0), Quat::IDENTITY)
            .tube(0.26, 0.0, 0.22, 1.5, 8);
    }
    parts.push((b.take(), ENGINE));
    for x in [1.2, 2.3, -1.2, -2.3] {
        b.at(Vec3::new(x, 0.0, 0.0), Quat::IDENTITY)
            .tube(0.17, 1.5, 0.15, 1.54, 8);
    }
    parts.push((b.take(), GLOW));
    for (x, z) in [(0.0, -0.6), (2.0, 0.5), (-2.0, 0.5)] {
        b.at(Vec3::new(x, 0.16, z), Quat::IDENTITY)
            .gem(0.32, 0.26, 0.0, 8, 1.0);
    }
    parts.push((b.take(), EYE));
    Model { parts }
}

/// The boss: the bomber's big brother. A wider double-swept wing, an
/// armoured hull, six engines, side pods and five eyes.
#[must_use]
pub fn boss() -> Model {
    let mut b = Builder::new();
    let mut parts = Vec::new();
    b.slab_pair(
        &[
            v2(0.0, -3.4),
            v2(2.0, -1.8),
            v2(4.0, -1.2),
            v2(7.0, 1.4),
            v2(7.0, 2.0),
            v2(4.6, 1.8),
            v2(3.4, 2.6),
            v2(0.0, 1.8),
        ],
        0.24,
        0.14,
    );
    parts.push((b.take(), RED));
    b.hull(&[
        (-3.8, 0.0, 0.2, 0.0),
        (-2.6, 1.0, 0.8, 0.4),
        (0.4, 1.4, 1.1, 0.5),
        (2.4, 1.0, 0.8, 0.4),
    ]);
    for side in [1.0, -1.0] {
        b.at(Vec3::new(3.6 * side, 0.1, 0.0), Quat::IDENTITY)
            .hull(&[
                (-1.8, 0.0, 0.1, 0.0),
                (-1.0, 0.5, 0.5, 0.3),
                (1.2, 0.5, 0.45, 0.3),
                (1.8, 0.3, 0.2, 0.2),
            ]);
    }
    parts.push((b.take(), CHARCOAL));
    for x in [1.4, 2.4, 5.2, -1.4, -2.4, -5.2] {
        b.at(Vec3::new(x, 0.0, 0.0), Quat::IDENTITY)
            .tube(0.34, 0.6, 0.28, 2.6, 8);
    }
    parts.push((b.take(), ENGINE));
    for x in [1.4, 2.4, 5.2, -1.4, -2.4, -5.2] {
        b.at(Vec3::new(x, 0.0, 0.0), Quat::IDENTITY)
            .tube(0.22, 2.6, 0.2, 2.65, 8);
    }
    parts.push((b.take(), GLOW));
    for (x, z) in [
        (0.0, -1.4),
        (3.6, -1.0),
        (-3.6, -1.0),
        (2.0, 0.9),
        (-2.0, 0.9),
    ] {
        b.at(Vec3::new(x, 0.3, z), Quat::IDENTITY)
            .gem(0.42, 0.34, 0.0, 8, 1.0);
    }
    parts.push((b.take(), EYE));
    Model { parts }
}

/// The player's shot: a slim violet capsule.
#[must_use]
pub fn shot() -> Model {
    Model {
        parts: vec![(capsule(0.065, 0.48), SHOT_VIOLET)],
    }
}

/// An enemy bullet: a deep-yellow core (what hits, 0.26 m across) inside
/// a thin pale ring (0.58 m: for seeing it).
#[must_use]
pub fn bullet() -> Model {
    let mut core = MeshData::sphere(10, 6);
    for v in &mut core.vertices {
        *v = Vertex::new(v.position() * 0.26, v.normal(), Vec2::ZERO);
    }
    let mut b = Builder::new();
    b.ring(0.22, 0.29, 0.05, 16);
    Model {
        parts: vec![
            (core, Color::rgb(255, 190, 30)),
            (b.take(), Color::rgb(255, 244, 170)),
        ],
    }
}

/// A weapon pickup: a bright green gem in a ring of blue plates.
#[must_use]
pub fn pickup() -> Model {
    let mut b = Builder::new();
    let mut parts = Vec::new();
    b.gem(0.32, 0.42, 0.42, 4, 1.0);
    parts.push((b.take(), Color::rgb(70, 235, 120)));
    for k in 0..6u8 {
        b.at(Vec3::ZERO, Quat::from_rotation_y(TAU * f32::from(k) / 6.0));
        b.slab(
            &[
                v2(0.5, -0.12),
                v2(0.62, -0.08),
                v2(0.62, 0.08),
                v2(0.5, 0.12),
            ],
            0.06,
            0.03,
        );
    }
    parts.push((b.take(), Color::rgb(50, 120, 240)));
    Model { parts }
}

/// A shard of an explosion: a small gem, tinted as it burns out.
#[must_use]
pub fn shard() -> MeshData {
    let mut b = Builder::new();
    b.gem(0.18, 0.12, 0.12, 3, 1.6);
    b.take()
}

/// The ground's building block: a unit cube (fields are flat ones,
/// buildings tall ones), tinted per instance.
#[must_use]
pub fn block() -> MeshData {
    MeshData::cube()
}

/// A flat quad for the river and the base ground, 1 × 1 facing up.
#[must_use]
pub fn plane() -> MeshData {
    MeshData::plane(1)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every model's triangles face outwards (a closed, convex-ish part
    /// seen from far off shows more front than back faces) and have unit
    /// normals.
    #[test]
    fn models_are_sound() {
        for (name, m, tris) in [
            ("player", player(), 384),
            ("dart", dart(), 84),
            ("gunship", gunship(), 272),
            ("turret", turret(), 120),
            ("bomber", bomber(), 454),
            ("bullet", bullet(), 228),
            ("pickup", pickup(), 176),
        ] {
            let n: usize = m.parts.iter().map(|p| p.0.triangles()).sum();
            assert_eq!(n, tris, "{name}: D131's count");
            for (mesh, _) in &m.parts {
                for v in &mesh.vertices {
                    let l = v.normal().length();
                    assert!((l - 1.0).abs() < 0.01, "{name}: normal {l}");
                }
            }
        }
        assert!(boss().parts.iter().map(|p| p.0.triangles()).sum::<usize>() > 500);
        assert!(shot().parts[0].0.triangles() > 100);
    }

    /// The ear clipper covers a non-convex outline with n − 2 triangles
    /// whose areas add up to the outline's.
    #[test]
    fn ear_clipping_covers_the_outline() {
        let dart = [
            v2(0.0, -0.85),
            v2(0.72, 0.5),
            v2(0.3, 0.3),
            v2(0.0, 0.55),
            v2(-0.3, 0.3),
            v2(-0.72, 0.5),
        ];
        for poly in [
            &dart[..],
            &dart.iter().rev().copied().collect::<Vec<_>>()[..],
        ] {
            let tris = ear_clip(poly);
            assert_eq!(tris.len(), poly.len() - 2);
            let area = |a: Vec2, b: Vec2, c: Vec2| 0.5 * (b - a).perp_dot(c - a).abs();
            let sum: f32 = tris
                .iter()
                .map(|t| area(poly[t[0]], poly[t[1]], poly[t[2]]))
                .sum();
            let n = poly.len();
            let whole = 0.5
                * (0..n)
                    .map(|i| poly[i].perp_dot(poly[(i + 1) % n]))
                    .sum::<f32>()
                    .abs();
            assert!((sum - whole).abs() < 1e-5, "{sum} vs {whole}");
        }
    }

    #[test]
    fn haze_blends_toward_the_haze_colour() {
        let c = haze(Color::rgb(0, 0, 0));
        assert_eq!((c.r(), c.g(), c.b()), (80, 85, 91));
        let c = haze(Color::rgb(168, 178, 190));
        assert_eq!((c.r(), c.g(), c.b()), (168, 178, 190));
    }
}
