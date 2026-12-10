use crate::{Quat, Vec3, Vec4, sin_cos, tan};

/// A 4x4 matrix: a transform that can move, rotate, scale and project.
///
/// Column-major, for column vectors: `m * v` transforms `v`, and `a * b`
/// means "apply `b`, then `a`". So a full vertex transform is
/// `proj * view * model * v`: model space to world, to camera, to clip space.
/// Build `proj * view * model` once per object and reuse it for every vertex.
///
/// Column 3 (`cols[3]`) holds the translation.
#[derive(Clone, Copy, Debug, PartialEq)]
#[repr(C)]
pub struct Mat4 {
    /// The four columns.
    pub cols: [Vec4; 4],
}

const _: () = assert!(size_of::<Mat4>() == 64);

impl Default for Mat4 {
    fn default() -> Self {
        Self::IDENTITY
    }
}

impl Mat4 {
    /// The transform that changes nothing.
    pub const IDENTITY: Mat4 = Mat4::from_cols(
        Vec4::new(1.0, 0.0, 0.0, 0.0),
        Vec4::new(0.0, 1.0, 0.0, 0.0),
        Vec4::new(0.0, 0.0, 1.0, 0.0),
        Vec4::new(0.0, 0.0, 0.0, 1.0),
    );

    /// Creates a matrix from its four columns.
    #[inline]
    #[must_use]
    pub const fn from_cols(c0: Vec4, c1: Vec4, c2: Vec4, c3: Vec4) -> Mat4 {
        Mat4 {
            cols: [c0, c1, c2, c3],
        }
    }

    /// Moves points by `t`. Directions are unaffected.
    #[inline]
    #[must_use]
    pub const fn from_translation(t: Vec3) -> Mat4 {
        let mut m = Mat4::IDENTITY;
        m.cols[3] = t.extend(1.0);
        m
    }

    /// Scales along each axis.
    #[inline]
    #[must_use]
    pub const fn from_scale(s: Vec3) -> Mat4 {
        Mat4::from_cols(
            Vec4::new(s.x, 0.0, 0.0, 0.0),
            Vec4::new(0.0, s.y, 0.0, 0.0),
            Vec4::new(0.0, 0.0, s.z, 0.0),
            Vec4::new(0.0, 0.0, 0.0, 1.0),
        )
    }

    /// Rotates around the X axis by `angle` radians (right-handed: +Y turns
    /// toward +Z).
    #[inline]
    #[must_use]
    pub fn from_rotation_x(angle: f32) -> Mat4 {
        let (s, c) = sin_cos(angle);
        Mat4::from_cols(
            Vec4::new(1.0, 0.0, 0.0, 0.0),
            Vec4::new(0.0, c, s, 0.0),
            Vec4::new(0.0, -s, c, 0.0),
            Vec4::new(0.0, 0.0, 0.0, 1.0),
        )
    }

    /// Rotates around the Y axis by `angle` radians (right-handed: +Z turns
    /// toward +X, so +X turns toward -Z).
    #[inline]
    #[must_use]
    pub fn from_rotation_y(angle: f32) -> Mat4 {
        let (s, c) = sin_cos(angle);
        Mat4::from_cols(
            Vec4::new(c, 0.0, -s, 0.0),
            Vec4::new(0.0, 1.0, 0.0, 0.0),
            Vec4::new(s, 0.0, c, 0.0),
            Vec4::new(0.0, 0.0, 0.0, 1.0),
        )
    }

    /// Rotates around the Z axis by `angle` radians (right-handed: +X turns
    /// toward +Y).
    #[inline]
    #[must_use]
    pub fn from_rotation_z(angle: f32) -> Mat4 {
        let (s, c) = sin_cos(angle);
        Mat4::from_cols(
            Vec4::new(c, s, 0.0, 0.0),
            Vec4::new(-s, c, 0.0, 0.0),
            Vec4::new(0.0, 0.0, 1.0, 0.0),
            Vec4::new(0.0, 0.0, 0.0, 1.0),
        )
    }

