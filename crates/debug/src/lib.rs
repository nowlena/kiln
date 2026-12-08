//! # kiln-debug (Phase 7, the in-game overlay)
//!
//! Draws what kiln-trace measured, on top of the game, toggled with F1.
//!
//! ## What goes here
//! - **Frame graph:** one bar per recent frame, coloured green/yellow/red
//!   against the 16.6 ms budget, with p50 / p99 / worst as text
//! - **Flame chart:** the zones of the last (or a paused) frame as nested bars
//! - **Counters:** allocs/frame, bytes/frame, ticks, and from Phase 9 the
//!   renderer's triangles drawn/culled/clipped and overdraw
//! - **Debug draw:** `debug.line(a, b, color)`, `debug.rect(..)`,
//!   `debug.text(..)`, plus 3D `debug.line3(..)` and `debug.box3(..)` drawn
//!   through the camera, callable during `update`, queued, drawn last,
//!   cleared every frame
//!
//! ## Performance rules for this crate
//! - The debug-draw queue is a `Vec` that is cleared and reused, never
//!   reallocated in steady state.
//! - Do not use `format!` for overlay text: it allocates every call. Write
//!   into one reused `String` with `write!`, or draw digits straight to glyphs.
//! - The overlay measures itself (zone "debug_overlay") so you can see its
//!   own cost.
//!
//! Start with `docs/ROADMAP.md`, Phase 7.
