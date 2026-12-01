//! Light pen device against values measured on x64sc 3.10 (black box, pen type
//! "up trigger", pointer driven in a private X server): the pen at sprite X coordinate
//! X, raster line Y latches $D013 = X/2, $D014 = Y.
//! Needs the original ROMs (see `c64_boot.rs`); skipped otherwise.

mod common;

use badline_core::c64::C64;
use badline_core::c64::input::{LightPen, PenKind};
use badline_core::c64::vic::{VISIBLE_X, VISIBLE_Y, column_of_x};
use common::load_roms;

/// Black screen, white reverse-space stripe in text column 20 (X = 184..=191), then
/// polls ILP: $C000/$C001 = $D013/$D014, $C002 counts latches (acks ILP each time).
#[rustfmt::skip]
const PROBE: [u8; 133] = [
    0x01, 0x08, 0x0B, 0x08, 0x0A, 0x00, 0x9E, 0x32, 0x30, 0x36, 0x31, 0x00, 0x00, 0x00, 0x78, 0xA9,
    0x00, 0x8D, 0x20, 0xD0, 0x8D, 0x21, 0xD0, 0xA2, 0x00, 0xA9, 0x20, 0x9D, 0x00, 0x04, 0x9D, 0x00,
    0x05, 0x9D, 0x00, 0x06, 0x9D, 0xE8, 0x06, 0xA9, 0x01, 0x9D, 0x00, 0xD8, 0x9D, 0x00, 0xD9, 0x9D,
    0x00, 0xDA, 0x9D, 0xE8, 0xDA, 0xE8, 0xD0, 0xE1, 0xA2, 0x00, 0xA9, 0x14, 0x85, 0xFB, 0xA9, 0x04,
    0x85, 0xFC, 0xA0, 0x00, 0xA9, 0xA0, 0x91, 0xFB, 0x18, 0xA5, 0xFB, 0x69, 0x28, 0x85, 0xFB, 0x90,
    0x02, 0xE6, 0xFC, 0xE8, 0xE0, 0x19, 0xD0, 0xEA, 0xA9, 0x00, 0x8D, 0x02, 0xC0, 0xA9, 0xFF, 0x8D,
    0x02, 0xDC, 0xA9, 0x00, 0x8D, 0x03, 0xDC, 0xAD, 0x19, 0xD0, 0x29, 0x08, 0xF0, 0xF9, 0xAD, 0x13,
    0xD0, 0x8D, 0x00, 0xC0, 0xAD, 0x14, 0xD0, 0x8D, 0x01, 0xC0, 0xEE, 0x02, 0xC0, 0xA9, 0x08, 0x8D,
    0x19, 0xD0, 0x4C, 0x66, 0x08,
];

const FRAME: u64 = 63 * 312;

fn probe() -> Option<C64> {
    let mut m = C64::new(load_roms()?);
    assert!(m.run_until_ready(5_000_000));
    m.load_prg(&PROBE).unwrap();
    m.cpu.set_pc(0x080D);
    m.run_cycles(3 * FRAME);
    Some(m)
}

/// Pen at a position of the `visible` screenshot crop (384×272).
fn pen(cx: u16, cy: u16) -> LightPen {
    LightPen::new(column_of_x(VISIBLE_X) as u16 + cx, VISIBLE_Y as u16 + cy)
}

/// ($D013, $D014, latch count) after `frames` frames with the pen held.
fn measure(m: &mut C64, p: LightPen, frames: u64) -> (u8, u8, u8) {
    m.set_lightpen(Some(p));
    let n0 = m.bus.ram[0xC002];
    m.run_cycles(frames * FRAME);
    m.set_lightpen(None);
    m.run_cycles(FRAME);
    let r = &m.bus.ram;
    (r[0xC000], r[0xC001], r[0xC002].wrapping_sub(n0))
}

#[test]
fn pen_on_bright_stripe_matches_x64sc() {
    let Some(mut m) = probe() else { return };
    // x64sc: crop (192, 130) → $5C/$92; the stripe covers crop x 192..=199.
    for cx in 192..200u16 {
        let (x, y, n) = measure(&mut m, pen(cx, 130), 4);
        assert_eq!((x, y), (((cx - 8) / 2) as u8, 146), "crop x {cx}");
        assert!((3..=5).contains(&n), "one latch per frame, got {n}");
    }
}

#[test]
fn brightness_gate() {
    let Some(mut m) = probe() else { return };
    // Default gate: black never fires.
    let (_, _, n) = measure(&mut m, pen(113, 40), 4);
    assert_eq!(n, 0);
    // Without the gate it fires anywhere, like x64sc: crop (113, 40) → $34/$38.
    let mut p = pen(113, 40);
    p.min_luma = 0;
    let (x, y, n) = measure(&mut m, p, 4);
    assert_eq!((x, y), (0x34, 0x38));
    assert!(n >= 3);
}

#[test]
fn pen_button_pulls_its_joystick_line() {
    let Some(mut m) = probe() else { return };
    for (kind, bit) in [(PenKind::ButtonUp, 0x01), (PenKind::ButtonLeft, 0x04)] {
        let mut p = pen(192, 130);
        p.kind = kind;
        p.button = true;
        m.set_lightpen(Some(p));
        assert_eq!(m.bus.cia1_pins().1 & 0x05, 0x05 & !bit, "{kind:?}");
        m.set_lightpen(None);
        assert_eq!(m.bus.cia1_pins().1 & 0x05, 0x05);
    }
}

/// Pen/gun kinds measured black-box on x64sc 3.10 (M6d S2): latch offsets against the
/// plain pen and the lines their buttons pull (joystick Left, POTY).
#[test]
fn device_kinds_offsets_and_lines() {
    let Some(mut m) = probe() else { return };
    let mut base = pen(194, 130);
    base.min_luma = 0;
    let (x0, y0, _) = measure(&mut m, base, 4);
    for (kind, dx, dy) in [
        (PenKind::Datel, 10i16, -5i16),
        (PenKind::MagnumPhaser, 15, -10),
        (PenKind::StackRifle, 10, 0),
        (PenKind::Inkwell, 10, 0),
    ] {
        let mut p = base;
        p.kind = kind;
        let (x, y, n) = measure(&mut m, p, 4);
        assert!(n >= 3, "{kind:?} latches");
        assert_eq!(
            (x as i16 - x0 as i16, y as i16 - y0 as i16),
            (dx, dy),
            "{kind:?}"
        );
    }
    // Stack: trigger on Left
    let mut p = base;
    p.kind = PenKind::StackRifle;
    p.button = true;
    m.set_lightpen(Some(p));
    assert_eq!(m.bus.cia1_pins().1 & 0x04, 0);
    // Magnum: trigger pulls POTY of port 1 to 0 (port 1 selected via PA6)
    p.kind = PenKind::MagnumPhaser;
    m.set_lightpen(Some(p));
    assert_eq!(m.bus.cia1_pins().1 & 0x04, 0x04);
    assert_eq!(m.bus.input.pot_lines()[0], [None, Some(0)]);
    // Inkwell: button 2 on POTY
    p.kind = PenKind::Inkwell;
    p.button = false;
    p.button2 = true;
    m.set_lightpen(Some(p));
    assert_eq!(m.bus.input.pot_lines()[0], [None, Some(0)]);
    m.set_lightpen(None);
    assert_eq!(m.bus.input.pot_lines()[0], [None, None]);
}
