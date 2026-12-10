//! # kiln-physics (Phase 13: collision and movement)
//!
//! Things touching, rays hitting walls, and a character walking a level
//! without passing through it (D116–D121).
//!
//! **There is no physics world.** The game's stores (Phase 12) hold its
//! things; each tick the game hands this crate positions and sizes and
//! gets answers back: these two touch, this ray hits that wall, the
//! character ends up here. Nothing is kept between ticks, so nothing goes
//! out of sync, and replays and snapshots need nothing new.
//!
//! ```
//! use kiln_math::Vec3;
//! use kiln_physics::{Body, Grid, Level, Mover, Obstacles, Triangle};
//!
//! // The level: built once (or baked by kiln-bake and loaded).
//! let floor = [
//!     Triangle::new(Vec3::new(-50.0, 0.0, -50.0), Vec3::new(-50.0, 0.0, 50.0), Vec3::new(50.0, 0.0, 50.0)),
//!     Triangle::new(Vec3::new(-50.0, 0.0, -50.0), Vec3::new(50.0, 0.0, 50.0), Vec3::new(50.0, 0.0, -50.0)),
//! ];
//! let level = Level::build(&floor);
//!
//! // Each tick: the monsters into a grid, every overlapping pair...
//! let monsters = vec![Vec3::new(0.0, 0.9, 3.0), Vec3::new(0.4, 0.9, 3.2)];
//! let mut grid = Grid::with_capacity(1.2, 1024, 4096);
//! grid.build(&monsters, |&p| Body::upright(p, 0.4, 0.5));
//! let mut pairs = Vec::new();
//! grid.pairs(&mut pairs);
//! assert_eq!(pairs, [(0, 1)]);
//!
//! // ...and the player walks, blocked by the level and the monsters.
//! let mover = Mover::default();
//! let mut hits = Vec::with_capacity(16);
//! let moved = mover.move_by(
//!     Obstacles::with_bodies(&level, &grid, u32::MAX),
//!     Vec3::new(0.0, 0.91, 0.0),
//!     Vec3::new(0.0, -0.01, 0.1),
//!     true,
//!     &mut hits,
//! );
//! assert!(moved.grounded);
//! ```
//!
//! ## What is here
//! - [`shapes`]: [`Sphere`], [`Capsule`], [`Obb`] (a turned box) and
//!   [`Triangle`], with exact overlaps, closest points, rays and sweeps
//!   (D118).
//! - [`Grid`]: moving things on a uniform grid over the ground, rebuilt
//!   every tick (dense cells when packed, sorted cell keys when spread
//!   out): every overlapping pair, on one thread or the job pool, and
//!   what touches a point, a box or a bullet's path (D116). **Grid the
//!   many small things; let the few big ones ask** (shoot-'em-up bullets
//!   go in the grid, enemies query it: 1.4–5× faster than the reverse).
//! - [`Level`]: a static level's triangles in a BVH: rays, line of sight,
//!   box queries, sphere and capsule sweeps, contacts (D117). Baked by
//!   `kiln-bake` from glTF, or [`Level::build`] for generated maps.
//! - [`Mover`]: the character controller: sweep and slide, stairs,
//!   ground snapping, a slope limit, a recovery step, a list of what it
//!   touched; blocked by the level and a grid's bodies (D119).
//! - [`Grid::separate`]: crowds pushing apart, softly, on the job pool
//!   (D120). No rigid-body solver: if a game ever needs stacking or
//!   ragdolls, rapier with `enhanced-determinism` is the measured option.
//! - [`draw`]: debug draw for all of it (`debug-draw` feature).
//!
//! ## Determinism (D121)
//! `+ − × ÷` and `sqrt` only, and every list in an order fixed by the
//! inputs (grid order, then band or chunk order): the same bits on Linux
//! and Windows, `native` and `x86-64-v3`, 1 and 8 threads. Slope limits
//! compare cosines; nothing calls `acos` or `atan2`.
//!
//! ## Allocation
//! Building a [`Level`] allocates (load time). Grids and result lists
//! reuse their memory: reserve with [`Grid::with_capacity`] and
//! `Vec::with_capacity`, and a tick allocates nothing ([`Grid::grew`]
//! counts the times it had to).

mod crowd;
pub mod draw;
pub mod grid;
pub mod level;
mod mover;
pub mod shapes;

pub use crowd::SEPARATE_CHUNK;
pub use grid::{BANDS, Body, DENSE_CELLS_PER_BODY, Grid, Layout, PARALLEL_MIN, Pair};
pub use level::{Contact, LEAF_SIZE, Level, MAX_DEPTH, Node, RayHit, SweepHit};
pub use mover::{Hit, Moved, Mover, Obstacles, Touched};
pub use shapes::{Capsule, Obb, Sphere, Triangle};
