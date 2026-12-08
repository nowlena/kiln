//! # kiln-math (Phase 1, your first crate)
//!
//! Small math types used everywhere. Every type here is tiny and `Copy`, so
//! passing one around is as cheap as passing a number.
//!
//! ## Conventions (decide once, never mix)
//! - Right-handed, +Y up, the camera looks down -Z, +X is right
//! - Column vectors: `m * v`; `a * b` applies `b` first, then `a`
//! - `Mat4` is column-major: `Mat4 { cols: [Vec4; 4] }`
//! - Depth after the perspective divide runs 0 (near) to 1 (far)
//!
//! ## What goes here
//! - `Vec2`, `Vec3`, `Vec4` with `+ - *` operators (the `std::ops` traits),
//!   `dot`, `cross` (Vec3), `length`, `normalized`
//! - `Mat4`: identity, translation, scale, rotations, `look_at` (view),
//!   `perspective` (projection), `Mat4 * Mat4`, `Mat4 * Vec4`
//! - `Quat` (Phase 11): rotations without gimbal lock
//! - `Aabb` (min/max box) with `overlaps(other)`, the basic 3D collision test
//! - `Color(u32)`: one packed `0x00RRGGBB` pixel, the format the window uses
//! - `Rng`: a seeded random number generator you write yourself, so a game
//!   replays identically from the same seed (see Phase 8)
//! - `lerp`, `clamp` helpers
//!
//! ## Performance rules for this crate
//! - `#[derive(Clone, Copy, Debug, PartialEq, Default)]` on every type
//! - `#[inline]` on small functions, so other crates can inline them
//! - No heap allocation, ever. No dependencies.
//! - Size assertions: `Vec3` 12 bytes, `Vec4` 16, `Mat4` 64.
//! - Plain `f32` arithmetic only: no SIMD intrinsics, no `mul_add`, no
//!   alignment attributes. The compiler auto-vectorizes for this CPU (see
//!   `.cargo/config.toml` and docs/PERFORMANCE.md §3, where this was measured).
//! - Float tests compare with a tolerance, never `==`.
//!
//! Start with `docs/ROADMAP.md`, Phase 1.
