//! # kiln-math (Phase 1, your first crate)
//!
//! Small math types used everywhere. Every type here is tiny and `Copy`, so
//! passing one around is as cheap as passing a number.
//!
//! ## What goes here
//! - `Vec2 { x: f32, y: f32 }` with `+ - *` operators (the `std::ops` traits)
//! - `Rect` (position + size) with `overlaps(other)`, the basic collision test
//! - `Color(u32)`: one packed `0x00RRGGBB` pixel, the format the window uses
//! - `Rng`: a seeded random number generator you write yourself, so a game
//!   replays identically from the same seed (see Phase 8)
//! - `lerp`, `clamp` helpers
//!
//! ## Performance rules for this crate
//! - `#[derive(Clone, Copy, Debug, PartialEq, Default)]` on every type
//! - `#[inline]` on small functions, so other crates can inline them
//! - No heap allocation, ever. No dependencies.
//!
//! Start with `docs/ROADMAP.md`, Phase 1.
