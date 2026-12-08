use crate::Vec3;

/// A 4D vector. Mostly used as a 3D point or direction with an extra `w`
/// (see [`Vec3::extend`]), and as the columns of a [`crate::Mat4`].
///
/// After a projection matrix, `w` holds the distance from the camera, and
/// dividing `x`, `y`, `z` by it gives perspective.
#[derive(Clone, Copy, Debug, PartialEq, Default)]
#[repr(C)]
pub struct Vec4 {
    /// X component.
    pub x: f32,
    /// Y component.
    pub y: f32,
    /// Z component.
    pub z: f32,
    /// W component: 1 for points, 0 for directions, distance after projection.
    pub w: f32,
}

const _: () = assert!(size_of::<Vec4>() == 16);

impl_vec_ops!(Vec4 { x, y, z, w });
impl_vec_common!(Vec4 { x, y, z, w });

impl Vec4 {
    /// Drops `w`.
    #[inline]
    #[must_use]
    pub const fn truncate(self) -> Vec3 {
        Vec3::new(self.x, self.y, self.z)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extend_truncate_round_trip() {
        let v = Vec3::new(1.0, 2.0, 3.0);
        assert_eq!(v.extend(1.0), Vec4::new(1.0, 2.0, 3.0, 1.0));
        assert_eq!(v.extend(0.0).truncate(), v);
    }

    #[test]
    fn dot_uses_all_four() {
        assert_eq!(Vec4::ONE.dot(Vec4::new(1.0, 2.0, 3.0, 4.0)), 10.0);
    }
}
