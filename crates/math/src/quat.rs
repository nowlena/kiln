use crate::{Vec3, Vec4, sin_cos};

/// A rotation, stored as a unit quaternion (4 numbers).
///
/// Quaternions don't suffer the "gimbal lock" of yaw/pitch/roll angles, and
/// they combine and blend cheaply. `a * b` means "rotate by `b`, then by `a`",
/// the same order as matrices. Rotate a vector with `q * v`.
///
/// You rarely touch the fields: build quaternions with the `from_*`
/// functions.
#[derive(Clone, Copy, Debug, PartialEq)]
#[repr(C)]
pub struct Quat {
    /// Vector part, X.
    pub x: f32,
    /// Vector part, Y.
    pub y: f32,
    /// Vector part, Z.
    pub z: f32,
    /// Scalar part.
    pub w: f32,
}

const _: () = assert!(size_of::<Quat>() == 16);

impl Default for Quat {
    fn default() -> Self {
        Self::IDENTITY
    }
}

impl Quat {
    /// No rotation.
    pub const IDENTITY: Quat = Quat {
        x: 0.0,
        y: 0.0,
        z: 0.0,
        w: 1.0,
    };

    /// Rotation by `angle` radians around `axis`, which must have length 1.
    /// Right-handed: with the thumb along `axis`, positive angles turn the
    /// way the fingers curl.
    #[inline]
    #[must_use]
    pub fn from_axis_angle(axis: Vec3, angle: f32) -> Quat {
        debug_assert!(
            (axis.length_squared() - 1.0).abs() < 1e-3,
            "axis must be unit length"
        );
        let (s, c) = sin_cos(angle * 0.5);
        let v = axis * s;
        Quat {
            x: v.x,
            y: v.y,
            z: v.z,
            w: c,
        }
    }

    /// Rotation around +X.
    #[inline]
    #[must_use]
    pub fn from_rotation_x(angle: f32) -> Quat {
        Quat::from_axis_angle(Vec3::X, angle)
    }

    /// Rotation around +Y.
    #[inline]
    #[must_use]
    pub fn from_rotation_y(angle: f32) -> Quat {
        Quat::from_axis_angle(Vec3::Y, angle)
    }

    /// Rotation around +Z.
    #[inline]
    #[must_use]
    pub fn from_rotation_z(angle: f32) -> Quat {
        Quat::from_axis_angle(Vec3::Z, angle)
    }

    /// Rotates a vector.
    #[inline]
    #[must_use]
    pub fn mul_vec3(self, v: Vec3) -> Vec3 {
        let b = Vec3::new(self.x, self.y, self.z);
        let w = self.w;
        v * (w * w - b.length_squared()) + b * (2.0 * v.dot(b)) + b.cross(v) * (2.0 * w)
    }

    /// The opposite rotation (for a unit quaternion this is the inverse).
    #[inline]
    #[must_use]
    pub fn conjugate(self) -> Quat {
        Quat {
            x: -self.x,
            y: -self.y,
            z: -self.z,
            w: self.w,
        }
    }

    /// The opposite rotation, also correct for non-unit quaternions.
    #[inline]
    #[must_use]
    pub fn inverse(self) -> Quat {
        let c = self.conjugate();
        let inv = 1.0 / self.length_squared();
        Quat {
            x: c.x * inv,
            y: c.y * inv,
            z: c.z * inv,
            w: c.w * inv,
        }
    }

    /// Dot product of the four components. For unit quaternions, its
    /// absolute value says how similar two rotations are (1 = identical).
    #[inline]
    #[must_use]
    pub fn dot(self, o: Quat) -> f32 {
        self.as_vec4().dot(o.as_vec4())
    }

    /// Squared length. Unit quaternions have 1.
    #[inline]
    #[must_use]
    pub fn length_squared(self) -> f32 {
        self.dot(self)
    }

    /// Rescales to length 1. Do this now and then after many multiplications,
    /// so rounding errors don't build up.
    #[inline]
    #[must_use]
    pub fn normalize(self) -> Quat {
        Quat::from_vec4(self.as_vec4().normalize())
    }

