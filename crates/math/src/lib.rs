//! # kiln-math
//!
//! Small, fast, `Copy` math types for a 3D engine, and the conventions the
//! whole engine follows. No dependencies, no `unsafe`, no heap allocation.
//!
//! ## Conventions (decided once, never mixed)
//! - **Right-handed, +Y up, the camera looks down -Z**, +X is right.
//! - **Column vectors:** `m * v` transforms `v`; `a * b` applies `b` first,
//!   then `a`. A vertex goes to the screen as `proj * view * model * v`.
//! - **Column-major storage:** [`Mat4`] is four column [`Vec4`]s. Column 3
//!   holds the translation.
//! - **Reversed depth, infinite far plane:** see
//!   [`Mat4::perspective_infinite_reverse_rh`]. Depth is 1 at the near plane,
//!   approaching 0 far away; larger is closer.
//! - **Angles are radians.**
//! - **Deterministic:** [`sin`], [`cos`], [`sin_cos`] and [`tan`] give the
//!   same bits on every platform, accurate for any angle. `f32::sin` etc.
//!   do not, and are banned by the workspace's `clippy.toml`. For hot
//!   loops over angles kept within ±12,288 rad, [`sin_cos_fast`] gives the
//!   same bits and vectorizes (D91).
//!
//! The API follows the naming of `glam`, the most widely used Rust game math
//! library, so it feels familiar.
//!
//! ## Performance rules for this crate
//! Settled by benchmarks, recorded in docs/DECISIONS.md:
//! - Plain `f32` arithmetic. No SIMD intrinsics, no `mul_add`, no alignment
//!   tricks: the compiler vectorizes plain code for the target CPU and beat
//!   hand-written SIMD.
//! - Every type is `Copy`. Size assertions keep `Vec3` at 12 bytes, `Vec4` and
//!   `Quat` at 16, `Mat4` at 64.
//! - Small functions are `#[inline]` so other crates can inline them.
//!
//! Benchmarks: `cargo bench -p kiln-math`.

#[macro_use]
mod macros;

mod aabb;
mod color;
mod color_tables;
mod frustum;
mod mat4;
mod quat;
mod rng;
mod scalar;
mod transform;
mod vec2;
mod vec3;
mod vec4;

pub use aabb::Aabb;
pub use color::{Color, LinearRgba, linear_to_srgb8, srgb8_to_linear};
pub use frustum::Frustum;
pub use mat4::Mat4;
pub use quat::Quat;
pub use rng::{Rng, hash64};
pub use scalar::{cos, denormals_work, lerp, sin, sin_cos, sin_cos_fast, tan};
pub use transform::Transform;
pub use vec2::Vec2;
pub use vec3::Vec3;
pub use vec4::Vec4;
