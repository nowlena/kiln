/// A 2D vector: a screen position, a texture coordinate, or a 2D direction.
#[derive(Clone, Copy, Debug, PartialEq, Default)]
#[repr(C)]
pub struct Vec2 {
    /// Horizontal component.
    pub x: f32,
    /// Vertical component.
    pub y: f32,
}

const _: () = assert!(size_of::<Vec2>() == 8);

impl_vec_ops!(Vec2 { x, y });
impl_vec_common!(Vec2 { x, y });

impl Vec2 {
    /// Unit vector along +X.
    pub const X: Vec2 = Vec2::new(1.0, 0.0);
    /// Unit vector along +Y.
    pub const Y: Vec2 = Vec2::new(0.0, 1.0);

    /// The 2D cross product (also called the perp-dot product): positive if
    /// `o` is counter-clockwise from `self`, negative if clockwise, zero if
    /// parallel. Its magnitude is twice the area of the triangle the two
    /// vectors span, which is why rasterizers use it.
    #[inline]
    #[must_use]
    pub fn perp_dot(self, o: Vec2) -> f32 {
        self.x * o.y - self.y * o.x
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arithmetic() {
        let a = Vec2::new(1.0, 2.0);
        let b = Vec2::new(3.0, -4.0);
        assert_eq!(a + b, Vec2::new(4.0, -2.0));
        assert_eq!(a - b, Vec2::new(-2.0, 6.0));
        assert_eq!(a * 2.0, Vec2::new(2.0, 4.0));
        assert_eq!(2.0 * a, a * 2.0);
        assert_eq!(-a, Vec2::new(-1.0, -2.0));
        assert_eq!(a.dot(b), -5.0);
        assert_eq!(b.length(), 5.0);
    }

    #[test]
    fn perp_dot_sign() {
        assert!(Vec2::X.perp_dot(Vec2::Y) > 0.0);
        assert!(Vec2::Y.perp_dot(Vec2::X) < 0.0);
        assert_eq!(Vec2::X.perp_dot(Vec2::X * 3.0), 0.0);
    }

    #[test]
    fn normalize_or_zero_handles_zero() {
        assert_eq!(Vec2::ZERO.normalize_or_zero(), Vec2::ZERO);
        assert!(
            Vec2::new(3.0, 4.0)
                .normalize()
                .abs_diff_eq(Vec2::new(0.6, 0.8), 1e-6)
        );
    }
}
