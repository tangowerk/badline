//! PC keyboard → C64 keyboard matrix, in three modes (see [`KeyboardMode`]):
//!
//! - *symbolic*: the character the host layout produces is typed – `"` on a German
//!   keyboard (Shift+2) and on a US one (Shift+') both give C64 SHIFT+2; the C64 SHIFT
//!   is set or cleared as the character needs. Letters, digits with Shift/C=/CTRL and
//!   all non-character keys (RETURN, cursor, F-keys, specials) pass the PC's own
//!   modifiers through.
//! - *positional*: PC keys by physical position (winit `KeyCode`, US names) → the C64
//!   key in the same place; keys the PC lacks sit on fixed special keys.
//! - *Keyrah*: an original C64 keyboard on a Keyrah V2 in its emulator switch position
//!   (layout from the icomp.de wiki, US jumper): positional with £ = Insert,
//!   ↑ = Delete, C= = Ctrl, and the Keyrah's joystick ports on the numpad.
//!
//! Every pressed PC key remembers what it pressed on the C64 side, so releasing it
//! releases exactly that, even if Shift changed in between.

use badline_core::c64::input::{
    JOY_DOWN, JOY_FIRE, JOY_LEFT, JOY_RIGHT, JOY_UP, Key, LSHIFT, RSHIFT, key_by_name,
    keys_for_char,
};
use egui_winit::winit::keyboard::KeyCode;

pub use super::config::KeyboardMode;

/// What a PC key does on the C64 side.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mapped {
    /// One or two matrix keys (the second one is a SHIFT for cursor left/up, F2…).
    Keys(Key, Option<Key>),
    /// RESTORE (pulls NMI, not part of the matrix).
    Restore,
}

fn key(name: &str) -> Key {
    key_by_name(name).unwrap_or_else(|| panic!("unknown C64 key {name}"))
}

/// Positional map. `None` = the key does nothing on the C64.
pub fn positional(code: KeyCode) -> Option<Mapped> {
    use KeyCode::*;
    let one = |n: &str| Some(Mapped::Keys(key(n), None));
    let shifted = |n: &str| Some(Mapped::Keys(key(n), Some(RSHIFT)));
    match code {
        // Row 1: ← 1 … 0 + − £ CLR/HOME INST/DEL
        Backquote => one("LEFT_ARROW"),
        Digit1 => one("1"),
        Digit2 => one("2"),
        Digit3 => one("3"),
        Digit4 => one("4"),
        Digit5 => one("5"),
        Digit6 => one("6"),
        Digit7 => one("7"),
        Digit8 => one("8"),
        Digit9 => one("9"),
        Digit0 => one("0"),
        Minus => one("+"),
        Equal => one("-"),
        Insert => one("POUND"),
        Home => one("HOME"),
        Backspace | Delete => one("DEL"),
        // Row 2: CTRL Q … P @ * ↑ RESTORE
        Tab => one("CTRL"),
        KeyQ => one("Q"),
        KeyW => one("W"),
        KeyE => one("E"),
        KeyR => one("R"),
        KeyT => one("T"),
        KeyY => one("Y"),
        KeyU => one("U"),
        KeyI => one("I"),
        KeyO => one("O"),
        KeyP => one("P"),
        BracketLeft => one("@"),
        BracketRight => one("*"),
        End => one("UP_ARROW"),
        PageUp => Some(Mapped::Restore),
        // Row 3: RUN/STOP A … L : ; = RETURN
        Escape => one("RUNSTOP"),
        KeyA => one("A"),
        KeyS => one("S"),
        KeyD => one("D"),
        KeyF => one("F"),
        KeyG => one("G"),
        KeyH => one("H"),
        KeyJ => one("J"),
        KeyK => one("K"),
        KeyL => one("L"),
        Semicolon => one(":"),
        Quote => one(";"),
        // ISO keyboards: the key left of RETURN; ANSI: above RETURN.
        Backslash => one("="),
        Enter | NumpadEnter => one("RETURN"),
        // Row 4: C= SHIFT Z … / SHIFT CRSR
        ControlLeft => one("CBM"),
        ShiftLeft => Some(Mapped::Keys(LSHIFT, None)),
        KeyZ => one("Z"),
        KeyX => one("X"),
        KeyC => one("C"),
        KeyV => one("V"),
        KeyB => one("B"),
        KeyN => one("N"),
        KeyM => one("M"),
        Comma => one(","),
        Period => one("."),
        Slash => one("/"),
        ShiftRight => Some(Mapped::Keys(RSHIFT, None)),
        Space => one("SPACE"),
        ArrowRight => one("CRSR_RIGHT"),
        ArrowLeft => shifted("CRSR_RIGHT"),
        ArrowDown => one("CRSR_DOWN"),
        ArrowUp => shifted("CRSR_DOWN"),
        F1 => one("F1"),
        F2 => shifted("F1"),
        F3 => one("F3"),
        F4 => shifted("F3"),
        F5 => one("F5"),
        F6 => shifted("F5"),
        F7 => one("F7"),
        F8 => shifted("F7"),
        _ => None,
    }
}

