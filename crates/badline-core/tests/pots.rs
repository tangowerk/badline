//! POT inputs (M6d S2/S3): devices in the control ports, the CIA1 PA6/PA7 port switch
//! and the 512-cycle measurement period of the SID (trip-time model measured on the U64
//! with KC's paddles and 1351, `xtask/probes/pot-phase.asm`).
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
    // 64 + 2 × (position mod 64)
    assert_eq!(pots(&mut m), (76, 190));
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

/// Run until the SID's POT grid is at count value `k` (cycle 256 + k of a period).
fn to_count(m: &mut C64, k: u64) {
    let now = m.bus.now;
    let target = (now / 512 + 1) * 512 + 256 + k;
    m.run_cycles(target - now);
}

#[test]
fn switch_mid_count_trips_at_once_and_new_counts_land_at_the_trip() {
    let Some(mut m) = parked() else { return };
    // port 1: paddle B at 0; port 2: 1351 with POTY = 132
    m.set_port_device(
        0,
        PotDevice::Paddles {
            pos: [255, 0],
            fire: [false; 2],
        },
    );
    m.set_port_device(
        1,
        PotDevice::Mouse1351 {
            x: 0,
            y: 34,
            left: false,
            right: false,
        },
    );
    select(&mut m, 0x80);
    m.run_cycles(1100);
    assert_eq!(pots(&mut m).1, 132);
    // U64 (phase probe): switching to a 0 line at count 82, before the 1351 tripped at
    // 132, makes the register read 82 right away …
    to_count(&mut m, 82);
    select(&mut m, 0x40);
    m.run_cycles(20);
    assert_eq!(pots(&mut m).1, 82);
    // … and 0 from the next count start on
    to_count(&mut m, 0);
    m.run_cycles(4);
    assert_eq!(pots(&mut m).1, 0);
    // back to the 1351 in the next discharge half (period cycle 48): still 0 until
    // count 132 of the next count
    m.run_cycles(300);
    select(&mut m, 0x80);
    m.run_cycles(256 + 120 - 48);
    assert_eq!(pots(&mut m).1, 0);
    m.run_cycles(20);
    assert_eq!(pots(&mut m).1, 132);
    // switching away after the trip changes nothing until the next count
    select(&mut m, 0x40);
    m.run_cycles(50);
    assert_eq!(pots(&mut m).1, 132);
}

#[test]
fn saturated_device_is_open_in_parallel() {
    let Some(mut m) = parked() else { return };
    m.set_port_device(
        0,
        PotDevice::Paddles {
            pos: [1, 255],
            fire: [false; 2],
        },
    );
    m.set_port_device(
        1,
        PotDevice::Koala {
            x: 157,
            y: 146,
            left: false,
            right: false,
        },
    );
    select(&mut m, 0xC0);
    m.run_cycles(1100);
    // U64: paddle B at 255 ∥ 1351 at 146 reads 146
    assert_eq!(pots(&mut m), (1, 146));
}

#[test]
fn joystick_extra_buttons_pull_the_pot_lines() {
    let Some(mut m) = parked() else { return };
    m.set_port_device(
        1,
        PotDevice::Buttons {
            pressed: [true, false],
        },
    );
    select(&mut m, 0x80);
    m.run_cycles(1100);
    assert_eq!(pots(&mut m), (0x00, 0xFF), "2nd fire on POTX");
    m.set_port_device(
        1,
        PotDevice::Buttons {
            pressed: [false, true],
        },
    );
    m.run_cycles(1100);
    assert_eq!(pots(&mut m), (0xFF, 0x00), "3rd fire on POTY");
    // no joystick line is touched (port 2 = CIA1 PA0-4, input pins high)
    m.bus.write(0xDC02, 0x00);
    assert_eq!(m.bus.read(0xDC00) & 0x1F, 0x1F);
}
