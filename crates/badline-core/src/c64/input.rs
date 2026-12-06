//! Keyboard matrix, joysticks and scripted typing through the matrix.
//!
//! The matrix is 8 columns (CIA1 port A, driven low to select) × 8 rows (CIA1 port B,
//! read back). RESTORE is not part of the matrix; it pulls the NMI line directly.

use std::collections::VecDeque;

/// A matrix key as (column = PA bit, row = PB bit).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Key {
    pub col: u8,
    pub row: u8,
}

const fn k(col: u8, row: u8) -> Key {
    Key { col, row }
}

pub const LSHIFT: Key = k(1, 7);
pub const RSHIFT: Key = k(6, 4);
pub const RETURN: Key = k(0, 1);

/// Key names → matrix positions (`[PA column][PB row]` of the C64 keyboard).
const NAMES: &[(&str, Key)] = &[
    ("DEL", k(0, 0)),
    ("RETURN", k(0, 1)),
    ("CRSR_RIGHT", k(0, 2)),
    ("F7", k(0, 3)),
    ("F1", k(0, 4)),
    ("F3", k(0, 5)),
    ("F5", k(0, 6)),
    ("CRSR_DOWN", k(0, 7)),
    ("3", k(1, 0)),
    ("W", k(1, 1)),
    ("A", k(1, 2)),
    ("4", k(1, 3)),
    ("Z", k(1, 4)),
    ("S", k(1, 5)),
    ("E", k(1, 6)),
    ("LSHIFT", k(1, 7)),
    ("5", k(2, 0)),
    ("R", k(2, 1)),
    ("D", k(2, 2)),
    ("6", k(2, 3)),
    ("C", k(2, 4)),
    ("F", k(2, 5)),
    ("T", k(2, 6)),
    ("X", k(2, 7)),
    ("7", k(3, 0)),
    ("Y", k(3, 1)),
    ("G", k(3, 2)),
    ("8", k(3, 3)),
    ("B", k(3, 4)),
    ("H", k(3, 5)),
    ("U", k(3, 6)),
    ("V", k(3, 7)),
    ("9", k(4, 0)),
    ("I", k(4, 1)),
    ("J", k(4, 2)),
    ("0", k(4, 3)),
    ("M", k(4, 4)),
    ("K", k(4, 5)),
    ("O", k(4, 6)),
    ("N", k(4, 7)),
    ("+", k(5, 0)),
    ("P", k(5, 1)),
    ("L", k(5, 2)),
    ("-", k(5, 3)),
    (".", k(5, 4)),
    (":", k(5, 5)),
    ("@", k(5, 6)),
    (",", k(5, 7)),
    ("POUND", k(6, 0)),
    ("*", k(6, 1)),
    (";", k(6, 2)),
    ("HOME", k(6, 3)),
    ("RSHIFT", k(6, 4)),
    ("=", k(6, 5)),
    ("UP_ARROW", k(6, 6)),
    ("/", k(6, 7)),
    ("1", k(7, 0)),
    ("LEFT_ARROW", k(7, 1)),
    ("CTRL", k(7, 2)),
    ("2", k(7, 3)),
    ("SPACE", k(7, 4)),
    ("CBM", k(7, 5)),
    ("Q", k(7, 6)),
    ("RUNSTOP", k(7, 7)),
];

/// Look up a key by name (case-insensitive; single characters as on the keycap).
pub fn key_by_name(name: &str) -> Option<Key> {
    let up = name.to_ascii_uppercase();
    let alias = match up.as_str() {
        "ENTER" => "RETURN",
        "STOP" | "RUN/STOP" => "RUNSTOP",
        "C=" | "COMMODORE" => "CBM",
        "SHIFT" => "LSHIFT",
        "BACKSPACE" | "INST/DEL" => "DEL",
        "CLR/HOME" => "HOME",
        "" => return None,
        s => s,
    };
    NAMES.iter().find(|(n, _)| *n == alias).map(|(_, k)| *k)
}