/// Keyrah V2, emulator position (US jumper): positional except £ = Insert,
/// ↑ = Delete, C= = Ctrl (either), INST/DEL = Backspace only. Cursor and F-keys arrive
/// unshifted (the keyboard's own SHIFT is a real Shift key).
pub fn keyrah(code: KeyCode) -> Option<Mapped> {
    use KeyCode::*;
    let one = |n: &str| Some(Mapped::Keys(key(n), None));
    match code {
        Insert => one("POUND"),
        Delete => one("UP_ARROW"),
        ControlLeft | ControlRight => one("CBM"),
        End => None,
        _ => positional(code),
    }
}

/// Symbolic mode: what a key with layout character `ch` (winit `logical_key`, Shift
/// and AltGr applied, Ctrl not) presses. `Some(shift)` forces the C64 SHIFT state.
pub fn symbolic(code: KeyCode, ch: Option<char>) -> Option<Press> {
    use KeyCode::*;
    // Keys without a character, and the C64 specials, work as in positional mode.
    let special = matches!(
        code,
        Escape
            | Tab
            | ControlLeft
            | ShiftLeft
            | ShiftRight
            | Home
            | End
            | PageUp
            | Backspace
            | Delete
            | Enter
            | NumpadEnter
            | Space
            | ArrowLeft
            | ArrowRight
            | ArrowUp
            | ArrowDown
            | F1
            | F2
            | F3
            | F4
            | F5
            | F6
            | F7
            | F8
    );
    if special {
        return positional(code).map(Press::from);
    }
    if code == Insert {
        // INST = SHIFT+INST/DEL.
        return Some(Press::keys(key("DEL"), Some(RSHIFT)));
    }
    let ch = ch?;
    if ch.is_ascii_alphabetic() || ch.is_ascii_digit() {
        // Letters (either case) and digits: the PC's Shift/C=/CTRL pass through
        // (SHIFT+letter = graphics, C=+digit = colour).
        let k = key_by_name(&ch.to_ascii_uppercase().to_string())?;
        return Some(Press::keys(k, None));
    }
    let keys = match ch {
        '_' => vec![key("LEFT_ARROW")],
        '\\' => vec![key("POUND")],
        '\u{03C0}' => vec![LSHIFT, key("UP_ARROW")], // π
        c => keys_for_char(c)?,
    };
    let shift = keys.contains(&LSHIFT);
    let k = *keys.iter().find(|&&k| k != LSHIFT)?;
    Some(Press {
        keys: [Some(k), None],
        shift: Some(shift),
        restore: false,
    })
}

/// What one PC key press does on the C64 side.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Press {
    pub keys: [Option<Key>; 2],
    /// Forced C64 SHIFT state while held (symbolic characters), else pass-through.
    pub shift: Option<bool>,
    pub restore: bool,
}

