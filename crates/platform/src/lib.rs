//! # kiln-platform (Phase 4, the window and the OS)
//!
//! The only crate allowed to touch operating-system and windowing APIs. It
//! uses `winit` to open a window and receive keyboard, mouse and resize
//! events (docs/DECISIONS.md D24, D27).
//!
//! ## What goes here
//! - Create the window, and hand its raw handle to `kiln-render` for a
//!   surface
//! - Translate winit events into `kiln_input` types
//! - A `FrameHandler` trait the runtime implements. winit owns the main
//!   loop, so the platform calls the runtime, not the other way round.
//! - The frame order of D25: the next screen buffer is acquired right after
//!   presenting, so the vsync wait falls between frames and input is under a
//!   millisecond old when the game sees it
//! - Vsync (`Fifo`) by default, and an "uncapped" switch for benchmarks
//!
//! ## Rules for this crate
//! - It doesn't know how to draw: it asks `kiln-render` to acquire and
//!   present.
//! - No winit type appears in the public API, so games never compile
//!   against winit (D28).
//! - Zones around acquire and present, to see where the frame waits.
//!
//! Start with `docs/ROADMAP.md`, Phase 4.
