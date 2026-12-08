//! winit's physical key codes to kiln's [`Key`]s.

use kiln_input::Key;
use winit::keyboard::KeyCode;

/// Declares [`translate`] and the [`KEYS`] table from one list.
macro_rules! keymap {
    ($($code:ident => $key:ident,)*) => {
        /// kiln's key for a physical key (its position on the keyboard,
        /// whatever the layout), if kiln has one.
        #[must_use]
        pub(crate) fn translate(code: KeyCode) -> Option<Key> {
            Some(match code {
                $(KeyCode::$code => Key::$key,)*
                _ => return None,
            })
        }

        /// Every pair, for tests.
        #[cfg(test)]
        pub(crate) const KEYS: &[(KeyCode, Key)] = &[$((KeyCode::$code, Key::$key),)*];
    };
}

keymap! {
    Escape => Escape,
    ArrowLeft => Left,
    ArrowRight => Right,
    ArrowUp => Up,
    ArrowDown => Down,
    KeyA => A,
    KeyB => B,
    KeyC => C,
    KeyD => D,
    KeyE => E,
    KeyF => F,
    KeyG => G,
    KeyH => H,
    KeyI => I,
    KeyJ => J,
    KeyK => K,
    KeyL => L,
    KeyM => M,
    KeyN => N,
    KeyO => O,
    KeyP => P,
    KeyQ => Q,
    KeyR => R,
    KeyS => S,
    KeyT => T,
    KeyU => U,
    KeyV => V,
    KeyW => W,
    KeyX => X,
    KeyY => Y,
    KeyZ => Z,
    Digit0 => Digit0,
    Digit1 => Digit1,
    Digit2 => Digit2,
    Digit3 => Digit3,
    Digit4 => Digit4,
    Digit5 => Digit5,
    Digit6 => Digit6,
    Digit7 => Digit7,
    Digit8 => Digit8,
    Digit9 => Digit9,
    F1 => F1,
    F2 => F2,
    F3 => F3,
    F4 => F4,
    F5 => F5,
    F6 => F6,
    F7 => F7,
    F8 => F8,
    F9 => F9,
    F10 => F10,
    F11 => F11,
    F12 => F12,
    Space => Space,
    Enter => Enter,
    Tab => Tab,
    Backspace => Backspace,
    Insert => Insert,
    Delete => Delete,
    Home => Home,
    End => End,
    PageUp => PageUp,
    PageDown => PageDown,
    ShiftLeft => ShiftLeft,
    ShiftRight => ShiftRight,
    ControlLeft => ControlLeft,
    ControlRight => ControlRight,
    AltLeft => AltLeft,
    AltRight => AltRight,
    SuperLeft => SuperLeft,
    SuperRight => SuperRight,
    CapsLock => CapsLock,
    Backquote => Backquote,
    Minus => Minus,
    Equal => Equal,
    BracketLeft => BracketLeft,
    BracketRight => BracketRight,
    Backslash => Backslash,
    Semicolon => Semicolon,
    Quote => Quote,
    Comma => Comma,
    Period => Period,
    Slash => Slash,
    Numpad0 => Numpad0,
    Numpad1 => Numpad1,
    Numpad2 => Numpad2,
    Numpad3 => Numpad3,
    Numpad4 => Numpad4,
    Numpad5 => Numpad5,
    Numpad6 => Numpad6,
    Numpad7 => Numpad7,
    Numpad8 => Numpad8,
    Numpad9 => Numpad9,
    NumpadAdd => NumpadAdd,
    NumpadSubtract => NumpadSubtract,
    NumpadMultiply => NumpadMultiply,
    NumpadDivide => NumpadDivide,
    NumpadDecimal => NumpadDecimal,
    NumpadEnter => NumpadEnter,
    NumLock => NumLock,
    PrintScreen => PrintScreen,
    ScrollLock => ScrollLock,
    Pause => Pause,
    ContextMenu => ContextMenu,
    IntlBackslash => IntlBackslash,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_kiln_key_has_exactly_one_physical_key() {
        for &key in Key::ALL {
            let n = KEYS.iter().filter(|&&(_, k)| k == key).count();
            assert_eq!(n, 1, "{key:?}");
        }
        for &(code, key) in KEYS {
            assert_eq!(translate(code), Some(key));
        }
    }

    #[test]
    fn some_spot_checks() {
        assert_eq!(translate(KeyCode::KeyW), Some(Key::W));
        assert_eq!(translate(KeyCode::ArrowLeft), Some(Key::Left));
        assert_eq!(translate(KeyCode::Digit7), Some(Key::Digit7));
        assert_eq!(translate(KeyCode::ShiftLeft), Some(Key::ShiftLeft));
        assert_eq!(translate(KeyCode::NumpadEnter), Some(Key::NumpadEnter));
        assert_eq!(translate(KeyCode::F24), None);
        assert_eq!(translate(KeyCode::IntlRo), None);
    }
}
