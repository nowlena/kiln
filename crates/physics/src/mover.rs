//! The character mover (D119): an exact capsule sweep, then slide, up to
//! four times; stairs, snapping to the ground, a slope limit and a
//! recovery step on top.
//!
//! A mover is a function of (the level, the moving things, a position, a
//! move): it keeps no state, so replays and snapshots need nothing new.
//! The game keeps its character's position and whether it stood on the
//! ground last tick, and calls [`Mover::move_by`] once a tick.

use crate::grid::Grid;
use crate::level::Level;
use crate::shapes::{Capsule, closest_points_segments};
use kiln_math::Vec3;

/// What a character can bump into: the static level, and moving things
/// it can't walk through (monsters block the player, D119). Both are
/// optional.
#[derive(Clone, Copy, Debug, Default)]
pub struct Obstacles<'a> {
    /// The static level.
    pub level: Option<&'a Level>,
    /// Moving things, as this tick's grid.
    pub bodies: Option<&'a Grid>,
    /// A body in `bodies` to ignore: the character itself, if it is in
    /// the grid (`u32::MAX` for none).
    pub skip: u32,
}

impl<'a> Obstacles<'a> {
    /// Only the level.
    #[must_use]
    pub fn level(level: &'a Level) -> Obstacles<'a> {
        Obstacles {
            level: Some(level),
            bodies: None,
            skip: u32::MAX,
        }
    }

    /// The level and the grid's bodies, skipping `skip`.
    #[must_use]
    pub fn with_bodies(level: &'a Level, bodies: &'a Grid, skip: u32) -> Obstacles<'a> {
        Obstacles {
            level: Some(level),
            bodies: Some(bodies),
            skip,
        }
    }
}

/// What a move touched.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Touched {
    /// A level triangle ([`Level::triangle`]).
    Level(u32),
    /// A body of the grid, by its id.
    Body(u32),
}

/// One thing a move touched (the game reacts: lava, a door, a monster).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Hit {
    /// What.
    pub what: Touched,
    /// Where, on it.
    pub point: Vec3,
    /// From it towards the character, unit length.
    pub normal: Vec3,
}

/// Where a move ended.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Moved {
    /// The capsule's new centre.
    pub position: Vec3,
    /// Standing on walkable ground: pass it to the next move.
    pub grounded: bool,
    /// The ground's normal when grounded (else `Vec3::Y`).
    pub ground_normal: Vec3,
    /// How far the recovery step pushed the capsule out of the level
    /// (0 almost always, D119).
    pub recovered: f32,
}

/// How a character moves: its capsule and its limits. `Mover::default()`
/// is a 1.8 m tall person (radius 0.35 m).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Mover {
    /// The capsule's radius.
    pub radius: f32,
    /// Half the length of its upright core: the capsule is `2 ×
    /// (half_height + radius)` tall. The position is its centre.
    pub half_height: f32,
    /// How far short of a surface a sweep stops (1 cm), so the next
    /// sweep doesn't start touching.
    pub skin: f32,
    /// Sweeps per move, at most (4).
    pub max_slides: u32,
    /// Ground is walkable when its normal's height (its cosine with up)
    /// is at least this: 0.643 is 50° (D119: a cosine, not an angle, so
    /// nothing calls `acos`).
    pub walkable_cos: f32,
    /// The highest step it walks up (0.35 m).
    pub step_height: f32,
    /// How far down it looks for ground to stay on when walking off a
    /// small step or down a slope (0.3 m, plus what the slope limit
    /// allows over the move).
    pub snap_distance: f32,
}

impl Default for Mover {
    fn default() -> Mover {
        Mover {
            radius: 0.35,
            half_height: 0.55,
            skin: 0.01,
            max_slides: 4,
            walkable_cos: 0.643,
            step_height: 0.35,
            snap_distance: 0.3,
        }
    }
}

/// What one sweep found.
#[derive(Clone, Copy)]
struct Cast {
    t: f32,
    hit: Option<Hit>,
    /// The face normal of a level triangle hit (for walkable edges).
    face: Vec3,
}

impl Mover {
    /// The capsule at `center`.
    #[inline]
    #[must_use]
    pub fn capsule(&self, center: Vec3) -> Capsule {
        Capsule::upright(center, self.half_height, self.radius)
    }

    /// The lowest point of the capsule at `center` (its feet).
    #[inline]
    #[must_use]
    pub fn feet(&self, center: Vec3) -> Vec3 {
        center - Vec3::new(0.0, self.half_height + self.radius, 0.0)
    }

