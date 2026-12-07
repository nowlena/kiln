//! # kiln
//!
//! The one crate a game depends on. It re-exports every engine crate under a
//! short name, so a game writes `use kiln::math::Vec2;` and never needs to
//! know how the engine is split up.
//!
//! See `docs/ARCHITECTURE.md` for the crate map.

pub use kiln_alloc as alloc;
pub use kiln_debug as debug;
pub use kiln_input as input;
pub use kiln_math as math;
pub use kiln_platform as platform;
pub use kiln_render as render;
pub use kiln_runtime as runtime;
pub use kiln_trace as trace;