/// Keys needed to type an ASCII character on an unshifted (uppercase/graphics)
/// keyboard: letters of either case map to the unshifted letter key.
pub fn keys_for_char(c: char) -> Option<Vec<Key>> {
    let shifted = |base: &str| Some(vec![LSHIFT, key_by_name(base)?]);
    match c {
        '\n' | '\r' => Some(vec![RETURN]),
        ' ' => Some(vec![key_by_name("SPACE")?]),
        'a'..='z' | 'A'..='Z' | '0'..='9' => {
            Some(vec![key_by_name(&c.to_ascii_uppercase().to_string())?])
        }
        '+' | '-' | '.' | ':' | '@' | ',' | '*' | ';' | '=' | '/' => {
            Some(vec![key_by_name(&c.to_string())?])
        }
        '£' => Some(vec![key_by_name("POUND")?]),
        '^' => Some(vec![key_by_name("UP_ARROW")?]),
        '!' => shifted("1"),
        '"' => shifted("2"),
        '#' => shifted("3"),
        '$' => shifted("4"),
        '%' => shifted("5"),
        '&' => shifted("6"),
        '\'' => shifted("7"),
        '(' => shifted("8"),
        ')' => shifted("9"),
        '[' => shifted(":"),
        ']' => shifted(";"),
        '<' => shifted(","),
        '>' => shifted("."),
        '?' => shifted("/"),
        _ => None,
    }
}

/// Like [`keys_for_char`] for pasted text: with the lower/upper case character set
/// active, ASCII capitals are typed shifted (they show as capitals there); in the
/// upper case/graphics set every letter is typed unshifted.
pub fn keys_for_paste(c: char, lower_case_set: bool) -> Option<Vec<Key>> {
    if lower_case_set && c.is_ascii_uppercase() {
        return Some(vec![LSHIFT, key_by_name(&c.to_string())?]);
    }
    keys_for_char(c)
}

/// Joystick bits (active high here; the port sees them inverted).
pub const JOY_UP: u8 = 0x01;
pub const JOY_DOWN: u8 = 0x02;
pub const JOY_LEFT: u8 = 0x04;
pub const JOY_RIGHT: u8 = 0x08;
pub const JOY_FIRE: u8 = 0x10;

/// Input state as seen by CIA1.
#[derive(Clone, Debug, Default)]
pub struct Input {
    /// `matrix[col]` = bit mask of pressed rows.
    pub matrix: [u8; 8],
    /// Joystick in port 1 (CIA1 port B) and port 2 (CIA1 port A).
    pub joy1: u8,
    pub joy2: u8,
    /// Light pen button lines in port 1 (ORed with `joy1`, see [`LightPen`]).
    pub pen_joy: u8,
    /// Button lines of the POT devices in port 1 and 2 (ORed with `joy1`/`joy2`).
    pub dev_joy: [u8; 2],
    /// POT devices in control port 1 and 2 (M6d S2).
    pub pot_dev: [PotDevice; 2],
    /// Light pen button on a POT line of port 1 (0 = POTX, 1 = POTY), pressed.
    pub pen_pot: Option<usize>,
    pub restore: bool,
}

/// A device on the POTX/POTY lines of a control port (M6d S2). Values are the counts the
/// SID measures (0-255; 255 = open line / nothing connected).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PotDevice {
    #[default]
    None,
    /// Two paddles: POTX = paddle A, POTY = paddle B; fire buttons on joystick Left (A)
    /// and Right (B).
    Paddles { pos: [u8; 2], fire: [bool; 2] },
    /// Commodore 1351 in proportional mode: POTX/POTY = 64 + 2 × (position mod 64), i.e.
    /// 64-190 (KC's 1351 on the U64 reads 64-191: bit 0 jitters by one count, mostly
    /// set – 0 here, deterministic); left button = fire, right button = Up.
    Mouse1351 {
        x: u16,
        y: u16,
        left: bool,
        right: bool,
    },
    /// Koala Pad: absolute X/Y on POTX/POTY, buttons on joystick Left and Right (verify).
    Koala {
        x: u8,
        y: u8,
        left: bool,
        right: bool,
    },
    /// Extra joystick buttons on the POT lines (2nd fire = POTX, 3rd = POTY, M25):
    /// a pressed button ties the line to +5 V, the SID count stays at 0; released
    /// the line is open (verify on real HW – the common two-button wiring).
    Buttons { pressed: [bool; 2] },
}

