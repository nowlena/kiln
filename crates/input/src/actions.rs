//! Actions: game code asks "is `JUMP` down?", and a table of bindings
//! says which keys and buttons mean `JUMP` (D47).

use crate::keys::Key;
use crate::state::{InputState, MouseButton};
use kiln_math::Vec2;

/// A game's name for something the player does: jump, fire, open the map.
/// A game declares its own, numbered from 0, at most 64:
///
/// ```
/// use kiln_input::Action;
/// const JUMP: Action = Action(0);
/// const FIRE: Action = Action(1);
/// ```
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Action(pub u8);

/// A game's name for something with a direction: move left/right, zoom.
/// Numbered from 0, fewer than [`MAX_AXES`]. Its value is -1, 0 or 1 from
/// keys today (gamepad sticks later, D48).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Axis(pub u8);

/// How many actions a game can have: one bit each in an [`ActionSet`].
pub const MAX_ACTIONS: usize = 64;

/// How many axes a game can have.
pub const MAX_AXES: usize = 8;

/// Something on the keyboard or mouse that can be bound to an action.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Control {
    /// A key.
    Key(Key),
    /// A mouse button.
    Mouse(MouseButton),
}

impl From<Key> for Control {
    fn from(k: Key) -> Control {
        Control::Key(k)
    }
}

impl From<MouseButton> for Control {
    fn from(b: MouseButton) -> Control {
        Control::Mouse(b)
    }
}

impl Control {
    /// (held, pressed this tick, released this tick).
    #[inline]
    fn read(self, input: &InputState) -> (bool, bool, bool) {
        match self {
            Control::Key(k) => (
                input.down.contains(k),
                input.pressed.contains(k),
                input.released.contains(k),
            ),
            Control::Mouse(b) => (
                input.mouse_down.contains(b),
                input.mouse_pressed.contains(b),
                input.mouse_released.contains(b),
            ),
        }
    }

    /// A short English name, e.g. `"Space"` or `"Left Mouse"`.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Control::Key(k) => k.name(),
            Control::Mouse(b) => b.name(),
        }
    }
}

fn write_control(out: &mut Vec<u8>, c: Control) {
    match c {
        Control::Key(k) => out.extend_from_slice(&[0, k as u8]),
        Control::Mouse(b) => out.extend_from_slice(&[1, b as u8]),
    }
}

fn read_control(kind: u8, index: u8) -> Option<Control> {
    let i = usize::from(index);
    match kind {
        0 => Key::ALL.get(i).map(|&k| Control::Key(k)),
        1 => MouseButton::ALL.get(i).map(|&b| Control::Mouse(b)),
        _ => None,
    }
}

/// A set of actions: one bit each, 8 bytes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ActionSet(u64);

impl ActionSet {
    /// No actions.
    pub const EMPTY: ActionSet = ActionSet(0);

    /// Is `a` in the set?
    #[inline]
    #[must_use]
    pub fn contains(self, a: Action) -> bool {
        self.0 & (1u64 << a.0) != 0
    }

    /// Adds `a`.
    #[inline]
    pub fn insert(&mut self, a: Action) {
        self.0 |= 1u64 << a.0;
    }

    /// True if no action is in the set.
    #[inline]
    #[must_use]
    pub fn is_empty(self) -> bool {
        self.0 == 0
    }

    /// How many actions are in the set.
    #[inline]
    #[must_use]
    pub fn len(self) -> u32 {
        self.0.count_ones()
    }
}

/// One entry in an [`ActionMap`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Binding {
    Button {
        control: Control,
        action: Action,
    },
    Axis {
        negative: Control,
        positive: Control,
        axis: Axis,
    },
}

