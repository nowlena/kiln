//! # kiln-alloc (Phase 3, heap allocation tracking)
//!
//! A global allocator that wraps the system allocator and counts every
//! allocation. The runtime reads the counts each frame and reports them as
//! trace counters, so the overlay shows "allocs this frame: 0", and tells you
//! the moment some change makes it non-zero.
//!
//! ## What goes here
//! - `CountingAlloc`: implements `std::alloc::GlobalAlloc`, forwards to
//!   `std::alloc::System`, and bumps atomic counters.
//! - `stats() -> AllocStats { allocs, deallocs, bytes, live_bytes, peak }`
//! - Later (Phase 10+): a frame arena, a bump allocator reset every frame.
//!
//! ## Why `unsafe` is allowed here only
//! `GlobalAlloc` is an `unsafe trait`: the compiler cannot check that an
//! allocator returns valid memory, so the implementer promises it. This is
//! the one crate where the workspace lets `unsafe` in. Every `unsafe` block
//! gets a `// SAFETY:` comment explaining why it is correct.
//!
//! Start with `docs/ROADMAP.md`, Phase 3.

#![allow(unsafe_code)]
