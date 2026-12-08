//! # kiln
//!
//! The one crate a game depends on. It re-exports every engine crate under a
//! short name, so a game writes `use kiln::math::Vec2;` and never needs to
//! know how the engine is split up.
//!
//! A game implements [`Game`] and makes one call:
//!
//! ```no_run
//! use kiln::{Config, Game, RenderCtx, UpdateCtx};
//! use kiln::render::{Gpu, TargetFormat};
//!
//! struct MyGame;
//!
//! impl Game for MyGame {
//!     fn setup_gpu(&mut self, _gpu: &Gpu, _format: TargetFormat) {}
//!     fn update(&mut self, _ctx: &mut UpdateCtx<'_>) {}
//!     fn render(&mut self, _ctx: &mut RenderCtx<'_>) {}
//! }
//!
//! fn main() -> Result<(), Box<dyn std::error::Error>> {
//!     kiln::run(Config::default().with_env(), &mut MyGame)?;
//!     Ok(())
//! }
//! ```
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

pub use kiln_platform::PlatformError;
pub use kiln_runtime::{Config, Game, RenderCtx, RunInfo, UpdateCtx};

/// Opens the window and runs `game` until it quits, the window closes or
/// [`Config::max_frames`] is reached: the one call a game makes. Must be
/// called on the main thread.
///
/// # Errors
/// If the window or the GPU can't be set up, or the GPU is lost and can't
/// be opened again (D46).
pub fn run(config: Config, game: &mut dyn Game) -> Result<RunInfo, PlatformError> {
    kiln_runtime::run(config, game)
}
