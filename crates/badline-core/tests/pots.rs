//! POT inputs (M6d S2): devices in the control ports, the CIA1 PA6/PA7 port switch and
//! the 512-cycle measurement period of the SID (datasheet model – verify on the U64).
//! Needs the original ROMs (see `c64_boot.rs`); skipped otherwise.

mod common;

use badline_core::c64::C64;
use badline_core::c64::input::PotDevice;
use badline_core::cpu::Bus;
use common::load_roms;

/// Booted machine parked in `SEI; JMP *` (no KERNAL keyboard scan touching $DC00).
fn parked() -> Option<C64> {
    let mut m = C64::new(load_roms()?);
    assert!(m.run_until_ready(5_000_000));
    m.load_prg(&[0x00, 0xC0, 0x78, 0x4C, 0x01, 0xC0]).unwrap();
    m.cpu.set_pc(0xC000);
    m.run_cycles(100);
    // PA6/PA7 outputs, both ports deselected
    m.bus.write(0xDC02, 0xC0);
    m.bus.write(0xDC00, 0x00);
    Some(m)
}

fn select(m: &mut C64, pa: u8) {
    m.bus.write(0xDC00, pa);
}

fn pots(m: &mut C64) -> (u8, u8) {
    (m.bus.read(0xD419), m.bus.read(0xD41A))
}

#[test]
fn paddles_follow_the_port_switch_after_a_period() {
    let Some(mut m) = parked() else { return };
    m.run_cycles(1100);
    assert_eq!(pots(&mut m), (0xFF, 0xFF), "nothing selected");
    m.set_port_device(
        0,
        PotDevice::Paddles {
            pos: [100, 200],
            fire: [false; 2],
        },
    );
    select(&mut m, 0x40);
    assert_eq!(
        pots(&mut m),
        (0xFF, 0xFF),
        "old value right after the switch"
    );
    m.run_cycles(1100);
    assert_eq!(pots(&mut m), (100, 200));
    // port 2 (nothing there): back to open lines
    select(&mut m, 0x80);
    m.run_cycles(1100);
    assert_eq!(pots(&mut m), (0xFF, 0xFF));
    // both ports with paddles: parallel lines
    m.set_port_device(
        1,
        PotDevice::Paddles {
            pos: [100, 50],
            fire: [false; 2],
        },
    );
    select(&mut m, 0xC0);
    m.run_cycles(1100);
    assert_eq!(pots(&mut m), (50, 40));
}

#[test]
fn mouse_and_buttons() {
    let Some(mut m) = parked() else { return };
    m.set_port_device(
        1,
        PotDevice::Mouse1351 {
            x: 0,
            y: 0,
            left: false,
            right: true,
        },
    );
    m.move_mouse(1, 70, -1);
    select(&mut m, 0x80);
    m.run_cycles(1100);
    // position mod 64 in bits 1-6
    assert_eq!(pots(&mut m), (12, 126));
    // right button = Up of port 2 (CIA1 PA0)
    assert_eq!(m.bus.read(0xDC00) & 0x01, 0);
    m.set_port_device(
        0,
        PotDevice::Paddles {
            pos: [0, 0],
            fire: [true, false],
        },
    );
    // paddle A fire = Left of port 1 (CIA1 PB2)
    assert_eq!(m.bus.read(0xDC01) & 0x0C, 0x08);
}
