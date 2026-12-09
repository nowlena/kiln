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
//!     fn render(&mut self, ctx: &mut RenderCtx<'_>) {
//!         let _pass = ctx.pass(Some(kiln::math::LinearRgba::BLACK), "scene");
//!     }
//! }
//!
//! fn main() -> Result<(), Box<dyn std::error::Error>> {
//!     kiln::run(Config::default().with_env(), &mut MyGame)?;
//!     Ok(())
//! }
//! ```
//!
//! F1 shows the debug overlay (frame times, a flame chart, allocations),
//! F12 writes a Perfetto trace, and `kiln::debug::line(..)` and friends
//! draw shapes from anywhere in the game's code.
//!
//! ## Features
//! - `trace` (on): profiling zones and counters.
//! - `debug-draw` (on): the `kiln::debug` drawing calls.
//! - `mimalloc` (on): the fast allocator under the counting one.
//! - `alloc-backtraces`: "who allocated?" reports.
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
pub use kiln_runtime::{Config, DebugKeys, Game, RenderCtx, RunInfo, UpdateCtx};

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
