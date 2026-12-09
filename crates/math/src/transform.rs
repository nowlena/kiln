use crate::{Mat4, Quat, Vec3};

/// Where a thing is, how it is turned and how big it is: position,
/// rotation and scale, applied scale first, then rotation, then position
/// (D111).
///
/// The same three things a drawn instance holds, so a moving thing hands
/// its transform to the renderer as it is. Matrices are made only for the
/// GPU ([`to_mat4`](Transform::to_mat4)).
///
/// `parent * child` puts a child's transform (relative to its parent) into
/// the parent's space. **A non-uniform scale is lossy under a rotated
/// child:** a parent stretched along X, with a child turned 45°, would
/// shear the child, and position-rotation-scale can't hold a shear, so the
/// child keeps its own shape and only its size along its own axes changes.
/// Unity accepts the same ("lossy scale"). Keep a parent's scale uniform
/// when its children turn.
///
/// ```
/// use kiln_math::{Quat, Transform, Vec3};
/// let ship = Transform::from_translation(Vec3::new(10.0, 0.0, 0.0))
///     .with_rotation(Quat::from_rotation_y(std::f32::consts::FRAC_PI_2));
/// // A turret 2 m in front of the ship's centre (ships face -Z).
/// let turret = Transform::from_translation(Vec3::new(0.0, 0.0, -2.0));
/// let world = ship * turret;
/// assert!(world.position.abs_diff_eq(Vec3::new(8.0, 0.0, 0.0), 1e-5));
/// ```
#[derive(Clone, Copy, Debug, PartialEq)]
#[repr(C)]
pub struct Transform {
    /// Where it is.
    pub position: Vec3,
    /// How it is turned (unit length).
    pub rotation: Quat,
    /// Its size along its own axes; 1 is the mesh's own size.
    pub scale: Vec3,
}

const _: () = assert!(size_of::<Transform>() == 40);

impl Default for Transform {
    fn default() -> Transform {
        Transform::IDENTITY
    }
}

impl Transform {
    /// At the origin, not turned, scale 1.
    pub const IDENTITY: Transform = Transform {
        position: Vec3::ZERO,
        rotation: Quat::IDENTITY,
        scale: Vec3::ONE,
    };

    /// All three at once.
    #[inline]
    #[must_use]
    pub const fn new(position: Vec3, rotation: Quat, scale: Vec3) -> Transform {
        Transform {
            position,
            rotation,
            scale,
        }
    }

    /// At `position`, not turned, scale 1.
    #[inline]
    #[must_use]
    pub const fn from_translation(position: Vec3) -> Transform {
        Transform {
            position,
            rotation: Quat::IDENTITY,
            scale: Vec3::ONE,
        }
    }

    /// At the origin, turned by `rotation`.
    #[inline]
    #[must_use]
    pub const fn from_rotation(rotation: Quat) -> Transform {
        Transform {
            position: Vec3::ZERO,
            rotation,
            scale: Vec3::ONE,
        }
    }

    /// At the origin, sized by `scale`.
    #[inline]
    #[must_use]
    pub const fn from_scale(scale: Vec3) -> Transform {
        Transform {
            position: Vec3::ZERO,
            rotation: Quat::IDENTITY,
            scale,
        }
    }

    /// The same, turned by `rotation` instead.
    #[inline]
    #[must_use]
    pub const fn with_rotation(mut self, rotation: Quat) -> Transform {
        self.rotation = rotation;
        self
    }

    /// The same, sized by `scale` instead.
    #[inline]
    #[must_use]
    pub const fn with_scale(mut self, scale: Vec3) -> Transform {
        self.scale = scale;
        self
    }

    /// Where `p`, a point in this transform's own space, ends up.
    #[inline]
    #[must_use]
    pub fn transform_point(&self, p: Vec3) -> Vec3 {
        self.position + self.rotation * (self.scale * p)
    }

    /// Where the direction `v` points after rotation and scale (no move).
    #[inline]
    #[must_use]
    pub fn transform_vector(&self, v: Vec3) -> Vec3 {
        self.rotation * (self.scale * v)
    }

    /// Between `self` (at `t` = 0) and `o` (at 1): position and scale in a
    /// straight line, rotation the short way round (nlerp). Draw a thing
    /// between its last two ticks with `prev.lerp(&cur, ctx.alpha)` (D45,
    /// D112).
    #[inline]
    #[must_use]
    pub fn lerp(&self, o: &Transform, t: f32) -> Transform {
        Transform {
            position: self.position.lerp(o.position, t),
            rotation: self.rotation.nlerp(o.rotation, t),
            scale: self.scale.lerp(o.scale, t),
        }
    }

    /// The object-to-world matrix: scale, then rotation, then translation.
    #[inline]
    #[must_use]
    pub fn to_mat4(&self) -> Mat4 {
        Mat4::from_scale_rotation_translation(self.scale, self.rotation, self.position)
    }

    /// True if each part is within `eps` of `o`'s.
    #[must_use]
    pub fn abs_diff_eq(&self, o: &Transform, eps: f32) -> bool {
        self.position.abs_diff_eq(o.position, eps)
            && self.rotation.abs_diff_eq(o.rotation, eps)
            && self.scale.abs_diff_eq(o.scale, eps)
    }
}

/// `parent * child`: the child's transform, given relative to the parent,
/// in the parent's space. Lossy under non-uniform scale (see
/// [`Transform`]).
impl core::ops::Mul for Transform {
    type Output = Transform;
    #[inline]
    fn mul(self, child: Transform) -> Transform {
        Transform {
            position: self.transform_point(child.position),
            rotation: self.rotation * child.rotation,
            scale: self.scale * child.scale,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn some() -> Transform {
        Transform::new(
            Vec3::new(1.0, -2.0, 3.0),
            Quat::from_axis_angle(Vec3::new(1.0, 2.0, 2.0).normalize(), 0.7),
            Vec3::splat(1.5),
        )
    }

    #[test]
    fn identity_changes_nothing() {
        let t = some();
        assert!((Transform::IDENTITY * t).abs_diff_eq(&t, 1e-6));
        assert!((t * Transform::IDENTITY).abs_diff_eq(&t, 1e-6));
    }

    /// With uniform scale, composing transforms matches multiplying their
    /// matrices.
    #[test]
    fn compose_matches_matrices() {
        let a = some();
        let b = Transform::new(
            Vec3::new(-4.0, 0.5, 2.0),
            Quat::from_rotation_z(-1.1),
            Vec3::splat(0.25),
        );
        let m = a.to_mat4() * b.to_mat4();
        let c = (a * b).to_mat4();
        for (x, y) in m.cols.iter().zip(&c.cols) {
            assert!(x.abs_diff_eq(*y, 1e-5), "{x:?} {y:?}");
        }
        let p = Vec3::new(0.3, 0.2, -0.9);
        assert!(
            (a * b)
                .transform_point(p)
                .abs_diff_eq(a.transform_point(b.transform_point(p)), 1e-5)
        );
    }

    #[test]
    fn lerp_ends_are_exact() {
        let a = some();
        let b = Transform::from_translation(Vec3::new(9.0, 9.0, 9.0));
        assert_eq!(a.lerp(&b, 1.0).position, b.position);
        assert_eq!(a.lerp(&b, 0.0).position, a.position);
        let mid = a.lerp(&b, 0.5);
        assert!(
            mid.position
                .abs_diff_eq((a.position + b.position) * 0.5, 1e-6)
        );
        assert!((mid.rotation.length_squared() - 1.0).abs() < 1e-5);
    }
}
