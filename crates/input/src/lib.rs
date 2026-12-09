//! # kiln-input (Phase 6: keyboard, mouse, actions)
//!
//! Pure data. This crate does not know winit exists: `kiln-platform`
//! translates OS events into the types here. That split lets input be
//! recorded, saved, replayed and unit tested without a window.
//!
//! ## What is here
//! - [`Key`]: the whole keyboard, by physical position (D47), as kiln's own
//!   `#[repr(u8)]` numbers; [`KeySet`], a 128-bit set of them.
//! - [`MouseButton`] and [`ButtonSet`].
//! - [`InputState`]: what is held, what went down or up since the last
//!   tick, the cursor, mouse motion and the wheel.
//! - Actions ([`Action`], [`Axis`], [`ActionMap`], [`ActionState`]): game
//!   code asks "is `JUMP` down?" and a table of bindings says which keys and
//!   buttons mean `JUMP`. Evaluated once per tick into bits. An
//!   `ActionMap` saves to bytes and reads back, for replays (Phase 8).
//!
//! Recording input is `kiln-replay`'s job (Phase 8): `KeySet` and
//! `ButtonSet` give their raw bits for it, and key numbers never change.
//!
//! ## Still to come
//! - Gamepads (D48: a later phase). `InputState` must leave room for their
//!   buttons and sticks.
//!
//! ## Performance rules for this crate
//! - Everything per tick is `Copy` and small: `InputState` is 80 bytes,
//!   `ActionState` 56. Checking a key or an action is one bit test.
//! - Bindings are a `Vec` scanned in order, never a hash map (D1).

mod actions;
mod keys;
mod state;

pub use actions::{
    Action, ActionMap, ActionSet, ActionState, Axis, Control, MAX_ACTIONS, MAX_AXES,
};
pub use keys::{Key, KeySet};
pub use state::{ButtonSet, InputState, MouseButton};

const _: () = assert!(size_of::<ActionState>() == 56);
