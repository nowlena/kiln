use crate::{Mat4, Vec3, Vec4};

/// The part of the world a camera can see: a pyramid with its tip cut off,
/// stored as the 5 planes around it (left, right, bottom, top, near).
/// There is no far plane: kiln's projection reaches to infinity (D5).
///
/// Used to skip what is off screen ("culling"). The GPU culls the scene's
/// instances with these same planes (D74); this type is for CPU-side
/// questions and is what the GPU's answer is tested against.
///
/// ```
/// use kiln_math::{Frustum, Mat4, Vec3};
/// let proj = Mat4::perspective_infinite_reverse_rh(1.0, 16.0 / 9.0, 0.1);
/// let view = Mat4::look_to_rh(Vec3::ZERO, -Vec3::Z, Vec3::Y);
/// let f = Frustum::from_view_proj(&(proj * view));
/// assert!(f.intersects_sphere(Vec3::new(0.0, 0.0, -10.0), 1.0)); // ahead
/// assert!(!f.intersects_sphere(Vec3::new(0.0, 0.0, 10.0), 1.0)); // behind
/// ```
#[derive(Clone, Copy, Debug, PartialEq)]
#[repr(C)]
pub struct Frustum {
    /// Left, right, bottom, top, near. Each is `(nx, ny, nz, d)` with a
    /// unit normal pointing *into* the frustum: a point `p` is on the
    /// inside of a plane when `n · p + d >= 0`, and that sum is its
    /// distance from the plane.
    pub planes: [Vec4; 5],
}

impl Frustum {
    /// The frustum of a view-projection matrix (`proj * view`) built with
    /// [`Mat4::perspective_infinite_reverse_rh`] or
    /// [`Mat4::frustum_infinite_reverse_rh`] (off centre).
    ///
    /// How: a point is on screen when its clip-space position has
    /// `-w <= x <= w`, `-w <= y <= w` and `z <= w` (not nearer than the
    /// near plane). Each of those is one plane, read straight off the
    /// matrix's rows (Gribb and Hartmann's method).
    #[must_use]
    pub fn from_view_proj(view_proj: &Mat4) -> Frustum {
        let [c0, c1, c2, c3] = view_proj.cols;
        let row = |i: usize| match i {
            0 => Vec4::new(c0.x, c1.x, c2.x, c3.x),
            1 => Vec4::new(c0.y, c1.y, c2.y, c3.y),
            2 => Vec4::new(c0.z, c1.z, c2.z, c3.z),
            _ => Vec4::new(c0.w, c1.w, c2.w, c3.w),
        };
        let (x, y, z, w) = (row(0), row(1), row(2), row(3));
        // Divide by the normal's length, so `n · p + d` is a distance.
        let unit = |p: Vec4| {
            let len = (p.x * p.x + p.y * p.y + p.z * p.z).sqrt();
            debug_assert!(len > 0.0, "not a perspective view-projection");
            p * (1.0 / len)
        };
        Frustum {
            planes: [
                unit(w + x),
                unit(w - x),
                unit(w + y),
                unit(w - y),
                unit(w - z),
            ],
        }
    }

    /// How far inside the frustum `point` is: its distance to the nearest
    /// plane, negative when it is outside (then at least that far out).
    #[inline]
    #[must_use]
    pub fn signed_distance(&self, point: Vec3) -> f32 {
        let mut least = f32::INFINITY;
        for p in &self.planes {
            let d = p.x * point.x + p.y * point.y + p.z * point.z + p.w;
            least = least.min(d);
        }
        least
    }

    /// Whether any part of a sphere might be in view. `false` means it is
    /// certainly out of view (wholly beyond one plane). `true` can be
    /// wrong for a sphere just off a corner, where it is outside but not
    /// beyond any single plane: the usual, cheap test, which only ever
    /// errs towards drawing a little too much.
    #[inline]
    #[must_use]
    pub fn intersects_sphere(&self, center: Vec3, radius: f32) -> bool {
        self.signed_distance(center) >= -radius
    }

