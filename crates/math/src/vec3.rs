use crate::Vec4;

/// A 3D vector: a position, a direction, a velocity or a colour.
///
/// Three plain `f32`s, 12 bytes. A 16-byte padded version was measured to be
/// no faster (see docs/DECISIONS.md), so there isn't one.
#[derive(Clone, Copy, Debug, PartialEq, Default)]
#[repr(C)]
pub struct Vec3 {
    /// Right (+X).
    pub x: f32,
    /// Up (+Y).
    pub y: f32,
    /// Toward the viewer (+Z). The camera looks down -Z.
    pub z: f32,
}

const _: () = assert!(size_of::<Vec3>() == 12);

impl_vec_ops!(Vec3 { x, y, z });
impl_vec_common!(Vec3 { x, y, z });

impl Vec3 {
    /// Unit vector along +X (right).
    pub const X: Vec3 = Vec3::new(1.0, 0.0, 0.0);
    /// Unit vector along +Y (up).
    pub const Y: Vec3 = Vec3::new(0.0, 1.0, 0.0);
    /// Unit vector along +Z (toward the viewer).
    pub const Z: Vec3 = Vec3::new(0.0, 0.0, 1.0);
    /// Unit vector along -X (left).
    pub const NEG_X: Vec3 = Vec3::new(-1.0, 0.0, 0.0);
    /// Unit vector along -Y (down).
    pub const NEG_Y: Vec3 = Vec3::new(0.0, -1.0, 0.0);
    /// Unit vector along -Z (forward, away from the viewer).
    pub const NEG_Z: Vec3 = Vec3::new(0.0, 0.0, -1.0);

    /// Cross product: a vector perpendicular to both inputs, following the
    /// right-hand rule (`X.cross(Y) == Z`). Its length is the area of the
    /// parallelogram the two span. Used for surface normals and building
    /// camera axes.
    #[inline]
    #[must_use]
    pub fn cross(self, o: Vec3) -> Vec3 {
        Vec3 {
            x: self.y * o.z - self.z * o.y,
            y: self.z * o.x - self.x * o.z,
            z: self.x * o.y - self.y * o.x,
        }
    }

    /// Adds a `w` component. `w = 1` makes a point (matrices move it);
    /// `w = 0` makes a direction (matrices only rotate and scale it).
    #[inline]
    #[must_use]
    pub const fn extend(self, w: f32) -> Vec4 {
        Vec4::new(self.x, self.y, self.z, w)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cross_follows_right_hand_rule() {
        assert_eq!(Vec3::X.cross(Vec3::Y), Vec3::Z);
        assert_eq!(Vec3::Y.cross(Vec3::Z), Vec3::X);
        assert_eq!(Vec3::Z.cross(Vec3::X), Vec3::Y);
        assert_eq!(Vec3::Y.cross(Vec3::X), Vec3::NEG_Z);
    }

    #[test]
    fn cross_is_perpendicular() {
        let a = Vec3::new(1.0, 2.0, 3.0);
        let b = Vec3::new(-4.0, 0.5, 2.0);
        let c = a.cross(b);
        assert!(c.dot(a).abs() < 1e-5);
        assert!(c.dot(b).abs() < 1e-5);
    }

    #[test]
    fn lengths() {
        let v = Vec3::new(2.0, 3.0, 6.0);
        assert_eq!(v.length(), 7.0);
        assert_eq!(v.length_squared(), 49.0);
        assert!((v.normalize().length() - 1.0).abs() < 1e-6);
        assert_eq!(Vec3::ZERO.normalize_or_zero(), Vec3::ZERO);
    }

    #[test]
    fn lerp_endpoints() {
        let a = Vec3::new(1.0, 2.0, 3.0);
        let b = Vec3::new(5.0, 6.0, 7.0);
        assert_eq!(a.lerp(b, 0.0), a);
        assert_eq!(a.lerp(b, 1.0), b);
        assert_eq!(a.lerp(b, 0.5), Vec3::new(3.0, 4.0, 5.0));
    }
}
