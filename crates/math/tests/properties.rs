//! Property tests: each checks a rule that must hold for *any* input, on
//! thousands of random inputs from a fixed seed (so failures reproduce).
//! No test framework needed: kiln's own `Rng` drives them.

use kiln_math::{Frustum, Mat4, Quat, Rng, Vec3};

const CASES: usize = 5_000;

fn vec3(r: &mut Rng, scale: f32) -> Vec3 {
    Vec3::new(
        r.range_f32(-scale, scale),
        r.range_f32(-scale, scale),
        r.range_f32(-scale, scale),
    )
}

fn unit_quat(r: &mut Rng) -> Quat {
    loop {
        let axis = vec3(r, 1.0);
        if axis.length_squared() > 0.01 {
            return Quat::from_axis_angle(axis.normalize(), r.range_f32(-7.0, 7.0));
        }
    }
}

/// A random well-conditioned model matrix: scale, rotate, translate.
fn model(r: &mut Rng) -> Mat4 {
    let scale = Vec3::new(
        r.range_f32(0.2, 5.0),
        r.range_f32(0.2, 5.0),
        r.range_f32(0.2, 5.0),
    );
    Mat4::from_scale_rotation_translation(scale, unit_quat(r), vec3(r, 100.0))
}

#[test]
fn inverse_round_trips_points() {
    let mut r = Rng::new(1);
    for _ in 0..CASES {
        let m = model(&mut r);
        let p = vec3(&mut r, 50.0);
        let back = m.inverse().transform_point3(m.transform_point3(p));
        assert!(
            back.abs_diff_eq(p, 1e-3 * (1.0 + p.length())),
            "{m:?} {p:?} -> {back:?}"
        );
    }
}

#[test]
fn matrix_product_is_associative_on_points() {
    let mut r = Rng::new(2);
    for _ in 0..CASES {
        let (a, b) = (model(&mut r), model(&mut r));
        let p = vec3(&mut r, 10.0);
        let lhs = (a * b).transform_point3(p);
        let rhs = a.transform_point3(b.transform_point3(p));
        assert!(
            lhs.abs_diff_eq(rhs, 1e-3 * (1.0 + lhs.length())),
            "{lhs:?} vs {rhs:?}"
        );
    }
}

#[test]
fn quat_rotation_preserves_length_and_matches_matrix() {
    let mut r = Rng::new(3);
    for _ in 0..CASES {
        let q = unit_quat(&mut r);
        let v = vec3(&mut r, 10.0);
        let rotated = q * v;
        assert!((rotated.length() - v.length()).abs() < 1e-4 * (1.0 + v.length()));
        assert!(rotated.abs_diff_eq(
            Mat4::from_quat(q).transform_vector3(v),
            1e-4 * (1.0 + v.length())
        ));
    }
}

#[test]
fn cross_product_is_perpendicular_and_anticommutative() {
    let mut r = Rng::new(4);
    for _ in 0..CASES {
        let (a, b) = (vec3(&mut r, 10.0), vec3(&mut r, 10.0));
        let c = a.cross(b);
        let tol = 1e-4 * (1.0 + a.length() * b.length() * (a.length() + b.length()));
        assert!(c.dot(a).abs() < tol && c.dot(b).abs() < tol);
        assert_eq!(c, -b.cross(a));
    }
}

#[test]
fn view_matrix_is_rigid() {
    // A view matrix only moves and rotates, so distances must survive it.
    let mut r = Rng::new(5);
    for _ in 0..CASES {
        let eye = vec3(&mut r, 100.0);
        let dir = vec3(&mut r, 1.0);
        if dir.length_squared() < 0.01 || dir.normalize().cross(Vec3::Y).length() < 0.1 {
            continue; // looking (almost) straight up or down: up vector is ambiguous
        }
        let view = Mat4::look_to_rh(eye, dir, Vec3::Y);
        let (p, q) = (vec3(&mut r, 50.0), vec3(&mut r, 50.0));
        let d0 = p.distance(q);
        let d1 = view.transform_point3(p).distance(view.transform_point3(q));
        assert!((d0 - d1).abs() < 1e-3 * (1.0 + d0), "{d0} vs {d1}");
    }
}

#[test]
fn sin_cos_identity() {
    let mut r = Rng::new(6);
    for _ in 0..CASES * 10 {
        let x = r.range_f32(-1000.0, 1000.0);
        let (s, c) = kiln_math::sin_cos(x);
        assert!((s * s + c * c - 1.0).abs() < 1e-6, "x = {x}");
    }
}

/// A random camera: anywhere, looking anywhere, any sensible lens.
fn camera(r: &mut Rng) -> Mat4 {
    let eye = vec3(r, 100.0);
    let dir = unit_quat(r) * Vec3::new(0.0, 0.0, -1.0);
    // An `up` that isn't parallel to `dir`.
    let up = if dir.y.abs() < 0.9 { Vec3::Y } else { Vec3::X };
    let proj = Mat4::perspective_infinite_reverse_rh(
        r.range_f32(0.3, 2.4),
        r.range_f32(0.5, 3.0),
        r.range_f32(0.05, 2.0),
    );
    proj * Mat4::look_to_rh(eye, dir, up)
}

/// The frustum's planes agree with clip space: a point is inside exactly
/// when its clip position is on screen and beyond the near plane. Points
/// within rounding distance of a plane are skipped.
#[test]
fn frustum_agrees_with_clip_space() {
    let mut r = Rng::new(7);
    let mut inside = 0;
    for _ in 0..CASES {
        let vp = camera(&mut r);
        let f = Frustum::from_view_proj(&vp);
        for _ in 0..8 {
            let p = vec3(&mut r, 150.0);
            let d = f.signed_distance(p);
            if d.abs() < 1e-2 {
                continue;
            }
            let c = vp.mul_vec4(p.extend(1.0));
            let on_screen = c.x.abs() <= c.w && c.y.abs() <= c.w && c.z <= c.w;
            assert_eq!(f.contains_point(p), on_screen, "{p:?} d={d} clip={c:?}");
            inside += usize::from(on_screen);
        }
    }
    // The test means nothing unless both answers come up often.
    assert!(inside > CASES / 2 && inside < CASES * 7, "{inside}");
}

/// A sphere is rejected only if every point of it is off screen: sampled
/// points of a rejected sphere never land in clip space. And a sphere
/// whose centre is in view is never rejected.
#[test]
fn frustum_never_rejects_a_visible_sphere() {
    let mut r = Rng::new(8);
    let mut rejected = 0;
    for _ in 0..CASES {
        let vp = camera(&mut r);
        let f = Frustum::from_view_proj(&vp);
        let center = vec3(&mut r, 150.0);
        let radius = r.range_f32(0.0, 20.0);
        if f.contains_point(center) {
            assert!(f.intersects_sphere(center, radius));
        }
        if f.intersects_sphere(center, radius) {
            continue;
        }
        rejected += 1;
        for _ in 0..8 {
            let offset = vec3(&mut r, 1.0);
            // Just inside the sphere's surface, or anywhere within it.
            let p = center + offset * (radius * 0.999 / offset.length().max(1.0));
            let c = vp.mul_vec4(p.extend(1.0));
            let on_screen = c.x.abs() <= c.w && c.y.abs() <= c.w && c.z <= c.w;
            assert!(!on_screen, "{center:?} r={radius}: {p:?} is on screen");
        }
    }
    assert!(rejected > CASES / 4, "{rejected}");
}