    /// The rotation a unit quaternion describes.
    #[inline]
    #[must_use]
    pub fn from_quat(q: Quat) -> Mat4 {
        let (x2, y2, z2) = (q.x + q.x, q.y + q.y, q.z + q.z);
        let (xx, xy, xz) = (q.x * x2, q.x * y2, q.x * z2);
        let (yy, yz, zz) = (q.y * y2, q.y * z2, q.z * z2);
        let (wx, wy, wz) = (q.w * x2, q.w * y2, q.w * z2);
        Mat4::from_cols(
            Vec4::new(1.0 - (yy + zz), xy + wz, xz - wy, 0.0),
            Vec4::new(xy - wz, 1.0 - (xx + zz), yz + wx, 0.0),
            Vec4::new(xz + wy, yz - wx, 1.0 - (xx + yy), 0.0),
            Vec4::new(0.0, 0.0, 0.0, 1.0),
        )
    }

    /// Scale, then rotate, then translate: the usual object-to-world
    /// ("model") matrix.
    #[inline]
    #[must_use]
    pub fn from_scale_rotation_translation(scale: Vec3, rotation: Quat, translation: Vec3) -> Mat4 {
        let r = Mat4::from_quat(rotation);
        Mat4::from_cols(
            r.cols[0] * scale.x,
            r.cols[1] * scale.y,
            r.cols[2] * scale.z,
            translation.extend(1.0),
        )
    }

    /// A view matrix for a camera at `eye` looking in direction `dir`, with
    /// `up` roughly up. It moves the world so the camera sits at the origin
    /// looking down -Z with +Y up.
    ///
    /// `dir` and `up` must not be parallel (debug builds check this).
    #[must_use]
    pub fn look_to_rh(eye: Vec3, dir: Vec3, up: Vec3) -> Mat4 {
        let f = dir.normalize();
        let s = f.cross(up).normalize(); // right
        let u = s.cross(f); // true up
        Mat4::from_cols(
            Vec4::new(s.x, u.x, -f.x, 0.0),
            Vec4::new(s.y, u.y, -f.y, 0.0),
            Vec4::new(s.z, u.z, -f.z, 0.0),
            Vec4::new(-s.dot(eye), -u.dot(eye), f.dot(eye), 1.0),
        )
    }

    /// A view matrix for a camera at `eye` looking at `target`. See
    /// [`Self::look_to_rh`].
    #[must_use]
    pub fn look_at_rh(eye: Vec3, target: Vec3, up: Vec3) -> Mat4 {
        Mat4::look_to_rh(eye, target - eye, up)
    }

    /// The projection matrix kiln uses: perspective, right-handed,
    /// **reversed depth** with an **infinite far plane**.
    ///
    /// - `fov_y`: vertical field of view in radians.
    /// - `aspect`: width / height.
    /// - `near`: distance to the near plane (> 0). Nothing closer is drawn.
    ///
    /// After dividing by `w`, depth is `near / distance`: 1 at the near plane,
    /// falling toward 0 at infinity. Larger depth means closer, so the depth
    /// buffer is cleared to 0 and keeps the larger value. With `f32` depth this
    /// is far more precise than the classic 0..1 layout: measured at 990 m
    /// with a near plane of 0.1 m, the smallest separable gap is 0.07 mm
    /// instead of 58 cm (docs/DECISIONS.md).
    #[must_use]
    pub fn perspective_infinite_reverse_rh(fov_y: f32, aspect: f32, near: f32) -> Mat4 {
        debug_assert!(near > 0.0 && aspect > 0.0 && fov_y > 0.0);
        let f = 1.0 / tan(0.5 * fov_y);
        Mat4::from_cols(
            Vec4::new(f / aspect, 0.0, 0.0, 0.0),
            Vec4::new(0.0, f, 0.0, 0.0),
            Vec4::new(0.0, 0.0, 0.0, -1.0),
            Vec4::new(0.0, 0.0, near, 0.0),
        )
    }

