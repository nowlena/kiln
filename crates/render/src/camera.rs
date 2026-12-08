//! [`Camera`]: where the viewer is and where it looks.

use kiln_math::{Mat4, Vec3, Vec4, sin_cos};

/// A first-person camera: a position, a heading (`yaw`) and a look up or
/// down (`pitch`), with no roll. Plain data that the game owns and changes
/// in its ticks; renderers take its [`view_proj`](Camera::view_proj).
///
/// Conventions (kiln-math's): right-handed, +Y up, radians. At `yaw = 0`
/// and `pitch = 0` it looks down -Z. A positive `yaw` turns left (counter-
/// clockwise seen from above); a positive `pitch` looks up.
///
/// ```
/// use kiln_math::Vec3;
/// use kiln_render::Camera;
/// let mut cam = Camera::new(Vec3::new(0.0, 2.0, 10.0), 0.0, 0.0);
/// cam.position += cam.forward() * 3.0; // walk forward
/// assert!((cam.position.z - 7.0).abs() < 1e-6);
/// let m = cam.view_proj(16.0 / 9.0); // for a 16:9 target
/// # let _ = m;
/// ```
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Camera {
    /// Where the eye is, in world space.
    pub position: Vec3,
    /// The heading, radians about +Y. Not wrapped to ±π, so that
    /// [`lerp`](Camera::lerp) between ticks never takes the long way round.
    pub yaw: f32,
    /// Up or down, radians. Keep it within ±[`MAX_PITCH`](Camera::MAX_PITCH)
    /// ([`clamp_pitch`](Camera::clamp_pitch)).
    pub pitch: f32,
    /// The vertical field of view, radians.
    pub fov_y: f32,
    /// The near clipping distance. There is no far plane (D5).
    pub near: f32,
}

impl Camera {
    /// The default vertical field of view: 70°, about 100° across a 16:9
    /// screen.
    pub const DEFAULT_FOV_Y: f32 = 70.0 * std::f32::consts::PI / 180.0;
    /// The default near distance: 5 cm, in metres.
    pub const DEFAULT_NEAR: f32 = 0.05;
    /// The steepest look up or down: just short of straight, where "right"
    /// would be undefined.
    pub const MAX_PITCH: f32 = 89.0 * std::f32::consts::PI / 180.0;

    /// A camera at `position`, turned by `yaw` and `pitch`, with the
    /// default field of view and near distance.
    #[must_use]
    pub fn new(position: Vec3, yaw: f32, pitch: f32) -> Camera {
        Camera {
            position,
            yaw,
            pitch,
            fov_y: Camera::DEFAULT_FOV_Y,
            near: Camera::DEFAULT_NEAR,
        }
    }

    /// The direction it looks, length 1.
    #[must_use]
    pub fn forward(&self) -> Vec3 {
        let (sy, cy) = sin_cos(self.yaw);
        let (sp, cp) = sin_cos(self.pitch);
        Vec3::new(-sy * cp, sp, -cy * cp)
    }

    /// Its right, length 1, always level (no roll).
    #[must_use]
    pub fn right(&self) -> Vec3 {
        let (sy, cy) = sin_cos(self.yaw);
        Vec3::new(cy, 0.0, -sy)
    }

    /// Its up: at right angles to [`forward`](Camera::forward) and
    /// [`right`](Camera::right).
    #[must_use]
    pub fn up(&self) -> Vec3 {
        self.right().cross(self.forward())
    }

    /// Keeps `pitch` within ±[`MAX_PITCH`](Camera::MAX_PITCH).
    pub fn clamp_pitch(&mut self) {
        self.pitch = self.pitch.clamp(-Camera::MAX_PITCH, Camera::MAX_PITCH);
    }

    /// The view matrix: moves the world so the camera sits at the origin
    /// looking down -Z.
    #[must_use]
    pub fn view(&self) -> Mat4 {
        let f = self.forward();
        let s = self.right();
        let u = s.cross(f);
        let e = self.position;
        Mat4::from_cols(
            Vec4::new(s.x, u.x, -f.x, 0.0),
            Vec4::new(s.y, u.y, -f.y, 0.0),
            Vec4::new(s.z, u.z, -f.z, 0.0),
            Vec4::new(-s.dot(e), -u.dot(e), f.dot(e), 1.0),
        )
    }

    /// The projection matrix for a target `aspect` (width / height) wide:
    /// reversed depth, no far plane (D5).
    #[must_use]
    pub fn proj(&self, aspect: f32) -> Mat4 {
        Mat4::perspective_infinite_reverse_rh(self.fov_y, aspect, self.near)
    }

    /// `proj * view`: what a renderer needs.
    #[must_use]
    pub fn view_proj(&self, aspect: f32) -> Mat4 {
        self.proj(aspect) * self.view()
    }