/// Which controls mean which actions: a list of bindings, scanned in order
/// each tick ([`evaluate`](ActionMap::evaluate)). No hashing (D1): a few
/// dozen bindings cost well under a microsecond (`cargo bench -p
/// kiln-input`).
///
/// An action can have several bindings (W and Up both mean "forward"); it
/// is down while any of them is held.
///
/// ```
/// use kiln_input::{Action, ActionMap, Axis, Key, MouseButton};
/// const JUMP: Action = Action(0);
/// const FIRE: Action = Action(1);
/// const MOVE_X: Axis = Axis(0);
/// let mut map = ActionMap::new();
/// map.bind(JUMP, Key::Space)
///     .bind(FIRE, MouseButton::Left)
///     .bind_axis(MOVE_X, Key::A, Key::D)
///     .bind_axis(MOVE_X, Key::Left, Key::Right);
/// assert_eq!(map.len(), 4);
/// ```
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ActionMap {
    bindings: Vec<Binding>,
}

impl ActionMap {
    /// No bindings.
    #[must_use]
    pub fn new() -> ActionMap {
        ActionMap::default()
    }

    /// Makes `control` (a [`Key`] or a [`MouseButton`]) trigger `action`.
    ///
    /// # Panics
    /// If `action` is 64 or more ([`MAX_ACTIONS`]).
    pub fn bind(&mut self, action: Action, control: impl Into<Control>) -> &mut ActionMap {
        assert!(
            usize::from(action.0) < MAX_ACTIONS,
            "{action:?}: at most {MAX_ACTIONS} actions"
        );
        self.bindings.push(Binding::Button {
            control: control.into(),
            action,
        });
        self
    }

    /// Makes `negative` push `axis` towards -1 and `positive` towards +1
    /// (both held: 0). Several bindings on one axis add up, clamped to
    /// -1..=1.
    ///
    /// # Panics
    /// If `axis` is [`MAX_AXES`] or more.
    pub fn bind_axis(
        &mut self,
        axis: Axis,
        negative: impl Into<Control>,
        positive: impl Into<Control>,
    ) -> &mut ActionMap {
        assert!(
            usize::from(axis.0) < MAX_AXES,
            "{axis:?}: at most {MAX_AXES} axes"
        );
        self.bindings.push(Binding::Axis {
            negative: negative.into(),
            positive: positive.into(),
            axis,
        });
        self
    }

    /// Removes every binding of `action`, to rebind it.
    pub fn unbind(&mut self, action: Action) {
        self.bindings
            .retain(|b| !matches!(*b, Binding::Button { action: a, .. } if a == action));
    }

    /// Removes every binding.
    pub fn clear(&mut self) {
        self.bindings.clear();
    }

    /// How many bindings there are.
    #[must_use]
    pub fn len(&self) -> usize {
        self.bindings.len()
    }

