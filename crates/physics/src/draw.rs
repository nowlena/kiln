//! Debug draw for physics (through `kiln-debug`, D53): shapes, bodies,
//! the level's triangles near a point, sweeps, hits and contacts. Like
//! every debug-draw call, safe from any thread, kept for the tick when
//! called in a tick.
//!
//! Without the `debug-draw` feature every function here is empty, so a
//! game (or the baker) without debug draw pays nothing.

#![cfg_attr(not(feature = "debug-draw"), allow(unused_variables))]

use crate::grid::{Body, Grid};
use crate::level::Level;
use crate::mover::{Hit, Touched};
use crate::shapes::{Capsule, Obb, Sphere, Triangle};
#[cfg(feature = "debug-draw")]
use kiln_math::Mat4;
use kiln_math::{Aabb, Color, Vec3};

/// Colours the helpers use, so a picture reads the same everywhere.
pub mod colors {
    use kiln_math::Color;
    /// Bodies of a grid.
    pub const BODY: Color = Color::rgba(120, 200, 255, 160);
    /// The level's triangles.
    pub const LEVEL: Color = Color::rgba(160, 160, 170, 110);
    /// A character's capsule.
    pub const CHARACTER: Color = Color::rgb(255, 210, 80);
    /// A hit point and its normal.
    pub const HIT: Color = Color::rgb(255, 80, 80);
    /// Ground under a character.
    pub const GROUND: Color = Color::rgb(90, 230, 120);
}

/// A sphere.
#[inline]
pub fn sphere(s: Sphere, color: Color) {
    #[cfg(feature = "debug-draw")]
    kiln_debug::sphere(s.center, s.radius, color);
}

/// A capsule.
#[inline]
pub fn capsule(c: &Capsule, color: Color) {
    #[cfg(feature = "debug-draw")]
    kiln_debug::capsule(c.a, c.b, c.radius, color);
}

/// A box.
#[inline]
pub fn obb(o: &Obb, color: Color) {
    #[cfg(feature = "debug-draw")]
    kiln_debug::obb(
        &Mat4::from_scale_rotation_translation(o.half_extents, o.rotation, o.center),
        color,
    );
}

/// A triangle's edges.
#[inline]
pub fn triangle(t: &Triangle, color: Color) {
    #[cfg(feature = "debug-draw")]
    {
        kiln_debug::line(t.a, t.b, color);
        kiln_debug::line(t.b, t.c, color);
        kiln_debug::line(t.c, t.a, color);
    }
}

/// A body: its capsule, or its sphere.
pub fn body(b: Body, color: Color) {
    if b.half_height > 0.0 {
        capsule(&b.capsule(), color);
    } else {
        sphere(Sphere::new(b.center, b.radius), color);
    }
}

/// Every body of a grid within `radius` of `near` (a ground circle each:
/// cheap enough for thousands).
pub fn grid(g: &Grid, near: Vec3, radius: f32, color: Color) {
    #[cfg(feature = "debug-draw")]
    {
        for (_, b) in g.bodies() {
            let d = b.center - near;
            if d.x * d.x + d.z * d.z < radius * radius {
                kiln_debug::circle(b.center, Vec3::X, Vec3::Z, b.radius, color);
            }
        }
    }
}

/// The level's triangles in the box `b` (at most `limit` of them, so a
/// big box can't fill the debug queue).
pub fn level(l: &Level, b: Aabb, limit: usize, color: Color) {
    let mut n = 0;
    l.for_each_in_box(b.min, b.max, |_, t| {
        if n < limit {
            triangle(t, color);
            n += 1;
        }
    });
}

/// A sweep: the shape where it started, where it stopped (fraction `t`
/// of `d`), and a line between.
pub fn sweep(c: &Capsule, d: Vec3, t: f32, color: Color) {
    capsule(c, color);
    capsule(&c.translated(d * t), color);
    #[cfg(feature = "debug-draw")]
    kiln_debug::line(c.center(), c.center() + d * t, color);
}

/// What a move touched: a cross at each point and an arrow along its
/// normal; the level's triangle outlined.
pub fn hits(level: Option<&Level>, hits: &[Hit], color: Color) {
    for h in hits {
        #[cfg(feature = "debug-draw")]
        {
            kiln_debug::cross(h.point, 0.08, color);
            kiln_debug::arrow(h.point, h.point + h.normal * 0.3, color);
        }
        if let (Some(l), Touched::Level(k)) = (level, h.what) {
            triangle(l.triangle(k), color);
        }
    }
}