    /// Blends two rotations and renormalizes ("nlerp"). Fast, and smooth enough
    /// for animation and camera smoothing. Always takes the short way round.
    #[must_use]
    pub fn nlerp(self, o: Quat, t: f32) -> Quat {
        let a = self.as_vec4();
        let b = if self.dot(o) < 0.0 {
            -o.as_vec4()
        } else {
            o.as_vec4()
        };
        Quat::from_vec4(a.lerp(b, t).normalize())
    }

    /// True if every component differs from `o`'s by at most `eps`. Note
    /// that `q` and `-q` are the same rotation but do not compare equal.
    #[inline]
    #[must_use]
    pub fn abs_diff_eq(self, o: Quat, eps: f32) -> bool {
        self.as_vec4().abs_diff_eq(o.as_vec4(), eps)
    }

    #[inline]
    fn as_vec4(self) -> Vec4 {
        Vec4::new(self.x, self.y, self.z, self.w)
    }

    #[inline]
    fn from_vec4(v: Vec4) -> Quat {
        Quat {
            x: v.x,
            y: v.y,
            z: v.z,
            w: v.w,
        }
    }
}

impl core::ops::Mul for Quat {
    type Output = Quat;
    /// `a * b`: rotate by `b`, then by `a`.
    #[inline]
    fn mul(self, b: Quat) -> Quat {
        let a = self;
        Quat {
            x: a.w * b.x + a.x * b.w + a.y * b.z - a.z * b.y,
            y: a.w * b.y - a.x * b.z + a.y * b.w + a.z * b.x,
            z: a.w * b.z + a.x * b.y - a.y * b.x + a.z * b.w,
            w: a.w * b.w - a.x * b.x - a.y * b.y - a.z * b.z,
        }
    }
}

impl core::ops::Mul<Vec3> for Quat {
    type Output = Vec3;
    #[inline]
    fn mul(self, v: Vec3) -> Vec3 {
        self.mul_vec3(v)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Mat4;
    use core::f32::consts::FRAC_PI_2;

    const EPS: f32 = 1e-5;

    #[test]
    fn matches_matrix_rotations() {
        let v = Vec3::new(0.3, -1.2, 2.5);
        for angle in [0.0, 0.4, FRAC_PI_2, 2.0, -1.0] {
            let pairs = [
                (Quat::from_rotation_x(angle), Mat4::from_rotation_x(angle)),
                (Quat::from_rotation_y(angle), Mat4::from_rotation_y(angle)),
                (Quat::from_rotation_z(angle), Mat4::from_rotation_z(angle)),
            ];
            for (q, m) in pairs {
                assert!((q * v).abs_diff_eq(m.transform_vector3(v), EPS));
                assert!(Mat4::from_quat(q).abs_diff_eq(&m, EPS));
            }
        }
    }

    #[test]
    fn composition_order_matches_matrices() {
        let a = Quat::from_rotation_x(0.5);
        let b = Quat::from_rotation_y(1.1);
        let v = Vec3::new(1.0, 2.0, 3.0);
        assert!(((a * b) * v).abs_diff_eq(a * (b * v), EPS));
        let m = Mat4::from_quat(a) * Mat4::from_quat(b);
        assert!(Mat4::from_quat(a * b).abs_diff_eq(&m, EPS));
    }

    #[test]
    fn inverse_undoes() {
        let q = Quat::from_axis_angle(Vec3::new(1.0, 2.0, -1.0).normalize(), 0.8);
        let v = Vec3::new(4.0, -1.0, 0.5);
        assert!((q.inverse() * (q * v)).abs_diff_eq(v, EPS));
        assert!((q * q.conjugate()).abs_diff_eq(Quat::IDENTITY, EPS));
    }

    #[test]
    fn nlerp_endpoints_and_short_path() {
        let a = Quat::from_rotation_y(0.2);
        let b = Quat::from_rotation_y(1.0);
        assert!(a.nlerp(b, 0.0).abs_diff_eq(a, EPS));
        assert!(a.nlerp(b, 1.0).abs_diff_eq(b, EPS));
        // -b is the same rotation as b; nlerp must still end at that rotation.
        let neg_b = Quat {
            x: -b.x,
            y: -b.y,
            z: -b.z,
            w: -b.w,
        };
        let v = Vec3::X;
        assert!((a.nlerp(neg_b, 1.0) * v).abs_diff_eq(b * v, EPS));
    }
}
