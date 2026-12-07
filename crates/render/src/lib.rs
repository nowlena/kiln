//! # kiln-render (Phase 5, CPU software renderer)
//!
//! Draws into a block of pixels you own: a `Vec<u32>`, one `u32` per pixel.
//! There is no GPU here yet. Writing a rasterizer by hand first teaches what
//! a GPU does for you, and it runs anywhere (including WSL2).
//!
//! ## What goes here
//! - `Framebuffer { width, height, pixels: Vec<u32> }` at a low internal
//!   resolution (e.g. 480x270). `kiln-platform` scales it up to the window.
//! - `clear`, `fill_rect`, `draw_rect`, `draw_line` (Bresenham), `fill_circle`
//! - `blit` for sprites, with clipping at the edges
//! - Bitmap text: an 8x8 font where each glyph is one `u64` (8 rows x 8 bits)
//!
//! ## Performance rules for this crate
//! - Clip once, before the loop. Never bounds-check per pixel.
//! - Work row by row: take a row as a slice, then `.fill()` or
//!   `.copy_from_slice()` it. These compile to memset/memcpy.
//! - The framebuffer is allocated once and reused every frame.
//! - One `zone!` per public draw function, so the flame chart shows
//!   rendering costs.
//!
//! Start with `docs/ROADMAP.md`, Phase 5.
