//! The keyboard: [`Key`] and [`KeySet`].

/// Declares [`Key`], its `ALL` list and its names from one table, so the
/// three can never disagree.
macro_rules! keys {
    ($($(#[$doc:meta])* $name:ident = $text:literal,)*) => {
        /// A key on the keyboard, by its **position**, not the letter printed
        /// on it: [`Key::W`] is the key where W sits on a US QWERTY keyboard,
        /// whatever the layout (on a French AZERTY keyboard it is the Z key).
        /// That is what movement keys want. kiln's own numbering, so
        /// recordings don't depend on the OS or the windowing library.
        ///
        /// The numbers are fixed, because replays record them (Phase 8): new
        /// keys go at the end. Room for 128 ([`KeySet`]).
        #[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
        #[repr(u8)]
        pub enum Key {
            $($(#[$doc])* $name,)*
        }

        impl Key {
            /// Every key, in numbering order.
            pub const ALL: &[Key] = &[$(Key::$name,)*];

            /// A short English name for menus and logs, e.g. `"W"`,
            /// `"Left Shift"`, `"Numpad 5"`.
            #[must_use]
            pub const fn name(self) -> &'static str {
                match self {
                    $(Key::$name => $text,)*
                }
            }
        }
    };
}

keys! {
    /// Esc.
    Escape = "Escape",
    /// Left arrow.
    Left = "Left",
    /// Right arrow.
    Right = "Right",
    /// Up arrow.
    Up = "Up",
    /// Down arrow.
    Down = "Down",
    /// The A key.
    A = "A",
    /// The B key.
    B = "B",
    /// The C key.
    C = "C",
    /// The D key.
    D = "D",
    /// The E key.
    E = "E",
    /// The F key.
    F = "F",
    /// The G key.
    G = "G",
    /// The H key.
    H = "H",
    /// The I key.
    I = "I",
    /// The J key.
    J = "J",
    /// The K key.
    K = "K",
    /// The L key.
    L = "L",
    /// The M key.
    M = "M",
    /// The N key.
    N = "N",
    /// The O key.
    O = "O",
    /// The P key.
    P = "P",
    /// The Q key.
    Q = "Q",
    /// The R key.
    R = "R",
    /// The S key.
    S = "S",
    /// The T key.
    T = "T",
    /// The U key.
    U = "U",
    /// The V key.
    V = "V",
    /// The W key.
    W = "W",
    /// The X key.
    X = "X",
    /// The Y key.
    Y = "Y",
    /// The Z key.
    Z = "Z",
    /// 0 on the main row (not the keypad).
    Digit0 = "0",
    /// 1 on the main row.
    Digit1 = "1",
    /// 2 on the main row.
    Digit2 = "2",
    /// 3 on the main row.
    Digit3 = "3",
    /// 4 on the main row.
    Digit4 = "4",
    /// 5 on the main row.
    Digit5 = "5",
    /// 6 on the main row.
    Digit6 = "6",
    /// 7 on the main row.
    Digit7 = "7",
    /// 8 on the main row.
    Digit8 = "8",
    /// 9 on the main row.
    Digit9 = "9",
    /// F1.
    F1 = "F1",
    /// F2.
    F2 = "F2",
    /// F3.
    F3 = "F3",
    /// F4.
    F4 = "F4",
    /// F5.
    F5 = "F5",
    /// F6.
    F6 = "F6",
    /// F7.
    F7 = "F7",
    /// F8.
    F8 = "F8",
    /// F9.
    F9 = "F9",
    /// F10.
    F10 = "F10",
    /// F11.
    F11 = "F11",
    /// F12.
    F12 = "F12",
    /// The space bar.
    Space = "Space",
    /// Enter (Return) on the main block.
    Enter = "Enter",
    /// Tab.
    Tab = "Tab",
    /// Backspace.
    Backspace = "Backspace",
    /// Insert.
    Insert = "Insert",
    /// Delete.
    Delete = "Delete",
    /// Home.
    Home = "Home",
    /// End.
    End = "End",
    /// Page Up.
    PageUp = "Page Up",
    /// Page Down.
    PageDown = "Page Down",
    /// The left Shift.
    ShiftLeft = "Left Shift",
    /// The right Shift.
    ShiftRight = "Right Shift",
    /// The left Ctrl.
    ControlLeft = "Left Ctrl",
    /// The right Ctrl.
    ControlRight = "Right Ctrl",
    /// The left Alt (Option on a Mac).
    AltLeft = "Left Alt",
    /// The right Alt (AltGr on many layouts).
    AltRight = "Right Alt",
    /// The left Windows / Command / Super key.
    SuperLeft = "Left Super",
    /// The right Windows / Command / Super key.
    SuperRight = "Right Super",
    /// Caps Lock.
    CapsLock = "Caps Lock",
    /// `` ` `` and `~`, left of 1 (the "console key").
    Backquote = "`",
    /// `-` and `_`.
    Minus = "-",
    /// `=` and `+`.
    Equal = "=",
    /// `[` and `{`.
    BracketLeft = "[",
    /// `]` and `}`.
    BracketRight = "]",
    /// `\` and `|` (above Enter on US keyboards).
    Backslash = "\\",
    /// `;` and `:`.
    Semicolon = ";",
    /// `'` and `"`.
    Quote = "'",
    /// `,` and `<`.
    Comma = ",",
    /// `.` and `>`.
    Period = ".",
    /// `/` and `?`.
    Slash = "/",
    /// 0 on the keypad.
    Numpad0 = "Numpad 0",
    /// 1 on the keypad.
    Numpad1 = "Numpad 1",
    /// 2 on the keypad.
    Numpad2 = "Numpad 2",
    /// 3 on the keypad.
    Numpad3 = "Numpad 3",
    /// 4 on the keypad.
    Numpad4 = "Numpad 4",
    /// 5 on the keypad.
    Numpad5 = "Numpad 5",
    /// 6 on the keypad.
    Numpad6 = "Numpad 6",
    /// 7 on the keypad.
    Numpad7 = "Numpad 7",
    /// 8 on the keypad.
    Numpad8 = "Numpad 8",
    /// 9 on the keypad.
    Numpad9 = "Numpad 9",
    /// `+` on the keypad.
    NumpadAdd = "Numpad +",
    /// `-` on the keypad.
    NumpadSubtract = "Numpad -",
    /// `*` on the keypad.
    NumpadMultiply = "Numpad *",
    /// `/` on the keypad.
    NumpadDivide = "Numpad /",
    /// `.` (or `,`) on the keypad.
    NumpadDecimal = "Numpad .",
    /// Enter on the keypad.
    NumpadEnter = "Numpad Enter",
    /// Num Lock.
    NumLock = "Num Lock",
    /// Print Screen.
    PrintScreen = "Print Screen",
    /// Scroll Lock.
    ScrollLock = "Scroll Lock",
    /// Pause / Break.
    Pause = "Pause",
    /// The context-menu key, right of the right Super key.
    ContextMenu = "Menu",
    /// The extra key left of Z on European (ISO) keyboards: `<` and `>` on
    /// German ones, `\` and `|` on UK ones.
    IntlBackslash = "Intl \\",
}

const _: () = assert!(Key::ALL.len() <= 128, "KeySet holds 128 keys");

/// A set of keys: one bit per [`Key`]. Room for 128 keys in 16 bytes, so
/// it is copied, compared and cleared in a couple of instructions.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct KeySet([u64; 2]);

const _: () = assert!(size_of::<KeySet>() == 16);

/// The bits that name a key.
const VALID: [u64; 2] = {
    let n = Key::ALL.len();
    if n >= 64 {
        [
            u64::MAX,
            if n == 128 {
                u64::MAX
            } else {
                (1 << (n - 64)) - 1
            },
        ]
    } else {
        [(1 << n) - 1, 0]
    }
};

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

    /// The keys in either set.
    #[inline]
    #[must_use]
    pub fn union(self, o: KeySet) -> KeySet {
        KeySet([self.0[0] | o.0[0], self.0[1] | o.0[1]])
    }

    /// The set as two 64-bit words: bit `k` is key number `k`. For
    /// recordings (Phase 8, D58).
    #[inline]
    #[must_use]
    pub const fn to_bits(self) -> [u64; 2] {
        self.0
    }

    /// The set from [`to_bits`](KeySet::to_bits)'s words. Bits that name
    /// no key are dropped.
    #[inline]
    #[must_use]
    pub const fn from_bits(bits: [u64; 2]) -> KeySet {
        KeySet([bits[0] & VALID[0], bits[1] & VALID[1]])
    }

    /// The keys in the set, in numbering order.
    pub fn iter(self) -> impl Iterator<Item = Key> {
        Key::ALL.iter().copied().filter(move |&k| self.contains(k))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_numbers_are_in_order() {
        for (i, k) in Key::ALL.iter().enumerate() {
            assert_eq!(*k as usize, i);
        }
    }

    /// The first five numbers predate the full keyboard; keep them.
    #[test]
    fn the_first_keys_keep_their_numbers() {
        assert_eq!(Key::Escape as u8, 0);
        assert_eq!(Key::Down as u8, 4);
        assert_eq!(Key::A as u8, 5);
    }

    #[test]
    fn every_key_has_a_distinct_name() {
        for (i, a) in Key::ALL.iter().enumerate() {
            assert!(!a.name().is_empty());
            for b in &Key::ALL[i + 1..] {
                assert_ne!(a.name(), b.name(), "{a:?} and {b:?}");
            }
        }
    }

    #[test]
    fn a_set_can_hold_every_key() {
        let mut s = KeySet::EMPTY;
        for &k in Key::ALL {
            s.insert(k);
        }
        assert_eq!(s.len() as usize, Key::ALL.len());
        assert!(s.iter().eq(Key::ALL.iter().copied()));
        for &k in Key::ALL {
            s.remove(k);
        }
        assert!(s.is_empty());
    }

    #[test]
    fn bits_round_trip_and_drop_unknown_keys() {
        let mut s = KeySet::EMPTY;
        s.insert(Key::A);
        s.insert(Key::IntlBackslash);
        assert_eq!(KeySet::from_bits(s.to_bits()), s);
        assert_eq!(
            KeySet::from_bits([u64::MAX; 2]).len() as usize,
            Key::ALL.len()
        );
    }

    #[test]
    fn union_combines_sets() {
        let mut a = KeySet::EMPTY;
        a.insert(Key::A);
        let mut b = KeySet::EMPTY;
        b.insert(Key::IntlBackslash);
        let u = a.union(b);
        assert!(u.contains(Key::A) && u.contains(Key::IntlBackslash));
        assert_eq!(u.len(), 2);
    }
}
