//! Run-time detection (#132): small loops at $C000 with the KERNAL IRQ running (its
//! keyboard scan must not count), sampled frame by frame.
//! Needs the original ROMs (see `c64_boot.rs`); skipped otherwise.

mod common;

use badline_core::c64::C64;
use badline_core::c64::detect::{Probe, Usage, WINDOW};
use common::load_roms;

const FRAME: u64 = 63 * 312;

fn booted() -> Option<C64> {
    let mut m = C64::new(load_roms()?);
    assert!(m.run_until_ready(5_000_000));
    Some(m)
}

/// One window of usage while `m` runs.
fn sample(m: &mut C64) -> Usage {
    let mut p = Probe::new();
    // Settle on a frame edge first.
    let f = m.bus.vic.frame;
    while m.bus.vic.frame == f {
        m.tick();
    }
    loop {
        p.run(m, 2 * FRAME);
        if let Some(u) = p.take_window() {
            return u;
        }
    }
}

/// `code` at $C000 (loops forever), run a few frames, then one window.
fn usage_of(code: &[u8]) -> Option<Usage> {
    let mut m = booted()?;
    for (i, &b) in code.iter().enumerate() {
        m.bus.ram[0xC000 + i] = b;
    }
    m.cpu.set_pc(0xC000);
    m.run_cycles(3 * FRAME);
    Some(sample(&mut m))
}

#[test]
fn idle_basic_uses_nothing() {
    let Some(mut m) = booted() else { return };
    let u = sample(&mut m);
    assert_eq!(u.frames, WINDOW);
    assert_eq!((u.joy, u.keys, u.pot, u.pen), ([0, 0], 0, [0, 0], 0));
}

#[test]
fn joystick_port_2() {
    // LDA $DC00 : JMP $C000
    let Some(u) = usage_of(&[0xAD, 0x00, 0xDC, 0x4C, 0x00, 0xC0]) else {
        return;
    };
    assert_eq!(u.joy_port(), Some(1), "{u:?}");
    assert!(!u.keyboard_only());
}

#[test]
fn joystick_port_1_with_rows_off() {
    // LDA #$FF : STA $DC00 : LDA $DC01 : JMP $C000
    let code = [
        0xA9, 0xFF, 0x8D, 0x00, 0xDC, 0xAD, 0x01, 0xDC, 0x4C, 0x00, 0xC0,
    ];
    let Some(u) = usage_of(&code) else { return };
    assert_eq!(u.joy_port(), Some(0), "{u:?}");
}

#[test]
fn joystick_port_1_after_kernal_scan() {
    // LDA $DC01 : JMP $C000 – $DC00 stays at the KERNAL's $7F.
    let Some(u) = usage_of(&[0xAD, 0x01, 0xDC, 0x4C, 0x00, 0xC0]) else {
        return;
    };
    assert_eq!(u.joy_port(), Some(0), "{u:?}");
}

#[test]
fn both_ports_give_no_answer() {
    // LDA $DC00 : LDA $DC01 : JMP $C000
    let code = [0xAD, 0x00, 0xDC, 0xAD, 0x01, 0xDC, 0x4C, 0x00, 0xC0];
    let Some(u) = usage_of(&code) else { return };
    assert_eq!(u.joy, [WINDOW, WINDOW], "{u:?}");
    assert_eq!(u.joy_port(), None);
}

#[test]
fn own_keyboard_scan() {
    // Two rows: LDA #$FE : STA $DC00 : LDA $DC01 : LDA #$7F : STA $DC00 : LDA $DC01
    let code = [
        0xA9, 0xFE, 0x8D, 0x00, 0xDC, 0xAD, 0x01, 0xDC, 0xA9, 0x7F, 0x8D, 0x00, 0xDC, 0xAD, 0x01,
        0xDC, 0x4C, 0x00, 0xC0,
    ];
    let Some(u) = usage_of(&code) else { return };
    assert!(u.keyboard_only(), "{u:?}");
    assert_eq!(u.joy_port(), None);
}

#[test]
fn paddles_in_port_1() {
    // LDA #$40 : STA $DC00 : LDA $D419 : JMP $C000
    let code = [
        0xA9, 0x40, 0x8D, 0x00, 0xDC, 0xAD, 0x19, 0xD4, 0x4C, 0x00, 0xC0,
    ];
    let Some(u) = usage_of(&code) else { return };
    assert_eq!(u.pot_port(), Some(0), "{u:?}");
}

#[test]
fn paddles_in_port_2() {
    // SEI first: the KERNAL scan would select port 1 ($7F) between the reads.
    // SEI : LDA #$80 : STA $DC00 : LDA $D41A : JMP $C001
    let code = [
        0x78, 0xA9, 0x80, 0x8D, 0x00, 0xDC, 0xAD, 0x1A, 0xD4, 0x4C, 0x01, 0xC0,
    ];
    let Some(u) = usage_of(&code) else { return };
    assert_eq!(u.pot_port(), Some(1), "{u:?}");
}

#[test]
fn light_pen() {
    // LDA $D013 : JMP $C000
    let Some(u) = usage_of(&[0xAD, 0x13, 0xD0, 0x4C, 0x00, 0xC0]) else {
        return;
    };
    assert!(u.light_pen(), "{u:?}");
}

#[test]
fn basic_peek_counts() {
    let Some(mut m) = booted() else { return };
    assert!(m.type_text("10 A=PEEK(56320):GOTO10\rRUN\r", 20_000_000));
    m.run_cycles(5 * FRAME);
    let u = sample(&mut m);
    assert_eq!(u.joy_port(), Some(1), "{u:?}");
}

#[test]
fn probing_does_not_change_the_run() {
    let Some(mut a) = booted() else { return };
    for (i, &b) in [0xAD, 0x00, 0xDC, 0xEE, 0x20, 0xD0, 0x4C, 0x00, 0xC0]
        .iter()
        .enumerate()
    {
        a.bus.ram[0xC000 + i] = b;
    }
    a.cpu.set_pc(0xC000);
    let mut b = a.clone();
    let mut p = Probe::new();
    let mut n = 0;
    while n < 20 * FRAME {
        n += p.run(&mut b, 20 * FRAME - n);
    }
    // Reference: the same ticks without the probe (`run_cycles` keeps lazy chip
    // state in other steps, which savestates store verbatim).
    for _ in 0..20 * FRAME {
        a.tick();
    }
    assert_eq!(a.save_state(), b.save_state());
}
