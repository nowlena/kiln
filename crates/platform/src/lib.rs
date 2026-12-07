//! # kiln-platform (Phase 4, the window and the OS)
//!
//! The only crate allowed to touch operating-system APIs. It uses two small
//! crates:
//! - `winit`: opens a window and delivers keyboard/mouse/resize events
//! - `softbuffer`: gives you the window's pixels as a `&mut [u32]` to fill
//!
//! ## What goes here
//! - Create the window and the softbuffer surface
//! - Translate winit key events into `kiln_input::Key`
//! - Each frame: hand the frame callback the input, then scale the engine's
//!   small framebuffer up to the window (nearest-neighbour, integer scale) and
//!   present it
//! - A `FrameHandler` trait the runtime implements. winit owns the main
//!   loop, so the platform calls the runtime, not the other way round.
//!
//! ## Performance rules for this crate
//! - Upscaling is the most expensive thing done per frame at first (a 1080p
//!   window is 2 million pixels). Scale one row, then copy that finished row
//!   down for the repeated rows with `copy_within`.
//! - Wrap the upscale and present in zones, to see the cost.
//!
//! Start with `docs/ROADMAP.md`, Phase 4.