impl PotDevice {
    /// Device names for UIs/CLIs: none, paddles, mouse, koala (fresh state).
    pub const NAMES: [&'static str; 4] = ["none", "paddles", "mouse", "koala"];

    pub fn by_name(name: &str) -> Option<PotDevice> {
        Some(match name {
            "none" => PotDevice::None,
            "paddles" => PotDevice::Paddles {
                pos: [128; 2],
                fire: [false; 2],
            },
            "mouse" => PotDevice::Mouse1351 {
                x: 0,
                y: 0,
                left: false,
                right: false,
            },
            "koala" => PotDevice::Koala {
                x: 128,
                y: 128,
                left: false,
                right: false,
            },
            "buttons" => PotDevice::Buttons {
                pressed: [false; 2],
            },
            _ => return None,
        })
    }

    pub fn name(&self) -> &'static str {
        match self {
            PotDevice::None => "none",
            PotDevice::Paddles { .. } => "paddles",
            PotDevice::Mouse1351 { .. } => "mouse",
            PotDevice::Koala { .. } => "koala",
            PotDevice::Buttons { .. } => "buttons",
        }
    }

    /// POTX/POTY counts (`None` = open line).
    pub fn pots(&self) -> [Option<u8>; 2] {
        match *self {
            PotDevice::None => [None, None],
            PotDevice::Paddles { pos, .. } => [Some(pos[0]), Some(pos[1])],
            PotDevice::Mouse1351 { x, y, .. } => [
                Some(64 + (((x & 63) as u8) << 1)),
                Some(64 + (((y & 63) as u8) << 1)),
            ],
            PotDevice::Koala { x, y, .. } => [Some(x), Some(y)],
            PotDevice::Buttons { pressed } => pressed.map(|p| p.then_some(0)),
        }
    }

    /// Joystick lines pulled by the device's buttons.
    pub fn joy_bits(&self) -> u8 {
        let b = |on: bool, bit: u8| if on { bit } else { 0 };
        match *self {
            PotDevice::None => 0,
            PotDevice::Paddles { fire, .. } => b(fire[0], JOY_LEFT) | b(fire[1], JOY_RIGHT),
            PotDevice::Mouse1351 { left, right, .. } => b(left, JOY_FIRE) | b(right, JOY_UP),
            PotDevice::Koala { left, right, .. } => b(left, JOY_LEFT) | b(right, JOY_RIGHT),
            PotDevice::Buttons { .. } => 0,
        }
    }
}

/// Combined POT count of the control ports selected by CIA1 PA6 (port 1) and PA7 (port
/// 2) through the 4066 switches: the selected lines are in parallel, so their
/// resistances (∝ counts) combine like parallel resistors; open lines read 255. A
/// device at 255 counts as open: the count saturates, the real resistance is far above
/// it (U64: paddle at 255 ∥ 1351 at 146 reads 146).
pub fn pot_mux(pa: u8, lines: [[Option<u8>; 2]; 2], axis: usize) -> u8 {
    let mut g = 0.0f64;
    let mut any = false;
    for (port, sel) in [(0, 0x40), (1, 0x80)] {
        if pa & sel != 0
            && let Some(c) = lines[port][axis]
            && c != 255
        {
            any = true;
            if c == 0 {
                return 0;
            }
            g += 1.0 / c as f64;
        }
    }
    if any {
        (1.0 / g).round().min(255.0) as u8
    } else {
        255
    }
}