    /// [`Self::perspective_infinite_reverse_rh`] with the picture off
    /// centre: the view through the rectangle `left..right` ×
    /// `bottom..top` on the near plane (view space, at distance `near`
    /// in front of the camera), which needn't be centred on the line of
    /// sight. Reversed depth, infinite far plane, as kiln always draws.
    ///
    /// The use is a **shift lens** (D132): a camera that looks straight
    /// down from behind a play area, framing exactly its rectangle (no
    /// trapezoid) while still showing the sides of what stands in it. To
    /// frame a rectangle `w` × `h` whose centre sits `(cx, cy)` from the
    /// line of sight at distance `d`, scale everything by `near / d`:
    /// `left = near * (cx - w / 2) / d`, and so on.
    ///
    /// ```
    /// use kiln_math::{Mat4, Vec3};
    /// // A 4 × 2 window whose centre is 3 above the line of sight, 10 away.
    /// let n = 0.1;
    /// let proj = Mat4::frustum_infinite_reverse_rh(-2.0 * n / 10.0, 2.0 * n / 10.0,
    ///     (3.0 - 1.0) * n / 10.0, (3.0 + 1.0) * n / 10.0, n);
    /// // Its top-right corner lands on the screen's top-right corner.
    /// let p = proj.project_point3(Vec3::new(2.0, 4.0, -10.0));
    /// assert!((p.x - 1.0).abs() < 1e-5 && (p.y - 1.0).abs() < 1e-5);
    /// ```
    #[must_use]
    pub fn frustum_infinite_reverse_rh(
        left: f32,
        right: f32,
        bottom: f32,
        top: f32,
        near: f32,
    ) -> Mat4 {
        debug_assert!(near > 0.0 && right > left && top > bottom);
        let (w, h) = (right - left, top - bottom);
        Mat4::from_cols(
            Vec4::new(2.0 * near / w, 0.0, 0.0, 0.0),
            Vec4::new(0.0, 2.0 * near / h, 0.0, 0.0),
            Vec4::new((right + left) / w, (top + bottom) / h, 0.0, -1.0),
            Vec4::new(0.0, 0.0, near, 0.0),
        )
    }

    /// Transforms a 4D vector.
    #[inline]
    #[must_use]
    pub fn mul_vec4(&self, v: Vec4) -> Vec4 {
        let [c0, c1, c2, c3] = self.cols;
        c0 * v.x + c1 * v.y + c2 * v.z + c3 * v.w
    }

    /// Transforms a point (`w = 1`: translation applies). Assumes the matrix
    /// is affine (no projection); use [`Self::project_point3`] otherwise.
    #[inline]
    #[must_use]
    pub fn transform_point3(&self, p: Vec3) -> Vec3 {
        let [c0, c1, c2, c3] = self.cols;
        (c0 * p.x + c1 * p.y + c2 * p.z + c3).truncate()
    }

    /// Transforms a direction (`w = 0`: translation does not apply).
    #[inline]
    #[must_use]
    pub fn transform_vector3(&self, v: Vec3) -> Vec3 {
        let [c0, c1, c2, _] = self.cols;
        (c0 * v.x + c1 * v.y + c2 * v.z).truncate()
    }

    /// Transforms a point and divides by the resulting `w`, for matrices
    /// that include a projection.
    #[inline]
    #[must_use]
    pub fn project_point3(&self, p: Vec3) -> Vec3 {
        let r = self.mul_vec4(p.extend(1.0));
        r.truncate() / r.w
    }

    /// Rows become columns.
    #[must_use]
    pub fn transpose(&self) -> Mat4 {
        let [a, b, c, d] = self.cols;
        Mat4::from_cols(
            Vec4::new(a.x, b.x, c.x, d.x),
            Vec4::new(a.y, b.y, c.y, d.y),
            Vec4::new(a.z, b.z, c.z, d.z),
            Vec4::new(a.w, b.w, c.w, d.w),
        )
    }

    /// The determinant. Zero means the matrix squashes space flat and has no
    /// inverse.
    #[must_use]
    pub fn determinant(&self) -> f32 {
        let (s, t, u, v) = self.inverse_parts();
        s.dot(v) + t.dot(u)
    }