impl Press {
    fn keys(a: Key, b: Option<Key>) -> Press {
        Press {
            keys: [Some(a), b],
            ..Press::default()
        }
    }
}

impl From<Mapped> for Press {
    fn from(m: Mapped) -> Press {
        match m {
            Mapped::Keys(a, b) => Press::keys(a, b),
            Mapped::Restore => Press {
                restore: true,
                ..Press::default()
            },
        }
    }
}

/// Numpad joystick (8/2/4/6 + diagonals 7/9/1/3, fire 5/0/right Ctrl).
fn numpad_joy(code: KeyCode) -> u8 {
    use KeyCode::*;
    match code {
        Numpad8 => JOY_UP,
        Numpad2 => JOY_DOWN,
        Numpad4 => JOY_LEFT,
        Numpad6 => JOY_RIGHT,
        Numpad7 => JOY_UP | JOY_LEFT,
        Numpad9 => JOY_UP | JOY_RIGHT,
        Numpad1 => JOY_DOWN | JOY_LEFT,
        Numpad3 => JOY_DOWN | JOY_RIGHT,
        Numpad5 | Numpad0 | ControlRight => JOY_FIRE,
        _ => 0,
    }
}

/// Keyrah joystick ports in emulator mode: `(port, bits)`. Port 1 = numpad
/// 9/3/7/1 + 0 fire, port 2 = 8/2/4/6 + 5 fire.
fn keyrah_joy(code: KeyCode) -> Option<(usize, u8)> {
    use KeyCode::*;
    Some(match code {
        Numpad9 => (0, JOY_UP),
        Numpad3 => (0, JOY_DOWN),
        Numpad7 => (0, JOY_LEFT),
        Numpad1 => (0, JOY_RIGHT),
        Numpad0 => (0, JOY_FIRE),
        Numpad8 => (1, JOY_UP),
        Numpad2 => (1, JOY_DOWN),
        Numpad4 => (1, JOY_LEFT),
        Numpad6 => (1, JOY_RIGHT),
        Numpad5 => (1, JOY_FIRE),
        _ => return None,
    })
}

/// C64-side state of the keyboard: matrix (`[col]` = row bits), RESTORE, and the
/// joystick bits it drives in ports 1 and 2.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct KeyState {
    pub matrix: [u8; 8],
    pub restore: bool,
    pub joy: [u8; 2],
}

#[derive(Clone, Copy, Debug)]
enum Held {
    Press(Press),
    /// Joystick bits in port index 0/1.
    Joy(usize, u8),
}

/// Held PC keys and what each one pressed.
#[derive(Debug, Default)]
pub struct Keyboard {
    pub mode: KeyboardMode,
    /// Numpad as joystick (symbolic/positional modes).
    pub numpad_joy: bool,
    /// Port index (0 = port 1) the numpad joystick drives.
    pub numpad_port: usize,
    held: Vec<(KeyCode, Held)>,
}

impl Keyboard {
    /// A key went down; `ch` = its layout character (symbolic mode). Returns whether
    /// the key does anything.
    pub fn press(&mut self, code: KeyCode, ch: Option<char>) -> bool {
        self.held.retain(|(c, _)| *c != code);
        let held = if self.mode == KeyboardMode::Keyrah {
            match keyrah_joy(code) {
                Some((port, bits)) => Some(Held::Joy(port, bits)),
                None => keyrah(code).map(|m| Held::Press(m.into())),
            }
        } else if self.numpad_joy && numpad_joy(code) != 0 {
            Some(Held::Joy(self.numpad_port, numpad_joy(code)))
        } else if self.mode == KeyboardMode::Symbolic {
            symbolic(code, ch).map(Held::Press)
        } else {
            positional(code).map(|m| Held::Press(m.into()))
        };
        match held {
            Some(h) => {
                self.held.push((code, h));
                true
            }
            None => false,
        }
    }