    /// Moves the capsule at `from` by `motion` (this tick's walk plus
    /// gravity), stopping at and sliding along what it meets. Pushes what
    /// it touched onto `hits` (reserve ~16; it isn't cleared).
    ///
    /// When `was_grounded` (and not moving up), the move goes up a step,
    /// across, then down onto walkable ground: stairs climb, small drops
    /// and downhill slopes keep the feet on the ground, and slopes too
    /// steep to walk act as walls. Otherwise (jumping, falling) it slides
    /// along everything. Afterwards anything still inside the level
    /// pushes the capsule out (the recovery step), and a short probe says
    /// whether it stands on walkable ground.
    pub fn move_by(
        &self,
        world: Obstacles<'_>,
        from: Vec3,
        motion: Vec3,
        was_grounded: bool,
        hits: &mut Vec<Hit>,
    ) -> Moved {
        let up = Vec3::Y;
        let horizontal = Vec3::new(motion.x, 0.0, motion.z);
        let flat_len = horizontal.length();
        let mut ground: Option<Vec3> = None;

        let mut p = from;
        let mut stepped = false;
        if was_grounded && motion.y <= 0.0 && self.step_height > 0.0 {
            // Up, across, down (PhysX's controller works this way).
            if let Some((q, n)) = self.step(world, from, horizontal, flat_len, motion.y, hits) {
                p = q;
                ground = Some(n);
                stepped = true;
            }
        }
        if !stepped {
            // In the air, or nothing walkable below: a plain move.
            p = self.slide(world, from, motion, was_grounded, hits);
        }

        // Recovery (D119): push out of whatever the slides left us in
        // (the creases of three surfaces at very high speed).
        let mut recovered = 0.0;
        if let Some(level) = world.level {
            for _ in 0..4 {
                let Some(c) = level.deepest(&self.capsule(p), self.skin * 0.5) else {
                    break;
                };
                let push = -c.separation + self.skin * 0.5;
                p += c.normal * push;
                recovered += push;
            }
        }

        // The ground probe: a short sweep down.
        if ground.is_none() {
            let probe = self.skin * 2.0 + 0.02;
            let c = self.cast(world, p, -up * probe);
            if let Some(h) = c.hit
                && self.walkable(&c, world, p - up * (c.t * probe))
            {
                ground = Some(h.normal);
            }
        }
        Moved {
            position: p,
            grounded: ground.is_some(),
            ground_normal: ground.unwrap_or(up),
            recovered,
        }
    }

    /// A grounded move: up a step, across, down onto walkable ground. `None` (and its hits dropped) if there is none
    /// within reach below.
    fn step(
        &self,
        world: Obstacles<'_>,
        from: Vec3,
        across: Vec3,
        len: f32,
        fall: f32,
        hits: &mut Vec<Hit>,
    ) -> Option<(Vec3, Vec3)> {
        let up = Vec3::Y;
        let mark = hits.len();
        let c = self.cast(world, from, up * self.step_height);
        let raised = from + up * self.travel(c.t, self.step_height);
        let over = if len > 1e-6 {
            self.slide(world, raised, across, true, hits)
        } else {
            raised
        };
        // Down: back to where we started, then the drop a walkable slope
        // makes over this move, a snap and this move's fall.
        let cw = self.walkable_cos;
        let slope_tan = (1.0 - cw * cw).max(0.0).sqrt() / cw.max(1e-3);
        let drop = (raised.y - from.y) + self.snap_distance + len * slope_tan - fall;
        let c = self.cast(world, over, -up * drop);
        let landed = over - up * self.travel(c.t, drop);
        if let Some(h) = c.hit
            && self.walkable(&c, world, over - up * (c.t * drop))
            && from.y - landed.y <= self.snap_drop(&c, &h, len) - fall
        {
            hits.push(h);
            Some((landed, h.normal))
        } else {
            hits.truncate(mark);
            None
        }
    }

    /// How far below the start a grounded move may end: the snap, plus
    /// the drop of the slope it lands on over the move. Ground that is
    /// flat but further down is a ledge to fall from, not a slope to
    /// follow (or a fast move off a box would land at its foot at once).
    fn snap_drop(&self, c: &Cast, h: &Hit, flat_len: f32) -> f32 {
        let ny = c.face.y.abs().max(h.normal.y).clamp(1e-3, 1.0);
        let tan = (1.0 - ny * ny).max(0.0).sqrt() / ny;
        self.snap_distance + self.skin + flat_len * tan
    }

    /// How far to go along a sweep of `len` that touched at `t`: a skin
    /// short of the touch.
    #[inline]
    fn travel(&self, t: f32, len: f32) -> f32 {
        if t >= 1.0 {
            len
        } else {
            (t * len - self.skin).max(0.0)
        }
    }

