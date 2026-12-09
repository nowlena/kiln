//! # kiln-core (Phase 10: handles and pools; Phase 11: names)
//!
//! How kiln refers to things that come and go: meshes, instances,
//! assets, and later entities (D79, D101).
//!
//! ## What is here
//! - [`Handle<T>`]: an index plus a *generation*, 8 bytes. Like a database
//!   row id with a version number: when the row is deleted and its place
//!   reused, the version changes, so an old id no longer matches anything
//!   instead of silently pointing at the newcomer.
//! - [`Pool<T>`]: the store behind handles. A `Vec` of slots; removed
//!   slots are reused, most recently freed first.
//!
//! ```
//! use kiln_core::Pool;
//! let mut names = Pool::new();
//! let a = names.insert("ant");
//! let b = names.insert("bee");
//! assert_eq!(names.get(a), Some(&"ant"));
//!
//! assert_eq!(names.remove(a), Some("ant"));
//! let c = names.insert("cat"); // reuses ant's slot...
//! assert_eq!(c.index(), a.index());
//! assert_eq!(names.get(a), None); // ...but the old handle is dead
//! assert_eq!(names.get(c), Some(&"cat"));
//! assert_eq!(names.get(b), Some(&"bee"));
//! ```
//!
//! - [`Name`]: an asset's path hashed to 64 bits, at compile time with
//!   [`name!`] (D101). Looked up once, when an asset is asked for; from
//!   then on the game holds a handle.
//!
//! ## Performance rules for this crate
//! - A lookup is one bounds check and two compares, under a nanosecond
//!   (D79). No hashing anywhere (D1).
//! - `insert` allocates only when every slot is in use and the `Vec` is
//!   full: make the pool with [`Pool::with_capacity`] and per-frame code
//!   never allocates. `remove` never allocates (the free list is threaded
//!   through the empty slots).
//! - Iteration is in slot order, the same on every machine and thread
//!   count, so simulation code may rely on it (D69).

mod handle;
#[doc(hidden)]
pub mod name;
mod pool;

pub use handle::Handle;
pub use name::Name;
pub use pool::Pool;