/// Where a light pen's button is wired in control port 1 (the pen itself always
/// drives the fire/LP line).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PenKind {
    /// Button on the joystick Up line (x64sc "Light Pen (up trigger)").
    #[default]
    ButtonUp,
    /// Button on the joystick Left line (x64sc "Light Pen (left trigger)").
    ButtonLeft,
    /// No button.
    NoButton,
    /// Generic: button on POTX of port 1.
    ButtonPotX,
    /// Generic: button on POTY of port 1.
    ButtonPotY,
    /// Datel light pen: button on Left, reports X+20 px / 5 lines up (x64sc 3.10).
    Datel,
    /// Magnum Light Phaser: trigger on POTY, reports X+30 px / 10 lines up (x64sc).
    MagnumPhaser,
    /// Stack Light Rifle: trigger on Left, reports X+20 px (x64sc).
    StackRifle,
    /// Inkwell light pen: button 1 on Left, button 2 on POTY, reports X+20 px (x64sc).
    Inkwell,
}

impl PenKind {
    /// Port 1 joystick bits pulled low while the button is pressed.
    pub fn button_bits(self) -> u8 {
        match self {
            PenKind::ButtonUp => JOY_UP,
            PenKind::ButtonLeft => JOY_LEFT,
            PenKind::Datel | PenKind::StackRifle | PenKind::Inkwell => JOY_LEFT,
            PenKind::NoButton
            | PenKind::ButtonPotX
            | PenKind::ButtonPotY
            | PenKind::MagnumPhaser => 0,
        }
    }

    /// Latch offset (pixels, lines) the device reports against the pixel it sees.
    pub fn offset(self) -> (i16, i16) {
        match self {
            PenKind::Datel => (20, -5),
            PenKind::MagnumPhaser => (30, -10),
            PenKind::StackRifle | PenKind::Inkwell => (20, 0),
            _ => (0, 0),
        }
    }

    /// POT line of the second button (Inkwell).
    pub fn button2_pot(self) -> Option<usize> {
        match self {
            PenKind::Inkwell => Some(1),
            _ => None,
        }
    }

    pub fn by_name(name: &str) -> Option<PenKind> {
        Some(match name {
            "up" => PenKind::ButtonUp,
            "left" => PenKind::ButtonLeft,
            "none" => PenKind::NoButton,
            "potx" => PenKind::ButtonPotX,
            "poty" => PenKind::ButtonPotY,
            "datel" => PenKind::Datel,
            "magnum" => PenKind::MagnumPhaser,
            "stack" => PenKind::StackRifle,
            "inkwell" => PenKind::Inkwell,
            _ => return None,
        })
    }

    /// POT line (0 = POTX, 1 = POTY) the button pulls to a count of 0.
    pub fn button_pot(self) -> Option<usize> {
        match self {
            PenKind::ButtonPotX => Some(0),
            PenKind::ButtonPotY | PenKind::MagnumPhaser => Some(1),
            _ => None,
        }
    }
}

/// Default brightness gate of a light pen: luma level 8 (0..32 scale) = every color
/// except black.
pub const PEN_MIN_LUMA: u8 = 8;

/// A light pen held to the screen at a raw framebuffer position (504×312, column 0 =
/// first pixel of cycle 1). It fires when the beam draws that pixel with a color of
/// luma level ≥ `min_luma` (see [`crate::c64::palette::luma_level`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LightPen {
    pub x: u16,
    pub y: u16,
    pub kind: PenKind,
    pub button: bool,
    /// Second button (Inkwell: POTY).
    pub button2: bool,
    pub min_luma: u8,
}

impl LightPen {
    pub fn new(x: u16, y: u16) -> Self {
        LightPen {
            x,
            y,
            kind: PenKind::default(),
            button: false,
            button2: false,
            min_luma: PEN_MIN_LUMA,
        }
    }
}

impl Input {
    /// POT lines of both ports as the devices (and a POT-trigger pen) drive them.
    pub fn pot_lines(&self) -> [[Option<u8>; 2]; 2] {
        let mut l = [self.pot_dev[0].pots(), self.pot_dev[1].pots()];
        if let Some(axis) = self.pen_pot {
            l[0][axis] = Some(0);
        }
        l
    }

