//! The mouse, and [`InputState`]: everything the keyboard and mouse did.

use crate::keys::{Key, KeySet};
use kiln_math::Vec2;

/// A mouse button.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
#[repr(u8)]
pub enum MouseButton {
    /// The main (usually left) button.
    Left,
    /// The secondary (usually right) button.
    Right,
    /// The wheel, pressed.
    Middle,
    /// The "back" side button.
    Back,
    /// The "forward" side button.
    Forward,
}

impl MouseButton {
    /// Every button, in numbering order.
    pub const ALL: [MouseButton; 5] = [
        MouseButton::Left,
        MouseButton::Right,
        MouseButton::Middle,
        MouseButton::Back,
        MouseButton::Forward,
    ];

    /// A short English name, e.g. `"Left Mouse"`.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            MouseButton::Left => "Left Mouse",
            MouseButton::Right => "Right Mouse",
            MouseButton::Middle => "Middle Mouse",
            MouseButton::Back => "Mouse Back",
            MouseButton::Forward => "Mouse Forward",
        }
    }
}

/// A set of mouse buttons: one bit each.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ButtonSet(u8);

impl ButtonSet {
    /// No buttons.
    pub const EMPTY: ButtonSet = ButtonSet(0);

    /// Is `b` in the set?
    #[inline]
    #[must_use]
    pub fn contains(self, b: MouseButton) -> bool {
        self.0 & (1 << b as u8) != 0
    }

    /// Adds `b`.
    #[inline]
    pub fn insert(&mut self, b: MouseButton) {
        self.0 |= 1 << b as u8;
    }

    /// Removes `b`.
    #[inline]
    pub fn remove(&mut self, b: MouseButton) {
        self.0 &= !(1 << b as u8);
    }

    /// True if no button is in the set.
    #[inline]
    #[must_use]
    pub fn is_empty(self) -> bool {
        self.0 == 0
    }

    /// The set as bits: bit `n` is button number `n` (for recordings).
    #[inline]
    #[must_use]
    pub const fn to_bits(self) -> u8 {
        self.0
    }

    /// The set from [`to_bits`](ButtonSet::to_bits)'s bits. Bits that name
    /// no button are dropped.
    #[inline]
    #[must_use]
    pub const fn from_bits(bits: u8) -> ButtonSet {
        ButtonSet(bits & 0b1_1111)
    }

    /// The buttons in either set.
    #[inline]
    #[must_use]
    pub fn union(self, o: ButtonSet) -> ButtonSet {
        ButtonSet(self.0 | o.0)
    }
}

/// The keyboard and mouse as the game sees them.
///
/// Like a `KeyboardEvent` / `MouseEvent` log already folded into state:
/// "down" is what is held now; "pressed" and "released" are what changed
/// since the last [`end_tick`](InputState::end_tick). A tap shorter than a
/// frame is still seen as one press and one release. Mouse motion and the
/// wheel are sums since the last `end_tick`.
///
/// The platform fills one per frame; the runtime folds each frame's into
/// the one its ticks read ([`accumulate`](InputState::accumulate)), so a
/// frame that runs no tick (a 144 Hz screen, 60 ticks a second) loses
/// nothing.
///
/// `Copy`, 80 bytes: checking a key is one bit test.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct InputState {
    /// Keys held down right now.
    pub down: KeySet,
    /// Keys that went down since the last tick.
    pub pressed: KeySet,
    /// Keys that went up since the last tick.
    pub released: KeySet,
    /// Mouse buttons held right now.
    pub mouse_down: ButtonSet,
    /// Mouse buttons that went down since the last tick.
    pub mouse_pressed: ButtonSet,
    /// Mouse buttons that went up since the last tick.
    pub mouse_released: ButtonSet,
    /// The cursor's position in the window, in physical pixels from the
    /// top-left (the same space as 2D drawing, D37). `None` while it is
    /// outside the window.
    pub cursor: Option<Vec2>,
    /// How far the mouse moved since the last tick, in pixels (x right, y
    /// down). While the cursor is captured this is the mouse's own motion,
    /// before the OS's pointer acceleration, and it doesn't stop at the
    /// screen's edge (D47). Mouse-look reads this.
    pub motion: Vec2,
    /// How far the wheel turned since the last tick, in notches (lines);
    /// `y` is positive away from the user. Touchpads give fractions.
    pub wheel: Vec2,
}

const _: () = assert!(size_of::<InputState>() == 80);

impl InputState {
    /// Records a key going down (`down == true`) or up. OS key repeat, a
    /// "down" for a key already held, is ignored, and so is an "up" for a
    /// key that isn't held.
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

    /// Records a mouse button going down or up, as for keys.
    pub fn button_event(&mut self, button: MouseButton, down: bool) {
        if down {
            if !self.mouse_down.contains(button) {
                self.mouse_down.insert(button);
                self.mouse_pressed.insert(button);
            }
        } else if self.mouse_down.contains(button) {
            self.mouse_down.remove(button);
            self.mouse_released.insert(button);
        }
    }