    /// The camera `t` of the way from `self` to `o` (0 gives `self`, 1 gives
    /// `o`): for drawing between two ticks (D45), as
    /// `previous.lerp(&current, ctx.alpha)`.
    #[must_use]
    pub fn lerp(&self, o: &Camera, t: f32) -> Camera {
        let mix = |a: f32, b: f32| a + (b - a) * t;
        Camera {
            position: self.position.lerp(o.position, t),
            yaw: mix(self.yaw, o.yaw),
            pitch: mix(self.pitch, o.pitch),
            fov_y: mix(self.fov_y, o.fov_y),
            near: mix(self.near, o.near),
        }
    }
}

impl Default for Camera {
    /// At the origin, looking down -Z.
    fn default() -> Camera {
        Camera::new(Vec3::ZERO, 0.0, 0.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kiln_math::Rng;
    use std::f32::consts::FRAC_PI_2;

    fn close(a: Vec3, b: Vec3) -> bool {
        (a - b).length() < 1e-5
    }

    #[test]
    fn the_default_looks_down_negative_z() {
        let c = Camera::default();
        assert!(close(c.forward(), Vec3::NEG_Z));
        assert!(close(c.right(), Vec3::X));
        assert!(close(c.up(), Vec3::Y));
        assert!(c.view().abs_diff_eq(&Mat4::IDENTITY, 1e-6));
    }

    #[test]
    fn positive_yaw_turns_left_and_positive_pitch_looks_up() {
        let left = Camera::new(Vec3::ZERO, FRAC_PI_2, 0.0);
        assert!(close(left.forward(), Vec3::NEG_X));
        assert!(close(left.right(), Vec3::NEG_Z));
        let up = Camera::new(Vec3::ZERO, 0.0, 0.5);
        assert!(up.forward().y > 0.4);
    }

    /// The view matrix matches kiln-math's `look_to_rh`, and puts a point in
    /// front of the camera at -Z in view space.
    #[test]
    fn view_matches_look_to_and_sees_ahead() {
        let mut rng = Rng::new(3);
        for _ in 0..1000 {
            let mut c = Camera::new(
                Vec3::new(
                    rng.range_f32(-50.0, 50.0),
                    rng.range_f32(-50.0, 50.0),
                    rng.range_f32(-50.0, 50.0),
                ),
                rng.range_f32(-10.0, 10.0),
                rng.range_f32(-2.0, 2.0),
            );
            c.clamp_pitch();
            let expected = Mat4::look_to_rh(c.position, c.forward(), Vec3::Y);
            assert!(c.view().abs_diff_eq(&expected, 1e-4), "{c:?}");
            let ahead = c.view().transform_point3(c.position + c.forward() * 5.0);
            assert!((ahead - Vec3::new(0.0, 0.0, -5.0)).length() < 1e-3, "{c:?}");
            assert!((c.forward().length() - 1.0).abs() < 1e-5);
            assert!(c.forward().dot(c.right()).abs() < 1e-5);
        }
    }

    #[test]
    fn clamp_pitch_stops_short_of_straight_up() {
        let mut c = Camera::new(Vec3::ZERO, 0.0, 3.0);
        c.clamp_pitch();
        assert_eq!(c.pitch, Camera::MAX_PITCH);
        c.pitch = -3.0;
        c.clamp_pitch();
        assert_eq!(c.pitch, -Camera::MAX_PITCH);
    }

    #[test]
    fn lerp_ends_at_both_cameras() {
        let a = Camera::new(Vec3::new(1.0, 2.0, 3.0), 0.5, 0.1);
        let b = Camera::new(Vec3::new(5.0, 2.0, -3.0), 7.0, -0.3);
        assert_eq!(a.lerp(&b, 0.0), a);
        assert_eq!(a.lerp(&b, 1.0), b);
        let m = a.lerp(&b, 0.5);
        assert!(close(m.position, Vec3::new(3.0, 2.0, 0.0)));
        assert!((m.yaw - 3.75).abs() < 1e-6, "no wrapping: straight between");
    }

    /// A point in front of the camera lands inside the screen with depth
    /// in (0, 1]; one behind it has w < 0.
    #[test]
    fn view_proj_puts_what_is_ahead_on_screen() {
        let c = Camera::new(Vec3::new(0.0, 1.0, 5.0), 0.3, -0.2);
        let m = c.view_proj(16.0 / 9.0);
        let p = m.mul_vec4((c.position + c.forward() * 10.0).extend(1.0));
        assert!(p.w > 0.0);
        let (x, y, z) = (p.x / p.w, p.y / p.w, p.z / p.w);
        assert!(x.abs() < 1e-4 && y.abs() < 1e-4 && z > 0.0 && z <= 1.0);
        let q = m.mul_vec4((c.position - c.forward() * 10.0).extend(1.0));
        assert!(q.w < 0.0);
    }
}