    /// The matrix that undoes this one: `m.inverse() * m == IDENTITY`.
    ///
    /// The matrix must be invertible (determinant not zero); debug builds
    /// check this. Uses the method from Eric Lengyel's *Foundations of Game
    /// Engine Development, Vol. 1*.
    #[must_use]
    pub fn inverse(&self) -> Mat4 {
        let [ca, cb, cc, cd] = self.cols;
        let (a, b, c, d) = (ca.truncate(), cb.truncate(), cc.truncate(), cd.truncate());
        let (x, y, z, w) = (ca.w, cb.w, cc.w, cd.w);
        let (s, t, u, v) = self.inverse_parts();
        let det = s.dot(v) + t.dot(u);
        debug_assert!(
            det != 0.0 && det.is_finite(),
            "inverse() of a singular matrix"
        );
        let inv_det = 1.0 / det;
        let (s, t, u, v) = (s * inv_det, t * inv_det, u * inv_det, v * inv_det);
        // Rows of the inverse.
        let r0 = b.cross(v) + t * y;
        let r1 = v.cross(a) - t * x;
        let r2 = d.cross(u) + s * w;
        let r3 = u.cross(c) - s * z;
        let (r0w, r1w, r2w, r3w) = (-b.dot(t), a.dot(t), -d.dot(s), c.dot(s));
        Mat4::from_cols(
            Vec4::new(r0.x, r1.x, r2.x, r3.x),
            Vec4::new(r0.y, r1.y, r2.y, r3.y),
            Vec4::new(r0.z, r1.z, r2.z, r3.z),
            Vec4::new(r0w, r1w, r2w, r3w),
        )
    }

    /// Shared intermediate values of [`Self::inverse`] and
    /// [`Self::determinant`].
    #[inline]
    fn inverse_parts(&self) -> (Vec3, Vec3, Vec3, Vec3) {
        let [ca, cb, cc, cd] = self.cols;
        let (a, b, c, d) = (ca.truncate(), cb.truncate(), cc.truncate(), cd.truncate());
        let (x, y, z, w) = (ca.w, cb.w, cc.w, cd.w);
        (a.cross(b), c.cross(d), a * y - b * x, c * w - d * z)
    }

    /// True if every element differs from `o`'s by at most `eps`.
    #[must_use]
    pub fn abs_diff_eq(&self, o: &Mat4, eps: f32) -> bool {
        self.cols
            .iter()
            .zip(&o.cols)
            .all(|(a, b)| a.abs_diff_eq(*b, eps))
    }
}

impl core::ops::Mul<Vec4> for Mat4 {
    type Output = Vec4;
    #[inline]
    fn mul(self, v: Vec4) -> Vec4 {
        self.mul_vec4(v)
    }
}

