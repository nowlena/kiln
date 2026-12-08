use crate::Vec3;

/// An axis-aligned bounding box: the smallest box, with sides parallel to
/// the X, Y and Z axes, that holds something. The cheapest 3D shape to test
/// for overlap, so it's the first test in most collision checks.
#[derive(Clone, Copy, Debug, PartialEq, Default)]
#[repr(C)]
pub struct Aabb {
    /// The corner with the smallest coordinates.
    pub min: Vec3,
    /// The corner with the largest coordinates.
    pub max: Vec3,
}

impl Aabb {
    /// Creates a box from its two corners. Each component of `min` must be
    /// at most the same component of `max`.
    #[inline]
    #[must_use]
    pub fn new(min: Vec3, max: Vec3) -> Aabb {
        debug_assert!(min.x <= max.x && min.y <= max.y && min.z <= max.z);
        Aabb { min, max }
    }

    /// Creates a box from its centre and half its size along each axis.
    #[inline]
    #[must_use]
    pub fn from_center_half_extents(center: Vec3, half: Vec3) -> Aabb {
        Aabb::new(center - half, center + half)
    }

    /// The smallest box holding all `points`, or `None` if there are none.
    #[must_use]
    pub fn from_points(points: &[Vec3]) -> Option<Aabb> {
        let (first, rest) = points.split_first()?;
        let (min, max) = rest
            .iter()
            .fold((*first, *first), |(lo, hi), &p| (lo.min(p), hi.max(p)));
        Some(Aabb { min, max })
    }

    /// The centre point.
    #[inline]
    #[must_use]
    pub fn center(self) -> Vec3 {
        (self.min + self.max) * 0.5
    }

    /// Half the size along each axis.
    #[inline]
    #[must_use]
    pub fn half_extents(self) -> Vec3 {
        (self.max - self.min) * 0.5
    }

    /// True if the two boxes overlap. Boxes that only touch (share a face,
    /// edge or corner) do **not** count as overlapping.
    #[inline]
    #[must_use]
    pub fn overlaps(self, o: Aabb) -> bool {
        self.min.x < o.max.x
            && o.min.x < self.max.x
            && self.min.y < o.max.y
            && o.min.y < self.max.y
            && self.min.z < o.max.z
            && o.min.z < self.max.z
    }

    /// True if `p` is inside the box or on its surface.
    #[inline]
    #[must_use]
    pub fn contains_point(self, p: Vec3) -> bool {
        p.x >= self.min.x
            && p.x <= self.max.x
            && p.y >= self.min.y
            && p.y <= self.max.y
            && p.z >= self.min.z
            && p.z <= self.max.z
    }

    /// The point in (or on) the box closest to `p`. The basis of
    /// sphere-against-box collision: the sphere hits the box if this point is
    /// within its radius.
    #[inline]
    #[must_use]
    pub fn closest_point(self, p: Vec3) -> Vec3 {
        p.max(self.min).min(self.max)
    }

    /// The smallest box holding both boxes.
    #[inline]
    #[must_use]
    pub fn union(self, o: Aabb) -> Aabb {
        Aabb {
            min: self.min.min(o.min),
            max: self.max.max(o.max),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unit_at(x: f32) -> Aabb {
        Aabb::new(Vec3::new(x, 0.0, 0.0), Vec3::new(x + 1.0, 1.0, 1.0))
    }

    #[test]
    fn overlap_touching_and_apart() {
        assert!(unit_at(0.0).overlaps(unit_at(0.5)));
        assert!(
            !unit_at(0.0).overlaps(unit_at(1.0)),
            "touching is not overlapping"
        );
        assert!(!unit_at(0.0).overlaps(unit_at(2.0)));
    }

    #[test]
    fn from_points_and_center() {
        let b = Aabb::from_points(&[Vec3::new(1.0, -2.0, 3.0), Vec3::new(-1.0, 4.0, 0.0)]).unwrap();
        assert_eq!(b.min, Vec3::new(-1.0, -2.0, 0.0));
        assert_eq!(b.max, Vec3::new(1.0, 4.0, 3.0));
        assert_eq!(b.center(), Vec3::new(0.0, 1.0, 1.5));
        assert!(Aabb::from_points(&[]).is_none());
    }

    #[test]
    fn closest_point_clamps() {
        let b = unit_at(0.0);
        assert_eq!(
            b.closest_point(Vec3::new(5.0, 0.5, -3.0)),
            Vec3::new(1.0, 0.5, 0.0)
        );
        assert_eq!(b.closest_point(Vec3::splat(0.5)), Vec3::splat(0.5));
    }
}
