//! A tick's input, recorded as the fields that changed (D58).

use kiln_input::{ButtonSet, InputState, KeySet};
use kiln_math::Vec2;

/// The window as one tick saw it: what the runtime's `WindowState` holds,
/// kept here so this crate needn't know about windows.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct TickWindow {
    /// Inner size in physical pixels.
    pub size: (u32, u32),
    /// The DPI scale.
    pub scale_factor: f32,
    /// The window has keyboard focus.
    pub focused: bool,
    /// The window is minimized.
    pub minimized: bool,
    /// The mouse is captured.
    pub mouse_captured: bool,
}

impl TickWindow {
    /// The three flags as bits 0, 1 and 2.
    fn flags(self) -> u8 {
        u8::from(self.focused) | u8::from(self.minimized) << 1 | u8::from(self.mouse_captured) << 2
    }

    /// Exactly equal, floats by their bits.
    fn same(&self, o: &TickWindow) -> bool {
        self.size == o.size
            && self.scale_factor.to_bits() == o.scale_factor.to_bits()
            && self.flags() == o.flags()
    }
}

/// Everything one tick reads that can differ between runs: its input and
/// its window (D58). Its actions are worked out again from the input.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct TickInput {
    /// The keyboard and mouse as the tick saw them.
    pub input: InputState,
    /// The window as the tick saw it.
    pub window: TickWindow,
}

/// The most bytes one tick's record takes.
pub(crate) const MAX_TICK_BYTES: usize = 1 + 3 * 16 + 3 + 9 + 8 + 8 + 13;

// The mask byte's bits: which fields follow.
const DOWN: u8 = 1;
const PRESSED: u8 = 1 << 1;
const RELEASED: u8 = 1 << 2;
const BUTTONS: u8 = 1 << 3;
const CURSOR: u8 = 1 << 4;
const MOTION: u8 = 1 << 5;
const WHEEL: u8 = 1 << 6;
const WINDOW: u8 = 1 << 7;

fn bits2(v: Vec2) -> (u32, u32) {
    (v.x.to_bits(), v.y.to_bits())
}

fn buttons(s: &InputState) -> [u8; 3] {
    [
        s.mouse_down.to_bits(),
        s.mouse_pressed.to_bits(),
        s.mouse_released.to_bits(),
    ]
}

fn put_keys(out: &mut Vec<u8>, k: KeySet) {
    let [a, b] = k.to_bits();
    out.extend_from_slice(&a.to_le_bytes());
    out.extend_from_slice(&b.to_le_bytes());
}

fn put_vec2(out: &mut Vec<u8>, v: Vec2) {
    out.extend_from_slice(&v.x.to_le_bytes());
    out.extend_from_slice(&v.y.to_le_bytes());
}

/// Appends `tick` to `out`, given the tick before it: a mask byte, then
/// each field that changed (held keys and buttons, cursor, window) or is
/// non-zero (presses, releases, motion, wheel), whole. Floats are compared
/// and written by their bits, so reading back gives exactly `tick`.
/// Appends at most [`MAX_TICK_BYTES`].
pub(crate) fn encode(out: &mut Vec<u8>, prev: &TickInput, tick: &TickInput) {
    let (p, s) = (&prev.input, &tick.input);
    let at = out.len();
    out.push(0);
    let mut mask = 0;
    if s.down != p.down {
        mask |= DOWN;
        put_keys(out, s.down);
    }
    if !s.pressed.is_empty() {
        mask |= PRESSED;
        put_keys(out, s.pressed);
    }
    if !s.released.is_empty() {
        mask |= RELEASED;
        put_keys(out, s.released);
    }
    if buttons(s) != buttons(p) {
        mask |= BUTTONS;
        out.extend_from_slice(&buttons(s));
    }
    if s.cursor.map(bits2) != p.cursor.map(bits2) {
        mask |= CURSOR;
        match s.cursor {
            Some(c) => {
                out.push(1);
                put_vec2(out, c);
            }
            None => out.push(0),
        }
    }
    if bits2(s.motion) != (0, 0) {
        mask |= MOTION;
        put_vec2(out, s.motion);
    }
    if bits2(s.wheel) != (0, 0) {
        mask |= WHEEL;
        put_vec2(out, s.wheel);
    }
    let w = &tick.window;
    if !w.same(&prev.window) {
        mask |= WINDOW;
        out.extend_from_slice(&w.size.0.to_le_bytes());
        out.extend_from_slice(&w.size.1.to_le_bytes());
        out.extend_from_slice(&w.scale_factor.to_le_bytes());
        out.push(w.flags());
    }
    out[at] = mask;
}

