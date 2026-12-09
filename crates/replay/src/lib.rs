//! # kiln-replay (Phase 8: record, replay, check)
//!
//! The same starting state, seed and input per tick give exactly the same
//! simulation (kiln's maths is bit-identical on every platform, D6, D30,
//! D61). So recording each tick's input records the whole game, and
//! hashing each tick's state shows the first tick a replay played out
//! differently. This crate is the data side of that; `kiln-runtime`
//! records every tick and drives replays (D57).
//!
//! ## What is here
//! - [`StateHasher`]: the per-tick hash of a game's simulation state,
//!   XXH3-64 through a block buffer, `-0.0` and NaN made canonical (D59).
//! - [`TickInput`]: what a tick reads that can differ between runs: its
//!   `InputState` and its window ([`TickWindow`]) (D58).
//! - [`Recording`]: every tick's input, as the fields that changed since
//!   the tick before, and its state hash, since tick 0 (D57, D58);
//!   [`ReplayCursor`] reads the ticks back.
//! - The replay file: [`Recording::write`] and [`Recording::read`], a
//!   versioned binary layout with a checksum (D60).
//!
//! ## Performance rules for this crate
//! - Recording a tick costs a few nanoseconds and never allocates in
//!   kiln's scope: the buffers are reserved up front and grow in
//!   `Scope::Dev` (about once an hour of play).
//! - Hashing is a store per value; slices are hashed in bulk (1.7 µs for
//!   64 KB, D59).
//! - Files are written and read only on demand, never per frame.

mod hash;
mod record;
mod recording;

pub use hash::StateHasher;
pub use record::{TickInput, TickWindow};
pub use recording::{Header, LAYOUT_VERSION, MAGIC, Recording, ReplayCursor, ReplayError};