    /// True if there are no bindings.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.bindings.is_empty()
    }

    /// The controls bound to `action`, in binding order (for a "controls"
    /// menu).
    pub fn controls(&self, action: Action) -> impl Iterator<Item = Control> + '_ {
        self.bindings.iter().filter_map(move |b| match *b {
            Binding::Button { control, action: a } if a == action => Some(control),
            _ => None,
        })
    }

    /// Appends the bindings to `out` as bytes, in order: a `u32` count
    /// (little-endian), then per binding a tag (0 a button, 1 an axis) and
    /// its controls and action. Controls are two bytes: 0 and a [`Key`]
    /// number, or 1 and a [`MouseButton`] number. Replays save the map this
    /// way (D58, D60), so they don't depend on the player's bindings.
    pub fn write_to(&self, out: &mut Vec<u8>) {
        let n = u32::try_from(self.bindings.len()).unwrap_or(u32::MAX);
        out.extend_from_slice(&n.to_le_bytes());
        for b in self.bindings.iter().take(n as usize) {
            match *b {
                Binding::Button { control, action } => {
                    out.push(0);
                    write_control(out, control);
                    out.push(action.0);
                }
                Binding::Axis {
                    negative,
                    positive,
                    axis,
                } => {
                    out.push(1);
                    write_control(out, negative);
                    write_control(out, positive);
                    out.push(axis.0);
                }
            }
        }
    }

    /// Reads bindings written by [`write_to`](ActionMap::write_to) from
    /// the start of `bytes`, and moves `bytes` past them. `None` if they
    /// are cut off or name a key, button, action or axis that doesn't
    /// exist.
    #[must_use]
    pub fn read_from(bytes: &mut &[u8]) -> Option<ActionMap> {
        let mut take = |n: usize| -> Option<&[u8]> {
            let (head, rest) = bytes.split_at_checked(n)?;
            *bytes = rest;
            Some(head)
        };
        let count = u32::from_le_bytes(take(4)?.try_into().ok()?);
        let mut map = ActionMap::new();
        for _ in 0..count {
            match take(1)?[0] {
                0 => {
                    let b = take(3)?;
                    let control = read_control(b[0], b[1])?;
                    if usize::from(b[2]) >= MAX_ACTIONS {
                        return None;
                    }
                    map.bind(Action(b[2]), control);
                }
                1 => {
                    let b = take(5)?;
                    let (negative, positive) =
                        (read_control(b[0], b[1])?, read_control(b[2], b[3])?);
                    if usize::from(b[4]) >= MAX_AXES {
                        return None;
                    }
                    map.bind_axis(Axis(b[4]), negative, positive);
                }
                _ => return None,
            }
        }
        Some(map)
    }

    /// Works out this tick's actions from `input` into `state`. `state`
    /// keeps last tick's, which it needs to tell a press from a hold: call
    /// this once per tick, on the same `state`.
    ///
    /// An action is **pressed** in the tick it goes from up to down (or is
    /// tapped within the tick), and **released** in the tick it goes from
    /// down to up. A held action let go and pressed again within one tick
    /// (fire mashed at a low frame rate) is both released and pressed. With
    /// two keys bound, pressing the second while the first is held is not a
    /// new press, and neither is tapping it.
    ///
    /// With one control bound, the action's pressed and released are
    /// exactly the control's (D90).
    pub fn evaluate(&self, input: &InputState, state: &mut ActionState) {
        let mut down = 0u64;
        let mut pressed = 0u64;
        let mut released = 0u64;
        // Controls pressed *and* released this tick: a full up/down cycle.
        let mut cycled = 0u64;
        // Controls down all tick (down and never pressed: a press would
        // have needed a release first).
        let mut held = 0u64;
        let mut axes = [0.0f32; MAX_AXES];
        for b in &self.bindings {
            match *b {
                Binding::Button { control, action } => {
                    let (d, p, r) = control.read(input);
                    let bit = 1u64 << action.0;
                    down |= if d { bit } else { 0 };
                    pressed |= if p { bit } else { 0 };
                    released |= if r { bit } else { 0 };
                    cycled |= if p && r { bit } else { 0 };
                    held |= if d && !p { bit } else { 0 };
                }
                Binding::Axis {
                    negative,
                    positive,
                    axis,
                } => {
                    let n = f32::from(u8::from(negative.read(input).0));
                    let p = f32::from(u8::from(positive.read(input).0));
                    axes[usize::from(axis.0)] += p - n;
                }
            }
        }
        let before = state.down.0;
        // A control that went up and down this tick, while no other held
        // the action throughout, let the action go and pressed it again
        // (R1: before, a re-press while held reported neither).
        let again = cycled & !held;
        state.down = ActionSet(down);
        state.pressed = ActionSet((!before & (down | pressed)) | again);
        state.released = ActionSet((!down & (before | released)) | again);
        for (out, v) in state.axes.iter_mut().zip(axes) {
            *out = v.clamp(-1.0, 1.0);
        }
    }
}

/// This tick's actions: what [`ActionMap::evaluate`] worked out. The game
/// reads it as `ctx.actions`.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ActionState {
    /// Actions held now.
    pub down: ActionSet,
    /// Actions that went down this tick.
    pub pressed: ActionSet,
    /// Actions that went up this tick.
    pub released: ActionSet,
    /// Each axis's value, -1 to 1.
    pub axes: [f32; MAX_AXES],
}

impl ActionState {
    /// Is `a` held?
    #[inline]
    #[must_use]
    pub fn is_down(&self, a: Action) -> bool {
        self.down.contains(a)
    }