/// Reads bytes from the front of a slice.
struct Bytes<'a>(&'a [u8]);

impl Bytes<'_> {
    fn take<const N: usize>(&mut self) -> Option<[u8; N]> {
        let (head, rest) = self.0.split_first_chunk::<N>()?;
        self.0 = rest;
        Some(*head)
    }
    fn u8(&mut self) -> Option<u8> {
        self.take::<1>().map(|[b]| b)
    }
    fn u32(&mut self) -> Option<u32> {
        self.take().map(u32::from_le_bytes)
    }
    fn f32(&mut self) -> Option<f32> {
        self.take().map(f32::from_le_bytes)
    }
    fn keys(&mut self) -> Option<KeySet> {
        let a = u64::from_le_bytes(self.take()?);
        let b = u64::from_le_bytes(self.take()?);
        Some(KeySet::from_bits([a, b]))
    }
    fn vec2(&mut self) -> Option<Vec2> {
        Some(Vec2::new(self.f32()?, self.f32()?))
    }
}

/// Reads one tick written by [`encode`] from the front of `bytes`, given
/// the tick before it. Returns the tick and the bytes it took, or `None`
/// if the record is cut off.
pub(crate) fn decode(bytes: &[u8], prev: &TickInput) -> Option<(TickInput, usize)> {
    let mut b = Bytes(bytes);
    let mask = b.u8()?;
    let p = &prev.input;
    let mut s = InputState {
        down: p.down,
        mouse_down: p.mouse_down,
        mouse_pressed: p.mouse_pressed,
        mouse_released: p.mouse_released,
        cursor: p.cursor,
        ..InputState::default()
    };
    if mask & DOWN != 0 {
        s.down = b.keys()?;
    }
    if mask & PRESSED != 0 {
        s.pressed = b.keys()?;
    }
    if mask & RELEASED != 0 {
        s.released = b.keys()?;
    }
    if mask & BUTTONS != 0 {
        let [d, pr, r] = b.take::<3>()?;
        s.mouse_down = ButtonSet::from_bits(d);
        s.mouse_pressed = ButtonSet::from_bits(pr);
        s.mouse_released = ButtonSet::from_bits(r);
    }
    if mask & CURSOR != 0 {
        s.cursor = match b.u8()? {
            0 => None,
            _ => Some(b.vec2()?),
        };
    }
    if mask & MOTION != 0 {
        s.motion = b.vec2()?;
    }
    if mask & WHEEL != 0 {
        s.wheel = b.vec2()?;
    }
    let mut window = prev.window;
    if mask & WINDOW != 0 {
        window.size = (b.u32()?, b.u32()?);
        window.scale_factor = b.f32()?;
        let f = b.u8()?;
        window.focused = f & 1 != 0;
        window.minimized = f & 2 != 0;
        window.mouse_captured = f & 4 != 0;
    }
    let used = bytes.len() - b.0.len();
    Some((TickInput { input: s, window }, used))
}

#[cfg(test)]
mod tests {
    use super::*;
    use kiln_input::{Key, MouseButton};
    use kiln_math::Rng;

    /// Floats with awkward bits now and then: -0.0, NaN, denormals.
    fn float(rng: &mut Rng) -> f32 {
        match rng.below(10) {
            0 => -0.0,
            1 => f32::from_bits(rng.next_u32()),
            2 => 0.0,
            _ => rng.range_f32(-500.0, 500.0),
        }
    }