    /// The cursor moved to `pos`. With `count_motion`, the move also adds
    /// to [`motion`](InputState::motion) (the platform passes `false` while
    /// the cursor is captured, when raw motion arrives instead through
    /// [`add_motion`](InputState::add_motion)). The first position after
    /// the cursor enters the window adds no motion.
    pub fn cursor_moved(&mut self, pos: Vec2, count_motion: bool) {
        if count_motion && let Some(prev) = self.cursor {
            self.motion += pos - prev;
        }
        self.cursor = Some(pos);
    }

    /// The cursor left the window.
    pub fn cursor_left(&mut self) {
        self.cursor = None;
    }

    /// Adds mouse motion, in pixels.
    #[inline]
    pub fn add_motion(&mut self, delta: Vec2) {
        self.motion += delta;
    }

    /// Adds wheel movement, in notches.
    #[inline]
    pub fn add_wheel(&mut self, delta: Vec2) {
        self.wheel += delta;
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

    /// Is mouse button `b` held?
    #[inline]
    #[must_use]
    pub fn is_mouse_down(&self, b: MouseButton) -> bool {
        self.mouse_down.contains(b)
    }

    /// Did mouse button `b` go down since the last tick?
    #[inline]
    #[must_use]
    pub fn was_mouse_pressed(&self, b: MouseButton) -> bool {
        self.mouse_pressed.contains(b)
    }

    /// Did mouse button `b` go up since the last tick?
    #[inline]
    #[must_use]
    pub fn was_mouse_released(&self, b: MouseButton) -> bool {
        self.mouse_released.contains(b)
    }

    /// Ends a tick: forgets what was pressed and released, the motion and
    /// the wheel; keeps what is held and where the cursor is.
    #[inline]
    pub fn end_tick(&mut self) {
        self.pressed = KeySet::EMPTY;
        self.released = KeySet::EMPTY;
        self.mouse_pressed = ButtonSet::EMPTY;
        self.mouse_released = ButtonSet::EMPTY;
        self.motion = Vec2::ZERO;
        self.wheel = Vec2::ZERO;
    }

    /// Lets go of every key and button, as when the window loses focus (the
    /// OS won't send the "up" events for keys released elsewhere).
    pub fn release_all(&mut self) {
        self.released = self.released.union(self.down);
        self.down = KeySet::EMPTY;
        self.mouse_released = self.mouse_released.union(self.mouse_down);
        self.mouse_down = ButtonSet::EMPTY;
    }

    /// Removes every trace of `key`: not held, not pressed, not released.
    /// The runtime uses it to keep its own keys (F1, F2, F12: the
    /// overlay's) from the game.
    #[inline]
    pub fn forget(&mut self, key: Key) {
        self.down.remove(key);
        self.pressed.remove(key);
        self.released.remove(key);
    }

    /// Folds `newer` (what happened since, e.g. one frame's events) into
    /// this state: held keys and the cursor become `newer`'s; presses,
    /// releases, motion and wheel add up. The result is the same as if
    /// every event had been fed into `self` directly.
    #[inline]
    pub fn accumulate(&mut self, newer: &InputState) {
        self.down = newer.down;
        self.pressed = self.pressed.union(newer.pressed);
        self.released = self.released.union(newer.released);
        self.mouse_down = newer.mouse_down;
        self.mouse_pressed = self.mouse_pressed.union(newer.mouse_pressed);
        self.mouse_released = self.mouse_released.union(newer.mouse_released);
        self.cursor = newer.cursor;
        self.motion += newer.motion;
        self.wheel += newer.wheel;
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
    fn held_keys_and_buttons_survive_end_tick() {
        let mut s = InputState::default();
        s.key_event(Key::Left, true);
        s.button_event(MouseButton::Right, true);
        s.end_tick();
        assert!(s.is_down(Key::Left) && !s.was_pressed(Key::Left));
        assert!(s.is_mouse_down(MouseButton::Right) && !s.was_mouse_pressed(MouseButton::Right));
    }

    #[test]
    fn release_all_releases_held_keys_and_buttons() {
        let mut s = InputState::default();
        s.key_event(Key::Left, true);
        s.key_event(Key::Escape, true);
        s.button_event(MouseButton::Left, true);
        s.end_tick();
        s.release_all();
        assert!(s.down.is_empty() && s.mouse_down.is_empty());
        assert!(s.was_released(Key::Left) && s.was_released(Key::Escape));
        assert!(s.was_mouse_released(MouseButton::Left));
        assert_eq!(s.released.len(), 2);
    }

    #[test]
    fn an_up_without_a_down_is_ignored() {
        let mut s = InputState::default();
        s.key_event(Key::Down, false);
        s.button_event(MouseButton::Back, false);
        assert_eq!(s, InputState::default());
    }

    #[test]
    fn cursor_moves_add_motion_only_when_asked_and_after_the_first() {
        let mut s = InputState::default();
        s.cursor_moved(Vec2::new(100.0, 100.0), true);
        assert_eq!(s.motion, Vec2::ZERO, "entering the window isn't motion");
        s.cursor_moved(Vec2::new(103.0, 96.0), true);
        assert_eq!(s.motion, Vec2::new(3.0, -4.0));
        s.cursor_moved(Vec2::new(200.0, 200.0), false);
        assert_eq!(s.motion, Vec2::new(3.0, -4.0));
        assert_eq!(s.cursor, Some(Vec2::new(200.0, 200.0)));
        s.add_motion(Vec2::new(1.0, 1.0));
        s.add_wheel(Vec2::new(0.0, -2.0));
        s.end_tick();
        assert_eq!((s.motion, s.wheel), (Vec2::ZERO, Vec2::ZERO));
        assert_eq!(s.cursor, Some(Vec2::new(200.0, 200.0)));
        s.cursor_left();
        s.cursor_moved(Vec2::new(5.0, 5.0), true);
        assert_eq!(s.motion, Vec2::ZERO);
    }

    /// One random input event.
    #[derive(Clone, Copy, Debug)]
    enum Event {
        Key(Key, bool),
        Button(MouseButton, bool),
        Cursor(Vec2, bool),
        Left,
        Motion(Vec2),
        Wheel(Vec2),
        ReleaseAll,
    }

    /// A vector of whole numbers in `-r..r`, so sums are exact in any order.
    fn whole(rng: &mut Rng, r: u32) -> Vec2 {
        #[allow(clippy::cast_precision_loss, reason = "small numbers")]
        let mut c = || rng.below(2 * r) as f32 - r as f32;
        Vec2::new(c(), c())
    }

    fn random_event(rng: &mut Rng) -> Event {
        match rng.below(100) {
            0..40 => Event::Key(
                Key::ALL[rng.below(8) as usize * 13 % Key::ALL.len()],
                rng.chance(0.5),
            ),
            40..60 => Event::Button(MouseButton::ALL[rng.below(5) as usize], rng.chance(0.5)),
            60..75 => Event::Cursor(whole(rng, 500), rng.chance(0.5)),
            75..77 => Event::Left,
            77..90 => Event::Motion(whole(rng, 20)),
            90..98 => Event::Wheel(whole(rng, 3)),
            _ => Event::ReleaseAll,
        }
    }

    fn apply(s: &mut InputState, e: Event) {
        match e {
            Event::Key(k, d) => s.key_event(k, d),
            Event::Button(b, d) => s.button_event(b, d),
            Event::Cursor(p, m) => s.cursor_moved(p, m),
            Event::Left => s.cursor_left(),
            Event::Motion(d) => s.add_motion(d),
            Event::Wheel(d) => s.add_wheel(d),
            Event::ReleaseAll => s.release_all(),
        }
    }

    /// Random key events and ticks against a model with one `bool` per key
    /// and per state. 200 seeds × 500 events.
    #[test]
    fn random_key_events_match_the_model() {
        let keys = &Key::ALL[..12];
        let n = keys.len();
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
                    s.key_event(keys[k], is_down);
                    if is_down && !down[k] {
                        pressed[k] = true;
                    }
                    if !is_down && down[k] {
                        released[k] = true;
                    }
                    down[k] = is_down;
                }
                for (k, &key) in keys.iter().enumerate() {
                    assert_eq!(s.is_down(key), down[k], "seed {seed}");
                    assert_eq!(s.was_pressed(key), pressed[k], "seed {seed}");
                    assert_eq!(s.was_released(key), released[k], "seed {seed}");
                }
                let count = down.iter().filter(|&&d| d).count() as u32;
                assert_eq!(s.down.len(), count);
            }
        }
    }

    /// The runtime's arrangement: events go into a per-frame state that is
    /// folded into the per-tick state at each frame's start; ticks run 0 to
    /// 3 times a frame. It must equal feeding the events straight into the
    /// tick state. 300 seeds × 400 events.
    #[test]
    fn accumulating_frames_equals_feeding_events_directly() {
        for seed in 0..300 {
            let mut rng = Rng::new(seed);
            let mut direct = InputState::default();
            let mut frame = InputState::default();
            let mut tick = InputState::default();
            for _ in 0..400 {
                if rng.chance(0.15) {
                    // A frame boundary: fold, then run some ticks.
                    tick.accumulate(&frame);
                    frame.end_tick();
                    assert_eq!(tick, direct, "seed {seed}");
                    for _ in 0..rng.below(4) {
                        tick.end_tick();
                        direct.end_tick();
                    }
                } else {
                    let e = random_event(&mut rng);
                    apply(&mut frame, e);
                    apply(&mut direct, e);
                }
            }
        }
    }
}