    /// Did `a` go down this tick?
    #[inline]
    #[must_use]
    pub fn was_pressed(&self, a: Action) -> bool {
        self.pressed.contains(a)
    }

    /// Did `a` go up this tick?
    #[inline]
    #[must_use]
    pub fn was_released(&self, a: Action) -> bool {
        self.released.contains(a)
    }

    /// `axis`'s value, -1 to 1.
    ///
    /// # Panics
    /// If `axis` is [`MAX_AXES`] or more.
    #[inline]
    #[must_use]
    pub fn axis(&self, axis: Axis) -> f32 {
        self.axes[usize::from(axis.0)]
    }

    /// Two axes as a direction no longer than 1, for movement: holding W
    /// and D together moves no faster than W alone.
    #[must_use]
    pub fn axis_pair(&self, x: Axis, y: Axis) -> Vec2 {
        let v = Vec2::new(self.axis(x), self.axis(y));
        let len2 = v.length_squared();
        if len2 > 1.0 { v / len2.sqrt() } else { v }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kiln_math::Rng;

    const JUMP: Action = Action(0);
    const FIRE: Action = Action(63);
    const MOVE_X: Axis = Axis(0);
    const MOVE_Y: Axis = Axis(7);

    fn map() -> ActionMap {
        let mut m = ActionMap::new();
        m.bind(JUMP, Key::Space)
            .bind(JUMP, Key::W)
            .bind(FIRE, MouseButton::Left)
            .bind_axis(MOVE_X, Key::A, Key::D)
            .bind_axis(MOVE_X, Key::Left, Key::Right)
            .bind_axis(MOVE_Y, Key::S, Key::W);
        m
    }

    #[test]
    fn a_map_round_trips_through_bytes() {
        let m = map();
        let mut bytes = Vec::new();
        m.write_to(&mut bytes);
        bytes.push(0xAA); // whatever follows is left alone
        let mut rest = &bytes[..];
        assert_eq!(ActionMap::read_from(&mut rest), Some(m));
        assert_eq!(rest, &[0xAA]);
        // Cut off anywhere: refused, never a panic.
        for n in 0..bytes.len() - 1 {
            assert_eq!(ActionMap::read_from(&mut &bytes[..n]), None, "{n} bytes");
        }
        // A key number that doesn't exist.
        let mut bad = Vec::new();
        ActionMap::new().bind(JUMP, Key::A).write_to(&mut bad);
        bad[6] = 250;
        assert_eq!(ActionMap::read_from(&mut &bad[..]), None);
    }

    #[test]
    fn press_hold_release() {
        let m = map();
        let mut input = InputState::default();
        let mut s = ActionState::default();
        input.key_event(Key::Space, true);
        m.evaluate(&input, &mut s);
        assert!(s.is_down(JUMP) && s.was_pressed(JUMP) && !s.was_released(JUMP));
        input.end_tick();
        m.evaluate(&input, &mut s);
        assert!(s.is_down(JUMP) && !s.was_pressed(JUMP));
        input.key_event(Key::Space, false);
        m.evaluate(&input, &mut s);
        assert!(!s.is_down(JUMP) && s.was_released(JUMP));
        input.end_tick();
        m.evaluate(&input, &mut s);
        assert_eq!(s, ActionState::default());
    }

    #[test]
    fn a_tap_inside_one_tick_is_pressed_and_released() {
        let m = map();
        let mut input = InputState::default();
        let mut s = ActionState::default();
        input.button_event(MouseButton::Left, true);
        input.button_event(MouseButton::Left, false);
        m.evaluate(&input, &mut s);
        assert!(!s.is_down(FIRE) && s.was_pressed(FIRE) && s.was_released(FIRE));
    }

    #[test]
    fn a_second_key_on_a_held_action_is_not_a_new_press() {
        let m = map();
        let mut input = InputState::default();
        let mut s = ActionState::default();
        input.key_event(Key::Space, true);
        m.evaluate(&input, &mut s);
        input.end_tick();
        input.key_event(Key::W, true);
        m.evaluate(&input, &mut s);
        assert!(s.is_down(JUMP) && !s.was_pressed(JUMP));
        input.end_tick();
        input.key_event(Key::Space, false);
        m.evaluate(&input, &mut s);
        assert!(s.is_down(JUMP) && !s.was_released(JUMP), "W still holds it");
    }

    /// R1: fire held, let go and pressed again inside one tick (mashing at
    /// a low frame rate, or a frame that runs several ticks) is a release
    /// and a press, as the raw key says.
    #[test]
    fn a_release_and_press_inside_one_tick_is_both() {
        let m = map();
        let mut input = InputState::default();
        let mut s = ActionState::default();
        input.button_event(MouseButton::Left, true);
        m.evaluate(&input, &mut s);
        input.end_tick();
        input.button_event(MouseButton::Left, false);
        input.button_event(MouseButton::Left, true);
        m.evaluate(&input, &mut s);
        assert!(s.is_down(FIRE) && s.was_pressed(FIRE) && s.was_released(FIRE));
        // Up, down and up again: pressed and released, ends up.
        input.end_tick();
        input.button_event(MouseButton::Left, false);
        input.button_event(MouseButton::Left, true);
        input.button_event(MouseButton::Left, false);
        m.evaluate(&input, &mut s);
        assert!(!s.is_down(FIRE) && s.was_pressed(FIRE) && s.was_released(FIRE));
    }

    /// Tapping a second key while the first holds the action is no press.
    #[test]
    fn a_tap_on_a_second_key_while_held_is_not_a_press() {
        let m = map();
        let mut input = InputState::default();
        let mut s = ActionState::default();
        input.key_event(Key::Space, true);
        m.evaluate(&input, &mut s);
        input.end_tick();
        input.key_event(Key::W, true);
        input.key_event(Key::W, false);
        input.key_event(Key::W, true);
        input.key_event(Key::W, false);
        m.evaluate(&input, &mut s);
        assert!(s.is_down(JUMP) && !s.was_pressed(JUMP) && !s.was_released(JUMP));
    }

    /// With one key bound, the action is exactly the key: down, pressed and
    /// released agree every tick. 300 seeds × 400 ticks of 0–5 events.
    #[test]
    fn one_bound_key_agrees_with_the_raw_key() {
        let mut m = ActionMap::new();
        m.bind(JUMP, Key::Space).bind(FIRE, MouseButton::Left);
        for seed in 0..300 {
            let mut rng = Rng::new(seed);
            let mut input = InputState::default();
            let mut s = ActionState::default();
            for _ in 0..400 {
                for _ in 0..rng.below(6) {
                    if rng.chance(0.5) {
                        input.key_event(Key::Space, rng.chance(0.5));
                    } else {
                        input.button_event(MouseButton::Left, rng.chance(0.5));
                    }
                }
                m.evaluate(&input, &mut s);
                assert_eq!(s.is_down(JUMP), input.is_down(Key::Space), "seed {seed}");
                assert_eq!(s.was_pressed(JUMP), input.was_pressed(Key::Space));
                assert_eq!(s.was_released(JUMP), input.was_released(Key::Space));
                let left = MouseButton::Left;
                assert_eq!(s.is_down(FIRE), input.is_mouse_down(left), "seed {seed}");
                assert_eq!(s.was_pressed(FIRE), input.was_mouse_pressed(left));
                assert_eq!(s.was_released(FIRE), input.was_mouse_released(left));
                input.end_tick();
            }
        }
    }

    #[test]
    fn axes_add_up_and_clamp() {
        let m = map();
        let mut input = InputState::default();
        let mut s = ActionState::default();
        input.key_event(Key::D, true);
        m.evaluate(&input, &mut s);
        assert_eq!(s.axis(MOVE_X), 1.0);
        input.key_event(Key::Right, true);
        m.evaluate(&input, &mut s);
        assert_eq!(s.axis(MOVE_X), 1.0, "clamped");
        input.key_event(Key::A, true);
        m.evaluate(&input, &mut s);
        assert_eq!(s.axis(MOVE_X), 1.0, "A cancels D; Right remains");
        input.key_event(Key::Right, false);
        m.evaluate(&input, &mut s);
        assert_eq!(s.axis(MOVE_X), 0.0);
        input.key_event(Key::D, false);
        m.evaluate(&input, &mut s);
        assert_eq!(s.axis(MOVE_X), -1.0);
    }

    #[test]
    fn axis_pair_is_never_longer_than_one() {
        let m = map();
        let mut input = InputState::default();
        let mut s = ActionState::default();
        input.key_event(Key::D, true);
        input.key_event(Key::W, true);
        m.evaluate(&input, &mut s);
        let v = s.axis_pair(MOVE_X, MOVE_Y);
        assert!((v.length() - 1.0).abs() < 1e-6);
        assert!((v.x - v.y).abs() < 1e-6 && v.x > 0.7);
        input.key_event(Key::W, false);
        m.evaluate(&input, &mut s);
        assert_eq!(s.axis_pair(MOVE_X, MOVE_Y), Vec2::new(1.0, 0.0));
    }

    #[test]
    fn unbind_and_controls() {
        let mut m = map();
        assert!(
            m.controls(JUMP)
                .eq([Control::Key(Key::Space), Control::Key(Key::W)])
        );
        m.unbind(JUMP);
        assert_eq!(m.controls(JUMP).count(), 0);
        assert_eq!(m.len(), 4);
        assert_eq!(Control::from(MouseButton::Left).name(), "Left Mouse");
        m.clear();
        assert!(m.is_empty());
    }

    #[test]
    #[should_panic(expected = "at most 64 actions")]
    fn action_64_is_refused() {
        ActionMap::new().bind(Action(64), Key::A);
    }

    #[test]
    #[should_panic(expected = "at most 8 axes")]
    fn axis_8_is_refused() {
        ActionMap::new().bind_axis(Axis(8), Key::A, Key::D);
    }

    /// Random key events and ticks against a model that tracks each action's
    /// keys one by one. 200 seeds × 400 ticks.
    #[test]
    fn random_ticks_match_the_model() {
        // Action i is bound to keys 2i and 2i+1 (of the first 8 keys).
        let keys = &Key::ALL[..8];
        let mut m = ActionMap::new();
        for (i, &k) in keys.iter().enumerate() {
            m.bind(Action((i / 2) as u8), k);
        }
        for seed in 0..200 {
            let mut rng = Rng::new(seed);
            let mut input = InputState::default();
            let mut s = ActionState::default();
            let mut was_down = [false; 4];
            for _ in 0..400 {
                for _ in 0..rng.below(4) {
                    input.key_event(keys[rng.below(8) as usize], rng.chance(0.5));
                }
                m.evaluate(&input, &mut s);
                for a in 0..4 {
                    let (k0, k1) = (keys[2 * a], keys[2 * a + 1]);
                    let down = input.is_down(k0) || input.is_down(k1);
                    let any_p = input.was_pressed(k0) || input.was_pressed(k1);
                    let any_r = input.was_released(k0) || input.was_released(k1);
                    let cycled = |k| input.was_pressed(k) && input.was_released(k);
                    let held = |k| input.is_down(k) && !input.was_pressed(k);
                    let again = (cycled(k0) || cycled(k1)) && !held(k0) && !held(k1);
                    let act = Action(a as u8);
                    assert_eq!(s.is_down(act), down, "seed {seed}");
                    assert_eq!(
                        s.was_pressed(act),
                        (!was_down[a] && (down || any_p)) || again
                    );
                    assert_eq!(
                        s.was_released(act),
                        (!down && (was_down[a] || any_r)) || again
                    );
                    // A press or release is reported only if it happened.
                    if s.was_pressed(act) {
                        assert!(any_p, "seed {seed}");
                    }
                    if s.was_released(act) {
                        assert!(any_r || was_down[a], "seed {seed}");
                    }
                    was_down[a] = down;
                }
                input.end_tick();
            }
        }
    }
}
