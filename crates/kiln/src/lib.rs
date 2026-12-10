//! # kiln
//!
//! The one crate a game depends on. It re-exports every engine crate under a
//! short name, so a game writes `use kiln::math::Vec2;` and never needs to
//! know how the engine is split up.
//!
//! A game implements [`Game`] and makes one call:
//!
//! ```no_run
//! use kiln::{Config, Formats, Game, RenderCtx, StateHasher, UpdateCtx};
//! use kiln::input::Key;
//! use kiln::render::Gpu;
//!
//! struct MyGame {
//!     x: f32,
//! }
//!
//! impl Game for MyGame {
//!     fn setup_gpu(&mut self, _gpu: &Gpu, _formats: Formats) {}
//!     fn reset(&mut self, _seed: u64) {
//!         self.x = 0.0; // the state before tick 0
//!     }
//!     fn update(&mut self, ctx: &mut UpdateCtx<'_>) {
//!         if ctx.input.is_down(Key::D) {
//!             self.x += 2.0 * ctx.dt;
//!         }
//!     }
//!     fn hash_state(&self, h: &mut StateHasher) {
//!         h.write_f32(self.x); // so replays can check every tick
//!     }
//!     fn render(&mut self, ctx: &mut RenderCtx<'_>) {
//!         let _pass = ctx.scene_pass(kiln::math::LinearRgba::BLACK, "scene");
//!     }
//! }
//!
//! fn main() -> Result<(), Box<dyn std::error::Error>> {
//!     kiln::run(Config::default().with_env(), &mut MyGame { x: 0.0 })?;
//!     Ok(())
//! }
//! ```
//!
//! F1 shows the debug overlay (frame times, a flame chart, allocations),
//! F12 writes a Perfetto trace, and `kiln::debug::line(..)` and friends
//! draw shapes from anywhere in the game's code. Every tick is recorded:
//! F5 saves a replay, F6 plays it back and checks each tick's state hash,
//! F9 pauses, F10 steps one tick.
//!
//! `ctx.jobs` spreads work over every core
//! (`ctx.jobs.for_each(&mut self.monsters, |m| m.tick(dt))`), with results
//! that are the same on any number of threads; `ctx.arena` is scratch
//! memory for the frame, freed all at once.
//!
//! Models, textures and data files come from [`assets::Assets`]: baked
//! offline by `kiln-bake`, loaded on a background thread, asked for by
//! path (`assets.load_model(kiln::name!("models/ship.gltf"))`), drawn as
//! a placeholder until they arrive, and swapped in while the game runs
//! when their source file is saved.
//!
//! [`physics`] answers the questions a game's own stores ask each tick
//! (D116): which of these things touch (a grid of the many, rebuilt every
//! tick), what a ray or a sweep meets in the level (a BVH, baked from a
//! glTF's `collision` nodes), and where a walking character ends up
//! (`physics::Mover`: sweep and slide, steps, slopes, never through a
//! wall). There is no physics world to keep in step.
//!
//! **Sound** is `kiln::audio` (Phase 14, D124–D130): `ctx.audio.play(
//! sound, Play::at(position))` in a tick starts the sound at that tick's
//! own time (so rhythms stay even at any frame rate), placed in the world
//! around the camera; the mixing runs on the sound device's own thread.
//! Sounds are baked (48 kHz PCM, or QOA for long ones) and loaded with
//! `assets.load_sound(name!("sounds/x.wav"))`.
//!
//! ## Features
//! - `trace` (on): profiling zones and counters, and the job workers' rows.
//! - `debug-draw` (on): the `kiln::debug` drawing calls, and
//!   `kiln::physics::draw`.
//! - `mimalloc` (on): the fast allocator under the counting one.
//! - `alloc-backtraces`: "who allocated?" reports.
//!
//! See `docs/ARCHITECTURE.md` for the crate map.

pub use kiln_alloc as alloc;
pub use kiln_assets as assets;
pub use kiln_audio as audio;
pub use kiln_debug as debug;
pub use kiln_input as input;
pub use kiln_jobs as jobs;
pub use kiln_math as math;
pub use kiln_physics as physics;
pub use kiln_platform as platform;
pub use kiln_render as render;
pub use kiln_replay as replay;
pub use kiln_runtime as runtime;
pub use kiln_trace as trace;
pub use kiln_world as world;

/// Generational handles and the pool behind them (`kiln-core`, D79), for a
/// game's own stores.
pub use kiln_core::{Handle, Name, Pool, name};
pub use kiln_platform::PlatformError;
pub use kiln_runtime::{
    Arena, Config, DebugKeys, Formats, Game, Jobs, RenderCtx, RunInfo, ScenePass, Snapshot,
    StateHasher, UpdateCtx,
};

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
