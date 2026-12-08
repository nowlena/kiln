//! # kiln-input (Phase 4 start; Phase 6: the rest; Phase 8: recording)
//!
//! Pure data. This crate does not know winit exists: `kiln-platform`
//! translates OS events into the [`Key`] enum here. That split lets input be
//! recorded, saved, replayed and unit tested without a window.
//!
//! ## What is here (Phase 4)
//! - [`Key`]: kiln's own `#[repr(u8)]` list of keys. Phase 4 needs Escape
//!   and the arrows; Phase 6 adds the rest of the keyboard, the mouse and
//!   gamepads.
//! - [`KeySet`]: a bitset, one bit per key (16 bytes for 128 keys).
//! - [`InputState`]: which keys are held, and which went down or up since
//!   the last [`end_tick`](InputState::end_tick).
//!
//! ## Still to come
//! - Phase 6: mouse movement and buttons, gamepads.
//! - Phase 8: `InputRecording`, one `InputFrame` per tick, replayable. At 16
//!   bytes per tick and 60 ticks/s, an hour is about 3.5 MB.
//!
//! ## Performance rules for this crate
//! - `InputState` is `Copy` and small. Checking a key is one bit test.

/// A key on the keyboard. kiln's own numbering, so recordings don't depend
/// on the OS or the windowing library.
///
/// Phase 4 lists only what the sandbox uses; Phase 6 adds the rest. The
/// numbers are stable once a recording format exists (Phase 8): add keys at
/// the end.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
#[repr(u8)]
pub enum Key {
    /// Esc. The sandbox quits on it.
    Escape = 0,
    /// Left arrow.
    Left,
    /// Right arrow.
    Right,
    /// Up arrow.
    Up,
    /// Down arrow.
    Down,
}

impl Key {
    /// Every key, in numbering order.
    pub const ALL: [Key; 5] = [Key::Escape, Key::Left, Key::Right, Key::Up, Key::Down];
}

/// A set of keys: one bit per [`Key`]. Room for 128 keys in 16 bytes, so
/// it is copied, compared and cleared in a couple of instructions.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct KeySet([u64; 2]);

const _: () = assert!(size_of::<KeySet>() == 16);

impl KeySet {
    /// No keys.
    pub const EMPTY: KeySet = KeySet([0; 2]);

    /// Which word and bit hold `key`.
    #[inline]
    fn bit(key: Key) -> (usize, u64) {
        let k = key as usize;
        (k / 64, 1u64 << (k % 64))
    }

    /// Is `key` in the set?
    #[inline]
    #[must_use]
    pub fn contains(self, key: Key) -> bool {
        let (w, b) = Self::bit(key);
        self.0[w] & b != 0
    }

    /// Adds `key`.
    #[inline]
    pub fn insert(&mut self, key: Key) {
        let (w, b) = Self::bit(key);
        self.0[w] |= b;
    }

    /// Removes `key`.
    #[inline]
    pub fn remove(&mut self, key: Key) {
        let (w, b) = Self::bit(key);
        self.0[w] &= !b;
    }

    /// True if no key is in the set.
    #[inline]
    #[must_use]
    pub fn is_empty(self) -> bool {
        self.0 == [0; 2]
    }

    /// How many keys are in the set.
    #[inline]
    #[must_use]
    pub fn len(self) -> u32 {
        self.0[0].count_ones() + self.0[1].count_ones()
    }
}

/// The keyboard as the game sees it.
///
/// `pressed` and `released` are "since the last tick": the platform feeds in
/// key events as they arrive, the game reads the state, and the loop calls
/// [`end_tick`](InputState::end_tick) after each simulation step. So a tap
/// shorter than a frame is still seen as one press (and one release).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct InputState {
    /// Keys held down right now.
    pub down: KeySet,
    /// Keys that went down since the last tick.
    pub pressed: KeySet,
    /// Keys that went up since the last tick.
    pub released: KeySet,
}

impl InputState {
    /// Records a key going down (`down == true`) or up. OS key repeat, a
    /// "down" for a key already held, is ignored.
    pub fn key_event(&mut self, key: Key, down: bool) {
        if down {
            if !self.down.contains(key) {
                self.down.insert(key);
                self.pressed.insert(key);
            }
        } else if self.down.contains(key) {
            self.down.remove(key);
            self.released.insert(key);
        }
    }

