//! # kiln-world (Phase 12: a game's things)
//!
//! How a game on kiln keeps its things (D109–D111). No ECS: a game's
//! world is a plain struct with **a store per kind of thing**, like a
//! database with a table per type and stable row ids:
//!
//! ```
//! use kiln_world::{Effects, Stacking, Store};
//!
//! #[derive(Clone, Copy)]
//! struct Ship { x: f32, y: f32 }
//! #[derive(Clone, Copy)]
//! struct Bullet { x: f32, y: f32, vy: f32 }
//! #[derive(Clone, Copy)]
//! struct Enemy { x: f32, y: f32, hp: f32 }
//!
//! struct World {
//!     ships: Store<Ship>,
//!     bullets: Store<Bullet>,
//!     enemies: Store<Enemy>,
//!     /// Burning enemies: an entry per burn, naming the enemy (D110).
//!     burns: Effects<Enemy, f32>,
//! }
//!
//! let world = World {
//!     ships: Store::with_capacity(2),
//!     bullets: Store::with_capacity(4096),
//!     enemies: Store::with_capacity(512),
//!     burns: Effects::with_capacity(Stacking::Separate, 1024, 512),
//! };
//! ```
//!
//! A tick is the game's own functions over those stores, in the order it
//! writes them: no systems, no scheduler, no queries. Measured against
//! bevy_ecs, hecs and shipyard, typed stores won at spawning, moving,
//! lookups, removing and handing things to the renderer, and build a
//! small game 2.5× faster after an edit (D109).
//!
//! ## What is here
//! - [`Store<T>`]: things of one kind, packed in a `Vec`, reached by
//!   [`Handle<T>`](kiln_core::Handle). Removing swaps the last thing into
//!   the hole. Loops run over [`Store::as_mut_slice`], which the job pool
//!   takes as it is.
//! - [`Effects<T, V>`]: timed effects of one kind (a poison, a slow), a
//!   flat list each naming its target and holding its end tick (D110).
//! - [`Hierarchy`]: things attached to things, parents before children,
//!   only what moved recomputed (D111). [`Transform`] (from `kiln-math`)
//!   is what its nodes hold, and what an instance is drawn with.
//! - [`Spawners`]: the game's table of spawn functions by kind, run over
//!   a baked scene's records (D113): levels from a text file or Blender.
//! - [`save`]: save games that still load after the game changes:
//!   numbered fields, protobuf's rule (D113).
//!
//! ## Rules
//! - Stored things are `Copy`: no heap inside, so a snapshot is a copy of
//!   memory and a tick can't allocate through a store (D113).
//! - Reserve room up front (`with_capacity`); growing past it allocates,
//!   and stores count it ([`Store::grew`]).
//! - The order of things is the same on every machine and any number of
//!   threads, so a replay matches (D69).
//! - State that only some things have (a poison, a target lock) lives in
//!   its own store or effect list, naming its owner, not as an `Option`
//!   field in every thing: loops then visit only the things that have it.

mod effects;
mod hierarchy;
pub mod save;
mod spawn;
mod store;

pub use effects::{Effect, Effects, Stacking};
pub use hierarchy::{Hierarchy, Node, NodeHandle};
pub use kiln_math::Transform;
pub use spawn::{Spawn, SpawnFn, Spawners};
pub use store::{Store, hash_fields, hash_pod};