    fn random_tick(rng: &mut Rng, s: &mut InputState, w: &mut TickWindow) -> TickInput {
        s.end_tick();
        for _ in 0..rng.below(4) {
            let k = Key::ALL[rng.below(Key::ALL.len() as u32) as usize];
            s.key_event(k, rng.chance(0.5));
        }
        if rng.chance(0.3) {
            s.button_event(MouseButton::ALL[rng.below(5) as usize], rng.chance(0.5));
        }
        match rng.below(6) {
            0 => s.cursor_left(),
            1 | 2 => s.cursor_moved(Vec2::new(float(rng), float(rng)), rng.chance(0.5)),
            _ => {}
        }
        if rng.chance(0.5) {
            s.add_motion(Vec2::new(float(rng), float(rng)));
        }
        if rng.chance(0.1) {
            s.add_wheel(Vec2::new(0.0, float(rng)));
        }
        if rng.chance(0.05) {
            *w = TickWindow {
                size: (rng.below(4000), rng.below(3000)),
                scale_factor: float(rng),
                focused: rng.chance(0.5),
                minimized: rng.chance(0.5),
                mouse_captured: rng.chance(0.5),
            };
        }
        TickInput {
            input: *s,
            window: *w,
        }
    }

    /// Exactly equal, floats by their bits (`PartialEq` calls NaN unequal
    /// and -0.0 equal to 0.0).
    fn same(a: &TickInput, b: &TickInput) -> bool {
        let (x, y) = (&a.input, &b.input);
        x.down == y.down
            && x.pressed == y.pressed
            && x.released == y.released
            && buttons(x) == buttons(y)
            && x.cursor.map(bits2) == y.cursor.map(bits2)
            && bits2(x.motion) == bits2(y.motion)
            && bits2(x.wheel) == bits2(y.wheel)
            && a.window.same(&b.window)
    }

    /// Random ticks round-trip bit for bit, never exceed the size bound,
    /// and a cut-off record reads as `None`. 200 seeds × 300 ticks.
    #[test]
    fn random_ticks_round_trip_exactly() {
        for seed in 0..200 {
            let mut rng = Rng::new(seed);
            let (mut s, mut w) = (InputState::default(), TickWindow::default());
            let ticks: Vec<TickInput> = (0..300)
                .map(|_| random_tick(&mut rng, &mut s, &mut w))
                .collect();
            let mut bytes = Vec::new();
            let mut prev = TickInput::default();
            for t in &ticks {
                let before = bytes.len();
                encode(&mut bytes, &prev, t);
                assert!(bytes.len() - before <= MAX_TICK_BYTES);
                prev = *t;
            }
            let mut prev = TickInput::default();
            let mut at = 0;
            for (i, t) in ticks.iter().enumerate() {
                let (got, used) = decode(&bytes[at..], &prev).expect("decodes");
                assert!(same(&got, t), "seed {seed} tick {i}: {got:?} != {t:?}");
                if used > 1 {
                    assert!(decode(&bytes[at..at + used - 1], &prev).is_none());
                }
                at += used;
                prev = got;
            }
            assert_eq!(at, bytes.len());
        }
    }

    #[test]
    fn an_idle_tick_is_one_byte() {
        let mut bytes = Vec::new();
        let t = TickInput::default();
        encode(&mut bytes, &t, &t);
        assert_eq!(bytes, [0]);
    }

    #[test]
    fn the_largest_tick_fits_the_bound() {
        let mut s = InputState::default();
        for &k in Key::ALL {
            s.key_event(k, true);
            s.key_event(k, false);
            s.key_event(k, true);
        }
        s.button_event(MouseButton::Left, true);
        s.cursor_moved(Vec2::new(1.0, 2.0), false);
        s.add_motion(Vec2::ONE);
        s.add_wheel(Vec2::ONE);
        let t = TickInput {
            input: s,
            window: TickWindow {
                size: (1, 1),
                ..TickWindow::default()
            },
        };
        let mut bytes = Vec::new();
        encode(&mut bytes, &TickInput::default(), &t);
        assert_eq!(bytes.len(), MAX_TICK_BYTES);
    }
}