    /// Sweep and slide (D119): sweep, stop a skin short, slide along the
    /// plane hit (along the crease of two), up to `max_slides` times.
    /// `walls`: slopes too steep to walk act as upright walls, so the
    /// slide can't climb them.
    fn slide(
        &self,
        world: Obstacles<'_>,
        from: Vec3,
        motion: Vec3,
        walls: bool,
        hits: &mut Vec<Hit>,
    ) -> Vec3 {
        let mut p = from;
        let mut rem = motion;
        let mut planes = [Vec3::ZERO; 4];
        let mut np = 0;
        for _ in 0..self.max_slides {
            let len = rem.length();
            if len < 1e-6 {
                break;
            }
            let c = self.cast(world, p, rem);
            let Some(h) = c.hit else {
                p += rem;
                break;
            };
            p += rem * (self.travel(c.t, len) / len);
            hits.push(h);
            let mut n = h.normal;
            if walls && n.y >= 0.0 && n.y < self.walkable_cos {
                let flat = Vec3::new(n.x, 0.0, n.z);
                if flat.length_squared() > 1e-8 {
                    n = flat.normalize();
                }
            }
            rem *= 1.0 - c.t;
            rem -= n * rem.dot(n).min(0.0);
            // Into an earlier plane: along the crease of the two; into a
            // third: stop.
            for &pn in &planes[..np] {
                if rem.dot(pn) < -1e-7 {
                    let crease = n.cross(pn).normalize_or_zero();
                    rem = crease * rem.dot(crease);
                    break;
                }
            }
            if planes[..np].iter().any(|&pn| rem.dot(pn) < -1e-6) {
                rem = Vec3::ZERO;
            }
            if np < planes.len() {
                planes[np] = n;
                np += 1;
            }
        }
        p
    }

    /// The capsule at `p` swept by `d` against the level and the bodies:
    /// the nearest touch (the level wins a tie).
    fn cast(&self, world: Obstacles<'_>, p: Vec3, d: Vec3) -> Cast {
        let cap = self.capsule(p);
        let mut best = Cast {
            t: 1.0,
            hit: None,
            face: Vec3::ZERO,
        };
        if let Some(level) = world.level
            && let Some(h) = level.sweep_capsule(&cap, d)
        {
            best = Cast {
                t: h.t,
                hit: Some(Hit {
                    what: Touched::Level(h.triangle),
                    point: h.point,
                    normal: h.normal,
                }),
                face: level.triangle(h.triangle).normal(),
            };
        }
        if let Some(grid) = world.bodies
            && let Some((id, t)) = grid.sweep_capsule(&cap, d, world.skip)
            && (best.hit.is_none() || t < best.t)
            && let Some(b) = grid.body(id)
        {
            let moved = cap.translated(d * t);
            let other = b.capsule();
            let (_, _, c1, c2) = closest_points_segments(moved.a, moved.b, other.a, other.b);
            let n = (c1 - c2).normalize_or_zero();
            let n = if n == Vec3::ZERO {
                -d.normalize_or_zero()
            } else {
                n
            };
            best = Cast {
                t,
                hit: Some(Hit {
                    what: Touched::Body(id),
                    point: c2 + n * other.radius,
                    normal: n,
                }),
                face: Vec3::ZERO,
            };
        }
        best
    }

