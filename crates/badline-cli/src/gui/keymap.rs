//! Positional keyboard: PC keys by physical position (winit `KeyCode`, US names) →
//! C64 matrix keys. The C64 key in the same place is pressed, whatever the PC key's
//! label says; keys the PC lacks sit on fixed special keys.

use badline_core::c64::input::{Key, LSHIFT, RSHIFT, key_by_name};
use egui_winit::winit::keyboard::KeyCode;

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