impl core::ops::Mul for Mat4 {
    type Output = Mat4;
    /// `a * b`: apply `b`, then `a`.
    #[inline]
    fn mul(self, o: Mat4) -> Mat4 {
        Mat4::from_cols(
            self.mul_vec4(o.cols[0]),
            self.mul_vec4(o.cols[1]),
            self.mul_vec4(o.cols[2]),
            self.mul_vec4(o.cols[3]),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::f32::consts::FRAC_PI_2;

    const EPS: f32 = 1e-5;

    #[test]
    fn rotation_y_is_right_handed() {
        let v = Mat4::from_rotation_y(FRAC_PI_2).transform_vector3(Vec3::X);
        assert!(v.abs_diff_eq(Vec3::NEG_Z, EPS), "{v:?}");
    }

    #[test]
    fn rotation_x_and_z_are_right_handed() {
        let v = Mat4::from_rotation_x(FRAC_PI_2).transform_vector3(Vec3::Y);
        assert!(v.abs_diff_eq(Vec3::Z, EPS), "{v:?}");
        let v = Mat4::from_rotation_z(FRAC_PI_2).transform_vector3(Vec3::X);
        assert!(v.abs_diff_eq(Vec3::Y, EPS), "{v:?}");
    }

    #[test]
    fn translation_moves_points_not_directions() {
        let t = Mat4::from_translation(Vec3::new(1.0, 2.0, 3.0));
        assert_eq!(t.transform_point3(Vec3::ZERO), Vec3::new(1.0, 2.0, 3.0));
        assert_eq!(t.transform_vector3(Vec3::X), Vec3::X);
        let back = Mat4::from_translation(Vec3::new(-1.0, -2.0, -3.0));
        assert_eq!(t * back, Mat4::IDENTITY);
    }

    #[test]
    fn multiplication_order_applies_right_first() {
        // Scale by 2, then move by +1 in X: (1,0,0) -> (2,0,0) -> (3,0,0).
        let m = Mat4::from_translation(Vec3::X) * Mat4::from_scale(Vec3::splat(2.0));
        assert_eq!(m.transform_point3(Vec3::X), Vec3::new(3.0, 0.0, 0.0));
    }

    #[test]
    fn look_at_puts_target_straight_ahead() {
        let eye = Vec3::new(3.0, 4.0, 5.0);
        let target = Vec3::new(3.0, 4.0, -5.0);
        let view = Mat4::look_at_rh(eye, target, Vec3::Y);
        let p = view.transform_point3(target);
        assert!(p.abs_diff_eq(Vec3::new(0.0, 0.0, -10.0), EPS), "{p:?}");
        // Something to the camera's right ends up at +X.
        let r = view.transform_point3(target + Vec3::X);
        assert!(r.x > 0.0);
    }

    #[test]
    fn reversed_infinite_projection_depths() {
        let near = 0.1;
        let proj = Mat4::perspective_infinite_reverse_rh(1.0, 16.0 / 9.0, near);
        // Near plane maps to depth 1.
        let p = proj.project_point3(Vec3::new(0.0, 0.0, -near));
        assert!((p.z - 1.0).abs() < EPS, "{p:?}");
        // Depth is near / distance and falls toward 0 far away.
        let p = proj.project_point3(Vec3::new(0.0, 0.0, -100.0));
        assert!((p.z - near / 100.0).abs() < 1e-7, "{p:?}");
        // w after projection is the distance in front of the camera.
        assert_eq!(proj.mul_vec4(Vec4::new(0.0, 0.0, -7.0, 1.0)).w, 7.0);
    }

    #[test]
    fn projection_maps_fov_edge_to_ndc_edge() {
        let fov = 1.2f32;
        let proj = Mat4::perspective_infinite_reverse_rh(fov, 1.0, 0.1);
        // A point on the top edge of the view at distance 10.
        let y = 10.0 * tan(fov / 2.0);
        let p = proj.project_point3(Vec3::new(0.0, y, -10.0));
        assert!((p.y - 1.0).abs() < EPS, "{p:?}");
    }

    /// A centred frustum is the symmetric projection; an off-centre one
    /// maps its rectangle's corners to the screen's, keeps depth, and
    /// inverts.
    #[test]
    fn off_centre_frustum() {
        let (fov, aspect, n) = (1.1f32, 16.0 / 9.0, 0.1);
        let t = n * tan(fov / 2.0);
        let sym = Mat4::frustum_infinite_reverse_rh(-t * aspect, t * aspect, -t, t, n);
        assert!(sym.abs_diff_eq(&Mat4::perspective_infinite_reverse_rh(fov, aspect, n), 1e-6));
        // A 36 × 20.25 rectangle 27.4 below, its centre 12.2 up the screen
        // from the line of sight (D132's shift lens).
        let (w, h, d, cy) = (36.0f32, 20.25f32, 27.4f32, 12.2f32);
        let s = n / d;
        let p = Mat4::frustum_infinite_reverse_rh(
            -w / 2.0 * s,
            w / 2.0 * s,
            (cy - h / 2.0) * s,
            (cy + h / 2.0) * s,
            n,
        );
        for (x, y, want) in [
            (w / 2.0, cy + h / 2.0, (1.0, 1.0)),
            (-w / 2.0, cy - h / 2.0, (-1.0, -1.0)),
            (0.0, cy, (0.0, 0.0)),
        ] {
            let q = p.project_point3(Vec3::new(x, y, -d));
            assert!(
                (q.x - want.0).abs() < 1e-5 && (q.y - want.1).abs() < 1e-5,
                "{q:?}"
            );
            assert!((q.z - n / d).abs() < 1e-7, "depth is near / distance");
        }
        assert!((p.inverse() * p).abs_diff_eq(&Mat4::IDENTITY, EPS));
    }

    #[test]
    fn inverse_undoes() {
        let m = Mat4::from_translation(Vec3::new(1.0, -2.0, 3.0))
            * Mat4::from_rotation_y(0.7)
            * Mat4::from_scale(Vec3::new(2.0, 3.0, 0.5));
        assert!((m.inverse() * m).abs_diff_eq(&Mat4::IDENTITY, EPS));
        assert!((m * m.inverse()).abs_diff_eq(&Mat4::IDENTITY, EPS));
        assert!((m.determinant() - 3.0).abs() < EPS);
    }

    #[test]
    fn inverse_of_projection() {
        let p = Mat4::perspective_infinite_reverse_rh(1.0, 1.5, 0.1);
        assert!((p.inverse() * p).abs_diff_eq(&Mat4::IDENTITY, EPS));
    }
}