    pub fn set_key(&mut self, key: Key, down: bool) {
        let bit = 1 << key.row;
        if down {
            self.matrix[key.col as usize] |= bit;
        } else {
            self.matrix[key.col as usize] &= !bit;
        }
    }

    pub fn release_all(&mut self) {
        self.matrix = [0; 8];
    }

    /// Light pen input = CIA1 PB4 pin: `true` when pulled low by the chip (`pb`
    /// driven levels), joystick 1 fire, or a pressed key in row 4 whose column is low.
    #[inline]
    pub fn lightpen_low(&self, pa: u8, pb: u8) -> bool {
        if (pb & !(self.joy1 | self.pen_joy | self.dev_joy[0])) & 0x10 == 0 {
            return true;
        }
        let pa_drv = pa & !((self.joy2 | self.dev_joy[1]) & 0x1F);
        let rows = u64::from_le_bytes(self.matrix) & 0x1010_1010_1010_1010;
        rows != 0 && (0..8).any(|c| pa_drv & (1 << c) == 0 && self.matrix[c] & 0x10 != 0)
    }

    /// Resolve CIA1 port pin levels from the chip's driven levels `pa`, `pb`.
    /// Pressed keys connect a column and a row line (wired-AND, one level deep;
    /// no ghosting through multiple keys yet).
    pub fn cia1_pins(&self, pa: u8, pb: u8) -> (u8, u8) {
        let pa_drv = pa & !((self.joy2 | self.dev_joy[1]) & 0x1F);
        let pb_drv = pb & !((self.joy1 | self.pen_joy | self.dev_joy[0]) & 0x1F);
        let mut pa_pins = pa_drv;
        let mut pb_pins = pb_drv;
        for (col, &rows) in self.matrix.iter().enumerate() {
            if rows == 0 {
                continue;
            }
            if pa_drv & (1 << col) == 0 {
                pb_pins &= !rows;
            }
            if rows & !pb_drv != 0 {
                pa_pins &= !(1 << col);
            }
        }
        (pa_pins, pb_pins)
    }
}

/// Scripted typing: chords pressed for `hold` cycles, then released for `gap` cycles.
#[derive(Clone, Debug)]
pub struct Typer {
    queue: VecDeque<Vec<Key>>,
    current: Option<Vec<Key>>,
    wait: u32,
    pub hold: u32,
    pub gap: u32,
}

/// Default timing: the KERNAL scans the keyboard every 1/60 s (~16.4k PAL cycles);
/// hold and release each for more than two scans.
pub const TYPE_HOLD: u32 = 40_000;
pub const TYPE_GAP: u32 = 40_000;

impl Typer {
    pub fn new(chords: impl IntoIterator<Item = Vec<Key>>) -> Self {
        Typer {
            queue: chords.into_iter().collect(),
            current: None,
            wait: 0,
            hold: TYPE_HOLD,
            gap: TYPE_GAP,
        }
    }

    /// Queue more chords behind the current ones.
    pub fn extend(&mut self, chords: impl IntoIterator<Item = Vec<Key>>) {
        self.queue.extend(chords);
    }

    pub fn is_done(&self) -> bool {
        self.queue.is_empty() && self.current.is_none() && self.wait == 0
    }

    /// Advance one cycle, pressing/releasing keys in `input`.
    #[inline]
    pub fn tick(&mut self, input: &mut Input) {
        if self.wait > 0 {
            self.wait -= 1;
            return;
        }
        if let Some(chord) = self.current.take() {
            for key in chord {
                input.set_key(key, false);
            }
            self.wait = self.gap;
        } else if let Some(chord) = self.queue.pop_front() {
            for &key in &chord {
                input.set_key(key, true);
            }
            self.current = Some(chord);
            self.wait = self.hold;
        }
    }
}

crate::fields!(Key { col, row });

impl crate::state::Blank for Key {
    fn blank() -> Self {
        Key { col: 0, row: 0 }
    }
}

