//! # kiln-input (Phase 6, input state, recording, replay)
//!
//! Pure data. This crate does not know winit exists: `kiln-platform`
//! translates OS events into the `Key` enum here. That split lets input be
//! recorded, saved, replayed and unit tested without a window.
//!
//! ## What goes here
//! - `Key`: your own `#[repr(u8)]` enum of the keys you care about
//! - `KeySet([u64; 2])`: a bitset, one bit per key (16 bytes for 128 keys)
//! - `InputState { down, pressed, released, mouse_delta }`: `pressed`/`released`
//!   are "changed this tick" and are cleared after every simulation step
//! - `InputRecording`: one `InputFrame` per tick, which can be replayed
//!
//! ## Performance rules for this crate
//! - `InputState` is `Copy` and small. Checking a key is one bit test.
//! - A recording is a `Vec` reserved up front. At 16 bytes per tick and 60
//!   ticks/s, an hour is about 3.5 MB.
//!
//! Start with `docs/ROADMAP.md`, Phase 6.