    /// A key went up. Returns whether it was holding anything.
    pub fn release(&mut self, code: KeyCode) -> bool {
        let n = self.held.len();
        self.held.retain(|(c, _)| *c != code);
        self.held.len() != n
    }

    pub fn clear(&mut self) {
        self.held.clear();
    }

    pub fn state(&self) -> KeyState {
        let mut s = KeyState::default();
        let mut forced = None;
        for (_, h) in &self.held {
            match *h {
                Held::Press(p) => {
                    for k in p.keys.into_iter().flatten() {
                        s.matrix[k.col as usize] |= 1 << k.row;
                    }
                    s.restore |= p.restore;
                    // The most recent character key decides the SHIFT state.
                    if p.shift.is_some() {
                        forced = p.shift;
                    }
                }
                Held::Joy(port, bits) => s.joy[port] |= bits,
            }
        }
        if let Some(shift) = forced {
            for k in [LSHIFT, RSHIFT] {
                s.matrix[k.col as usize] &= !(1 << k.row);
            }
            if shift {
                s.matrix[LSHIFT.col as usize] |= 1 << LSHIFT.row;
            }
        }
        s
    }
}

/// C64 input state for a set of held PC keys: matrix (`[col]` = row bits) + RESTORE.
pub fn matrix_for(held: impl IntoIterator<Item = KeyCode>) -> ([u8; 8], bool) {
    let mut matrix = [0u8; 8];
    let mut restore = false;
    let mut press = |k: Key| matrix[k.col as usize] |= 1 << k.row;
    for code in held {
        match positional(code) {
            Some(Mapped::Keys(a, b)) => {
                press(a);
                if let Some(b) = b {
                    press(b);
                }
            }
            Some(Mapped::Restore) => restore = true,
            None => {}
        }
    }
    (matrix, restore)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pressed(m: &[u8; 8], name: &str) -> bool {
        let k = key(name);
        m[k.col as usize] & (1 << k.row) != 0
    }

    #[test]
    fn every_c64_key_is_reachable() {
        // All 64 matrix positions + RESTORE except SHIFT LOCK (a latching LSHIFT).
        let all: Vec<KeyCode> = (0..=255u8).filter_map(code_from_index).collect();
        let mut seen = [0u8; 8];
        for code in &all {
            let (m, _) = matrix_for([*code]);
            for (s, b) in seen.iter_mut().zip(m) {
                *s |= b;
            }
        }
        assert_eq!(seen, [0xFF; 8], "unreachable matrix positions");
        assert!(all.iter().any(|c| positional(*c) == Some(Mapped::Restore)));
    }

    #[test]
    fn cursor_left_and_up_add_shift() {
        let (m, _) = matrix_for([KeyCode::ArrowLeft]);
        assert!(pressed(&m, "CRSR_RIGHT") && pressed(&m, "RSHIFT"));
        let (m, _) = matrix_for([KeyCode::ArrowUp]);
        assert!(pressed(&m, "CRSR_DOWN") && pressed(&m, "RSHIFT"));
        // F2 = SHIFT + F1.
        let (m, _) = matrix_for([KeyCode::F2]);
        assert!(pressed(&m, "F1") && pressed(&m, "RSHIFT"));
    }

    #[test]
    fn releasing_one_of_two_keys_keeps_the_other() {
        // Shift synthesized by ArrowUp must not stay down after ArrowUp is released
        // while the real left shift is held – the matrix is recomputed from held keys.
        let (m, _) = matrix_for([KeyCode::ShiftLeft]);
        assert!(pressed(&m, "LSHIFT") && !pressed(&m, "RSHIFT"));
        let (m, _) = matrix_for([KeyCode::ShiftLeft, KeyCode::ArrowUp]);
        assert!(pressed(&m, "LSHIFT") && pressed(&m, "RSHIFT"));
    }

    #[test]
    fn positions_follow_the_c64_layout() {
        for (code, name) in [
            (KeyCode::Minus, "+"),
            (KeyCode::Equal, "-"),
            (KeyCode::BracketLeft, "@"),
            (KeyCode::BracketRight, "*"),
            (KeyCode::Semicolon, ":"),
            (KeyCode::Quote, ";"),
            (KeyCode::Backslash, "="),
            (KeyCode::Escape, "RUNSTOP"),
            (KeyCode::Tab, "CTRL"),
            (KeyCode::ControlLeft, "CBM"),
            (KeyCode::KeyZ, "Z"),
        ] {
            let (m, r) = matrix_for([code]);
            assert!(pressed(&m, name) && !r, "{code:?} → {name}");
            assert_eq!(m.iter().map(|b| b.count_ones()).sum::<u32>(), 1);
        }
        assert_eq!(matrix_for([KeyCode::PageUp]), ([0; 8], true));
    }

    fn kb(mode: KeyboardMode) -> Keyboard {
        Keyboard {
            mode,
            ..Keyboard::default()
        }
    }

    fn only(s: &KeyState, names: &[&str]) {
        let mut want = [0u8; 8];
        for n in names {
            let k = key(n);
            want[k.col as usize] |= 1 << k.row;
        }
        assert_eq!(s.matrix, want, "want {names:?}");
    }

    #[test]
    fn symbolic_follows_the_layout_character() {
        let mut k = kb(KeyboardMode::Symbolic);
        // German Shift+2 = '"' → C64 SHIFT+2; the PC shift stays held meanwhile.
        k.press(KeyCode::ShiftLeft, None);
        k.press(KeyCode::Digit2, Some('"'));
        only(&k.state(), &["LSHIFT", "2"]);
        k.release(KeyCode::Digit2);
        // German Shift+7 = '/' → unshifted C64 '/' although Shift is held.
        k.press(KeyCode::Digit7, Some('/'));
        only(&k.state(), &["/"]);
        k.release(KeyCode::Digit7);
        // German Shift+0 = '=' → C64 '='.
        k.press(KeyCode::Digit0, Some('='));
        only(&k.state(), &["="]);
        k.release(KeyCode::Digit0);
        only(&k.state(), &["LSHIFT"]);
        k.release(KeyCode::ShiftLeft);
        // US ':' is Shift+; → C64 ':' without SHIFT; '*' (Shift+8) → '*'.
        k.press(KeyCode::Semicolon, Some(':'));
        only(&k.state(), &[":"]);
        k.clear();
        k.press(KeyCode::Digit8, Some('*'));
        only(&k.state(), &["*"]);
        k.clear();
        // AltGr+Q on German layouts = '@'; '[' → SHIFT+:, '_' → ←, '\\' → £.
        for (ch, keys) in [
            ('@', &["@"][..]),
            ('[', &["LSHIFT", ":"]),
            ('_', &["LEFT_ARROW"]),
            ('\\', &["POUND"]),
            ('^', &["UP_ARROW"]),
        ] {
            k.press(KeyCode::KeyQ, Some(ch));
            only(&k.state(), keys);
            k.release(KeyCode::KeyQ);
        }
        // Characters the C64 lacks do nothing.
        assert!(!k.press(KeyCode::BracketRight, Some('}')));
    }

    #[test]
    fn symbolic_letters_and_specials_pass_shift_through() {
        let mut k = kb(KeyboardMode::Symbolic);
        // German Z key sits where US has Y: the character decides.
        k.press(KeyCode::KeyY, Some('z'));
        only(&k.state(), &["Z"]);
        k.press(KeyCode::ShiftRight, None);
        k.press(KeyCode::KeyA, Some('A'));
        only(&k.state(), &["Z", "RSHIFT", "A"]);
        k.clear();
        // C= + 1 (colour): left Ctrl is C=, the digit passes modifiers through.
        k.press(KeyCode::ControlLeft, None);
        k.press(KeyCode::Digit1, Some('1'));
        only(&k.state(), &["CBM", "1"]);
        k.clear();
        k.press(KeyCode::Insert, None);
        only(&k.state(), &["DEL", "RSHIFT"]);
        k.clear();
        k.press(KeyCode::ArrowUp, None);
        only(&k.state(), &["CRSR_DOWN", "RSHIFT"]);
        k.clear();
        k.press(KeyCode::PageUp, None);
        assert!(k.state().restore);
    }

    #[test]
    fn release_undoes_what_the_press_did() {
        // Shift released before the character key: the key still releases '"'.
        let mut k = kb(KeyboardMode::Symbolic);
        k.press(KeyCode::ShiftLeft, None);
        k.press(KeyCode::Quote, Some('"'));
        k.release(KeyCode::ShiftLeft);
        only(&k.state(), &["LSHIFT", "2"]);
        k.release(KeyCode::Quote);
        assert_eq!(k.state(), KeyState::default());
    }

    #[test]
    fn keyrah_layout() {
        let mut k = kb(KeyboardMode::Keyrah);
        for (code, name) in [
            (KeyCode::Insert, "POUND"),
            (KeyCode::Delete, "UP_ARROW"),
            (KeyCode::ControlLeft, "CBM"),
            (KeyCode::Tab, "CTRL"),
            (KeyCode::Escape, "RUNSTOP"),
            (KeyCode::Backquote, "LEFT_ARROW"),
            (KeyCode::BracketLeft, "@"),
            (KeyCode::Equal, "-"),
            (KeyCode::Backslash, "="),
            (KeyCode::Home, "HOME"),
            (KeyCode::Backspace, "DEL"),
        ] {
            k.press(code, None);
            only(&k.state(), &[name]);
            k.release(code);
        }
        // Joystick ports on the numpad, regardless of the numpad-joystick switch.
        k.press(KeyCode::Numpad9, None);
        k.press(KeyCode::Numpad5, None);
        assert_eq!(k.state().joy, [JOY_UP, JOY_FIRE]);
    }

    #[test]
    fn numpad_joystick_only_when_enabled() {
        let mut k = kb(KeyboardMode::Positional);
        assert!(!k.press(KeyCode::Numpad8, None));
        k.numpad_joy = true;
        k.numpad_port = 1;
        k.press(KeyCode::Numpad7, None);
        k.press(KeyCode::ControlRight, None);
        assert_eq!(k.state().joy, [0, JOY_UP | JOY_LEFT | JOY_FIRE]);
        assert_eq!(k.state().matrix, [0; 8]);
    }

    /// Every `KeyCode` variant this map can produce, by a stable index.
    fn code_from_index(i: u8) -> Option<KeyCode> {
        use KeyCode::*;
        const CODES: &[KeyCode] = &[
            Backquote,
            Digit1,
            Digit2,
            Digit3,
            Digit4,
            Digit5,
            Digit6,
            Digit7,
            Digit8,
            Digit9,
            Digit0,
            Minus,
            Equal,
            Insert,
            Home,
            Backspace,
            Delete,
            Tab,
            KeyQ,
            KeyW,
            KeyE,
            KeyR,
            KeyT,
            KeyY,
            KeyU,
            KeyI,
            KeyO,
            KeyP,
            BracketLeft,
            BracketRight,
            End,
            PageUp,
            Escape,
            KeyA,
            KeyS,
            KeyD,
            KeyF,
            KeyG,
            KeyH,
            KeyJ,
            KeyK,
            KeyL,
            Semicolon,
            Quote,
            Backslash,
            Enter,
            NumpadEnter,
            ControlLeft,
            ShiftLeft,
            KeyZ,
            KeyX,
            KeyC,
            KeyV,
            KeyB,
            KeyN,
            KeyM,
            Comma,
            Period,
            Slash,
            ShiftRight,
            Space,
            ArrowRight,
            ArrowLeft,
            ArrowDown,
            ArrowUp,
            F1,
            F2,
            F3,
            F4,
            F5,
            F6,
            F7,
            F8,
        ];
        CODES.get(i as usize).copied()
    }
}