    /// Whether `point` is in view.
    #[inline]
    #[must_use]
    pub fn contains_point(&self, point: Vec3) -> bool {
        self.signed_distance(point) >= 0.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Looking down -Z from the origin, 90° tall, square, near 1.
    fn simple() -> Frustum {
        let proj = Mat4::perspective_infinite_reverse_rh(std::f32::consts::FRAC_PI_2, 1.0, 1.0);
        Frustum::from_view_proj(&proj)
    }

    #[test]
    fn planes_are_unit_and_point_inwards() {
        let f = simple();
        for p in f.planes {
            let len = (p.x * p.x + p.y * p.y + p.z * p.z).sqrt();
            assert!((len - 1.0).abs() < 1e-6);
        }
        // A point well inside is on the inner side of every plane.
        assert!(f.signed_distance(Vec3::new(0.0, 0.0, -10.0)) > 0.0);
        // Near plane: z = -1, facing -Z.
        let near = f.planes[4];
        assert!(near.abs_diff_eq(Vec4::new(0.0, 0.0, -1.0, -1.0), 1e-6));
    }

    #[test]
    fn each_plane_rejects_what_is_beyond_it() {
        let f = simple();
        // With a 90° view the sides are the planes |x| = -z and |y| = -z.
        assert!(f.contains_point(Vec3::new(0.0, 0.0, -5.0)));
        assert!(f.contains_point(Vec3::new(4.9, 0.0, -5.0)));
        assert!(!f.contains_point(Vec3::new(5.1, 0.0, -5.0)), "right");
        assert!(!f.contains_point(Vec3::new(-5.1, 0.0, -5.0)), "left");
        assert!(!f.contains_point(Vec3::new(0.0, 5.1, -5.0)), "top");
        assert!(!f.contains_point(Vec3::new(0.0, -5.1, -5.0)), "bottom");
        assert!(!f.contains_point(Vec3::new(0.0, 0.0, -0.9)), "near");
        assert!(!f.contains_point(Vec3::new(0.0, 0.0, 3.0)), "behind");
        // No far plane.
        assert!(f.contains_point(Vec3::new(0.0, 0.0, -1.0e9)));
    }

    /// An off-centre frustum (D132's shift lens) culls by its own edges:
    /// a 4 × 2 window 3 above the line of sight, 10 away.
    #[test]
    fn off_centre_planes() {
        let n = 1.0;
        let proj = Mat4::frustum_infinite_reverse_rh(-0.2, 0.2, 0.2, 0.4, n);
        let f = Frustum::from_view_proj(&proj);
        assert!(f.contains_point(Vec3::new(0.0, 3.0, -10.0)));
        assert!(f.contains_point(Vec3::new(1.9, 3.9, -10.0)));
        assert!(
            !f.contains_point(Vec3::new(0.0, 0.0, -10.0)),
            "the line of sight is below it"
        );
        assert!(!f.contains_point(Vec3::new(0.0, 4.1, -10.0)), "top");
        assert!(!f.contains_point(Vec3::new(0.0, 1.9, -10.0)), "bottom");
        assert!(!f.contains_point(Vec3::new(2.1, 3.0, -10.0)), "right");
        assert!(!f.contains_point(Vec3::new(0.0, 0.3, -0.5)), "near");
    }

    #[test]
    fn a_sphere_counts_when_it_reaches_in() {
        let f = simple();
        // 1 m right of the right-hand plane, measured along x: 0.707 m
        // away from it.
        let c = Vec3::new(6.0, 0.0, -5.0);
        assert!((f.signed_distance(c) + 0.5f32.sqrt()).abs() < 1e-5);
        assert!(!f.intersects_sphere(c, 0.70));
        assert!(f.intersects_sphere(c, 0.71));
        // Behind the camera but big enough to poke through the near plane.
        assert!(f.intersects_sphere(Vec3::new(0.0, 0.0, 1.0), 2.5));
        assert!(!f.intersects_sphere(Vec3::new(0.0, 0.0, 1.0), 1.5));
    }
}