    /// Is `key` held?
    #[inline]
    #[must_use]
    pub fn is_down(&self, key: Key) -> bool {
        self.down.contains(key)
    }

    /// Did `key` go down since the last tick?
    #[inline]
    #[must_use]
    pub fn was_pressed(&self, key: Key) -> bool {
        self.pressed.contains(key)
    }

    /// Did `key` go up since the last tick?
    #[inline]
    #[must_use]
    pub fn was_released(&self, key: Key) -> bool {
        self.released.contains(key)
    }

    /// Ends a tick: forgets what was pressed and released, keeps what is
    /// held.
    #[inline]
    pub fn end_tick(&mut self) {
        self.pressed = KeySet::EMPTY;
        self.released = KeySet::EMPTY;
    }

    /// Lets go of every key, as when the window loses focus (the OS won't
    /// send the "up" events for keys released elsewhere).
    pub fn release_all(&mut self) {
        self.released.0[0] |= self.down.0[0];
        self.released.0[1] |= self.down.0[1];
        self.down = KeySet::EMPTY;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kiln_math::Rng;

    #[test]
    fn a_tap_is_one_press_and_one_release() {
        let mut s = InputState::default();
        s.key_event(Key::Up, true);
        s.key_event(Key::Up, true); // OS key repeat
        assert!(s.is_down(Key::Up) && s.was_pressed(Key::Up));
        s.key_event(Key::Up, false);
        assert!(!s.is_down(Key::Up));
        assert!(s.was_pressed(Key::Up) && s.was_released(Key::Up));
        s.end_tick();
        assert_eq!(s, InputState::default());
    }

    #[test]
    fn held_keys_survive_end_tick() {
        let mut s = InputState::default();
        s.key_event(Key::Left, true);
        s.end_tick();
        assert!(s.is_down(Key::Left) && !s.was_pressed(Key::Left));
    }

    #[test]
    fn release_all_releases_held_keys() {
        let mut s = InputState::default();
        s.key_event(Key::Left, true);
        s.key_event(Key::Escape, true);
        s.end_tick();
        s.release_all();
        assert!(s.down.is_empty());
        assert!(s.was_released(Key::Left) && s.was_released(Key::Escape));
        assert_eq!(s.released.len(), 2);
    }

    #[test]
    fn an_up_without_a_down_is_ignored() {
        let mut s = InputState::default();
        s.key_event(Key::Down, false);
        assert_eq!(s, InputState::default());
    }

    /// Random key events and ticks against a model with one `bool` per key
    /// and per state. 200 seeds × 500 events.
    #[test]
    fn random_events_match_the_model() {
        let n = Key::ALL.len();
        for seed in 0..200 {
            let mut rng = Rng::new(seed);
            let mut s = InputState::default();
            let (mut down, mut pressed, mut released) =
                (vec![false; n], vec![false; n], vec![false; n]);
            for _ in 0..500 {
                if rng.chance(0.1) {
                    s.end_tick();
                    pressed.fill(false);
                    released.fill(false);
                } else if rng.chance(0.02) {
                    s.release_all();
                    for k in 0..n {
                        released[k] |= down[k];
                        down[k] = false;
                    }
                } else {
                    let k = rng.below(n as u32) as usize;
                    let is_down = rng.chance(0.5);
                    s.key_event(Key::ALL[k], is_down);
                    if is_down && !down[k] {
                        pressed[k] = true;
                    }
                    if !is_down && down[k] {
                        released[k] = true;
                    }
                    down[k] = is_down;
                }
                for (k, &key) in Key::ALL.iter().enumerate() {
                    assert_eq!(s.is_down(key), down[k], "seed {seed}");
                    assert_eq!(s.was_pressed(key), pressed[k], "seed {seed}");
                    assert_eq!(s.was_released(key), released[k], "seed {seed}");
                }
                let count = down.iter().filter(|&&d| d).count() as u32;
                assert_eq!(s.down.len(), count);
            }
        }
    }

    #[test]
    fn key_numbers_are_in_order() {
        for (i, k) in Key::ALL.iter().enumerate() {
            assert_eq!(*k as usize, i);
        }
    }
}