crate::fields!(Input {
    matrix,
    joy1,
    joy2,
    pen_joy,
    dev_joy,
    pot_dev,
    pen_pot,
    restore
});

impl crate::state::Field for PotDevice {
    fn field(&mut self, s: &mut crate::state::Snap) {
        let tag = match self {
            PotDevice::None => 0,
            PotDevice::Paddles { .. } => 1,
            PotDevice::Mouse1351 { .. } => 2,
            PotDevice::Koala { .. } => 3,
            PotDevice::Buttons { .. } => 4,
        };
        let t = s.tag(tag, 5);
        if s.loading() && t != tag {
            *self = match t {
                0 => PotDevice::None,
                1 => PotDevice::Paddles {
                    pos: [0; 2],
                    fire: [false; 2],
                },
                2 => PotDevice::Mouse1351 {
                    x: 0,
                    y: 0,
                    left: false,
                    right: false,
                },
                3 => PotDevice::Koala {
                    x: 0,
                    y: 0,
                    left: false,
                    right: false,
                },
                _ => PotDevice::Buttons {
                    pressed: [false; 2],
                },
            };
        }
        use crate::state::Field as F;
        match self {
            PotDevice::None => {}
            PotDevice::Paddles { pos, fire } => {
                pos.field(s);
                fire.field(s);
            }
            PotDevice::Mouse1351 { x, y, left, right } => {
                F::field(x, s);
                F::field(y, s);
                left.field(s);
                right.field(s);
            }
            PotDevice::Koala { x, y, left, right } => {
                F::field(x, s);
                F::field(y, s);
                left.field(s);
                right.field(s);
            }
            PotDevice::Buttons { pressed } => pressed.field(s),
        }
    }
}

crate::unit_enum!(PenKind {
    ButtonUp,
    ButtonLeft,
    NoButton,
    ButtonPotX,
    ButtonPotY,
    Datel,
    MagnumPhaser,
    StackRifle,
    Inkwell,
});

crate::fields!(LightPen {
    x,
    y,
    kind,
    button,
    button2,
    min_luma
});

impl crate::state::Blank for LightPen {
    fn blank() -> Self {
        LightPen::new(0, 0)
    }
}

crate::fields!(Typer {
    queue,
    current,
    wait,
    hold,
    gap
});

impl crate::state::Blank for Typer {
    fn blank() -> Self {
        Typer::new(Vec::new())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_cover_full_matrix() {
        let mut seen = [0u8; 8];
        for (_, k) in NAMES {
            seen[k.col as usize] |= 1 << k.row;
        }
        assert_eq!(seen, [0xFF; 8]);
    }

    #[test]
    fn column_select_reads_row() {
        let mut i = Input::default();
        i.set_key(key_by_name("A").unwrap(), true); // col 1, row 2
        assert_eq!(i.cia1_pins(0xFD, 0xFF).1, 0xFB);
        assert_eq!(i.cia1_pins(0xFE, 0xFF).1, 0xFF);
        // Reverse scan: drive rows, read columns.
        assert_eq!(i.cia1_pins(0xFF, 0xFB).0, 0xFD);
    }

    #[test]
    fn joystick_pulls_lines_low() {
        let i = Input {
            joy2: JOY_FIRE | JOY_UP,
            ..Input::default()
        };
        assert_eq!(i.cia1_pins(0xFF, 0xFF), (0xEE, 0xFF));
    }

    #[test]
    fn shifted_chars() {
        assert_eq!(keys_for_char('"').unwrap(), vec![LSHIFT, k(7, 3)]);
        assert_eq!(keys_for_char('r').unwrap(), vec![k(2, 1)]);
        assert!(keys_for_char('~').is_none());
        assert_eq!(keys_for_paste('R', false).unwrap(), vec![k(2, 1)]);
        assert_eq!(keys_for_paste('R', true).unwrap(), vec![LSHIFT, k(2, 1)]);
        assert_eq!(keys_for_paste('r', true).unwrap(), vec![k(2, 1)]);
    }
}
