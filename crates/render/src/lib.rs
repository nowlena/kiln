//! # kiln-render (Phases 5, 9, 10, 13–15: CPU software renderer)
//!
//! Draws into a block of pixels you own: a `Vec<u32>`, one `u32` per pixel.
//! There is no GPU here yet. Writing a rasterizer by hand first teaches what
//! a GPU does for you, and it runs anywhere (including WSL2).
//!
//! ## What goes here
//! - `Framebuffer { width, height, pixels: Vec<u32> }` at a low internal
//!   resolution (e.g. 480x270). `kiln-platform` scales it up to the window.
//! - 2D (Phase 5): `clear`, `fill_rect`, `draw_line` (Bresenham), bitmap
//!   text (an 8x8 font, one `u64` per glyph). Used for the overlay and HUDs.
//! - `Camera` (Phase 6): position, yaw, pitch, `view()`, `proj(aspect)`
//! - 3D (Phase 9): `DepthBuffer`, triangle rasterization with edge
//!   functions, backface culling, `draw_mesh`
//! - Clipping and frustum culling (Phase 10), lighting (13), textures (14),
//!   multithreaded bands (15)
//!
//! Split it into modules as it grows: `framebuffer`, `draw2d`, `text`,
//! `camera`, `raster`, `clip`.
//!
//! ## Performance rules for this crate
//! - Clip once, before the loop. Never bounds-check per pixel.
//! - Transform each vertex once per frame, then index into the results.
//! - Step edge functions, depth and colour incrementally (add a constant
//!   per pixel) instead of recomputing them.
//! - Work row by row: take a row as a slice, then `.fill()` or
//!   `.copy_from_slice()` it. These compile to memset/memcpy.
//! - The framebuffer, depth buffer and vertex scratch buffers are allocated
//!   once and reused every frame.
//! - One `zone!` per public draw function, so the flame chart shows
//!   rendering costs.
//!
//! Start with `docs/ROADMAP.md`, Phase 5.
