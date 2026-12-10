//! # kiln-debug (Phase 7, the in-game overlay)
//!
//! See where the time goes while the game runs, and draw what the code is
//! thinking (docs/DECISIONS.md D51–D55).
//!
//! ## What is here
//! - [`Overlay`] (F1): a 240-frame graph of frame times, coloured against
//!   the budget (one display refresh with vsync), with CPU and GPU lines;
//!   p50 / p99 / worst for frame, CPU and GPU, rebuilt four times a second;
//!   a flame chart of the slowest frame of each second (F2 freezes it);
//!   allocations per frame (kiln's own in red unless 0), draw calls,
//!   ticks, and the game's `counter!`s. The runtime owns one and draws it
//!   after the game, in the same frame encoder (D51).
//! - **Debug draw** ([`line()`], [`sphere`], [`text`], [`screen_rect`], ...):
//!   free functions callable from anywhere, like `console.log` but in the
//!   world. Each thread queues into its own buffer; shapes from a tick last
//!   until the next tick, shapes from `render` one frame (D53). Drawn on
//!   top of everything, through the camera the game passes with
//!   `RenderCtx::set_camera`.
//! - **F12** ([`Overlay::export_trace`]): copies the trace and writes a
//!   Perfetto file on a background thread (D54).
//! - [`write_fixed`]: numbers into a reused `String`, 5× faster than
//!   `write!`'s `{:.2}` (D52).
//!
//! ```
//! use kiln_debug as debug;
//! use kiln_math::{Color, Vec3};
//! // Anywhere in `update` or `render`:
//! debug::line(Vec3::ZERO, Vec3::Y, Color::GREEN);
//! debug::sphere(Vec3::new(0.0, 1.0, 0.0), 0.5, Color::YELLOW);
//! debug::text(Vec3::new(0.0, 2.0, 0.0), Color::WHITE, "spawn point");
//! ```
//!
//! ## The `enabled` feature
//! Debug draw is behind `enabled`, which the `kiln` crate turns on by
//! default (its `debug-draw` feature). Off, every debug-draw function is
//! empty and inlined, so the calls compile to nothing; arguments without
//! side effects are removed by the optimizer. The overlay stays.
//!
//! ## Performance rules for this crate
//! - Nothing allocates per frame: queues and canvases have fixed
//!   capacities, reserved once. Shapes beyond a queue's capacity are
//!   dropped and counted on the overlay, never allocated for.
//! - No `format!` for overlay text: numbers go into reused `String`s with
//!   [`write_fixed`] or `write!`.
//! - The overlay measures itself: zones "debug::record" and "debug overlay".

mod draw;
// Unit tests count their own thread's allocations (`thread_stats`), which
// needs the counting allocator in the test program.
#[cfg(test)]
#[global_allocator]
static COUNTING: kiln_alloc::CountingAlloc = kiln_alloc::CountingAlloc;
mod export;
mod num;
mod overlay;

pub use draw::{
    CHAR_CAPACITY, DrawStats, LINE_CAPACITY, SHAPE_CAPACITY, TEXT_CAPACITY, aabb, arrow, axes,
    begin_tick, capsule, circle, cross, end_tick, flush_thread, line, obb, reserve_main_thread,
    reserve_thread, screen_line, screen_rect, screen_rect_outline, screen_text, sphere, stats,
    text,
};
pub use num::{MAX_DECIMALS, write_fixed};
pub use overlay::{FrameInfo, GRAPH_FRAMES, Overlay, Sample};