    /// True if what `c` hit is ground to stand on: its contact normal is
    /// walkable, or (a stair's edge, where the contact leans) the
    /// triangle's own face is, and some walkable face lies right under
    /// the capsule at `at`.
    fn walkable(&self, c: &Cast, world: Obstacles<'_>, at: Vec3) -> bool {
        let Some(h) = c.hit else { return false };
        if !matches!(h.what, Touched::Level(_)) {
            return false;
        }
        if h.normal.y >= self.walkable_cos || c.face.y.abs() >= self.walkable_cos {
            return h.normal.y > 0.0;
        }
        // An edge between a riser and a tread: look for the tread.
        let Some(level) = world.level else {
            return false;
        };
        let cap = self.capsule(at);
        let reach = self.radius + self.skin * 3.0;
        let b = cap.bounds();
        let m = Vec3::splat(self.skin * 3.0);
        let mut found = false;
        level.for_each_in_box(b.min - m, b.max + m, |_, t| {
            if found {
                return;
            }
            let f = t.normal();
            if f.y.abs() < self.walkable_cos {
                return;
            }
            let (d2, on_seg, on_tri) =
                crate::shapes::closest_points_segment_triangle(cap.a, cap.b, t);
            found = d2 < reach * reach && on_tri.y < on_seg.y;
        });
        found
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shapes::Triangle;

    /// A floor at y = 0 and a wall at x = 2, a step 0.3 high from z = 2.
    fn room() -> Level {
        let mut t = Vec::new();
        let quad = |t: &mut Vec<Triangle>, a: Vec3, b: Vec3, c: Vec3, d: Vec3| {
            t.push(Triangle::new(a, b, c));
            t.push(Triangle::new(a, c, d));
        };
        let v = Vec3::new;
        quad(
            &mut t,
            v(-10.0, 0.0, -10.0),
            v(-10.0, 0.0, 2.0),
            v(10.0, 0.0, 2.0),
            v(10.0, 0.0, -10.0),
        );
        quad(
            &mut t,
            v(-10.0, 0.3, 2.0),
            v(-10.0, 0.3, 10.0),
            v(10.0, 0.3, 10.0),
            v(10.0, 0.3, 2.0),
        );
        quad(
            &mut t,
            v(-10.0, 0.0, 2.0),
            v(-10.0, 0.3, 2.0),
            v(10.0, 0.3, 2.0),
            v(10.0, 0.0, 2.0),
        );
        quad(
            &mut t,
            v(2.0, -1.0, -10.0),
            v(2.0, 5.0, -10.0),
            v(2.0, 5.0, 10.0),
            v(2.0, -1.0, 10.0),
        );
        Level::build(&t)
    }

    #[test]
    fn walks_stops_at_walls_and_climbs_steps() {
        let level = room();
        let m = Mover::default();
        let mut hits = Vec::new();
        let stand = 0.9 + 0.005;
        let mut p = Vec3::new(0.0, stand, 0.0);
        let mut grounded = true;
        // Walk +X into the wall at x = 2.
        for _ in 0..60 {
            let r = m.move_by(
                Obstacles::level(&level),
                p,
                Vec3::new(0.1, -0.01, 0.0),
                grounded,
                &mut hits,
            );
            p = r.position;
            grounded = r.grounded;
        }
        assert!(grounded);
        assert!(
            p.x < 2.0 - m.radius + 1e-3 && p.x > 2.0 - m.radius - 0.05,
            "{p:?}"
        );
        assert!((p.y - 0.9).abs() < 0.02, "{p:?}");
        // Walk +Z up the 0.3 m step.
        for _ in 0..60 {
            let r = m.move_by(
                Obstacles::level(&level),
                p,
                Vec3::new(0.0, -0.01, 0.1),
                grounded,
                &mut hits,
            );
            p = r.position;
            grounded = r.grounded;
        }
        assert!(grounded, "{p:?}");
        assert!(p.z > 5.9 && (p.y - 1.2).abs() < 0.02, "{p:?}");
    }

    /// A floor at y = 0 and a ramp of `degrees` rising along −Z from z = 0
    /// to a platform 3 m up.
    fn ramp(degrees: f32) -> Level {
        let (s, c) = kiln_math::sin_cos(degrees * std::f32::consts::PI / 180.0);
        let run = 3.0 * c / s;
        let v = Vec3::new;
        let t = [
            Triangle::new(v(-10.0, 0.0, 0.0), v(10.0, 0.0, 0.0), v(10.0, 0.0, 10.0)),
            Triangle::new(v(-10.0, 0.0, 0.0), v(10.0, 0.0, 10.0), v(-10.0, 0.0, 10.0)),
            Triangle::new(v(-10.0, 0.0, 0.0), v(-10.0, 3.0, -run), v(10.0, 3.0, -run)),
            Triangle::new(v(-10.0, 0.0, 0.0), v(10.0, 3.0, -run), v(10.0, 0.0, 0.0)),
            Triangle::new(
                v(-10.0, 3.0, -run),
                v(-10.0, 3.0, -run - 30.0),
                v(10.0, 3.0, -run - 30.0),
            ),
            Triangle::new(
                v(-10.0, 3.0, -run),
                v(10.0, 3.0, -run - 30.0),
                v(10.0, 3.0, -run),
            ),
        ];
        Level::build(&t)
    }

    /// Walks −Z for 3 s at 5 m/s from 2 m before the ramp's foot, with
    /// gravity; returns where it ended and the highest it got.
    fn climb(level: &Level) -> (Vec3, f32) {
        let m = Mover::default();
        let mut hits = Vec::new();
        let (mut p, mut vy, mut grounded, mut top) =
            (Vec3::new(0.0, 0.905, 2.0), 0.0f32, true, 0.0f32);
        for _ in 0..180 {
            vy = if grounded { 0.0 } else { vy - 20.0 / 60.0 };
            let motion = Vec3::new(0.0, vy / 60.0, -5.0 / 60.0);
            let r = m.move_by(Obstacles::level(level), p, motion, grounded, &mut hits);
            (p, grounded) = (r.position, r.grounded);
            top = top.max(p.y);
        }
        (p, top)
    }

    #[test]
    fn walkable_slopes_are_climbed_and_steep_ones_are_not() {
        // The limit is 50° (`walkable_cos` 0.643).
        for degrees in [20.0, 40.0, 48.0] {
            let (p, _) = climb(&ramp(degrees));
            assert!(p.y > 3.0, "{degrees}°: stuck at {p:?}");
        }
        for degrees in [55.0, 70.0] {
            let (p, top) = climb(&ramp(degrees));
            assert!(top < 1.6, "{degrees}°: climbed to {top} ({p:?})");
        }
    }
}
