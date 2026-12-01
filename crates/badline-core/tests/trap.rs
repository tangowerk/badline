//! `Machine::run` trap detection on a C64 with interrupts (needs the stock ROMs).

mod common;

use badline_core::c64::C64;
use badline_core::machine::{Machine, StopReason};
use common::load_roms;

/// A `BNE *` wait loop that a CIA timer IRQ patches ~30000 cycles later is no trap;
/// the `JMP *` behind it is.
#[test]
fn wait_loop_patched_by_an_irq_is_no_trap() {
    let Some(roms) = load_roms() else { return };
    let mut m = C64::new(roms);
    assert!(m.run_until_ready(5_000_000));
    #[rustfmt::skip]
    let code = [
        0x78,                         // $C000 SEI
        0xA9, 0x2F, 0x8D, 0x14, 0x03, // LDA #<handler, STA $0314
        0xA9, 0xC0, 0x8D, 0x15, 0x03, // LDA #>handler, STA $0315
        0xA9, 0x7F, 0x8D, 0x0D, 0xDC, // LDA #$7F, STA $DC0D (all CIA1 IRQs off)
        0xAD, 0x0D, 0xDC,             // LDA $DC0D
        0xA9, 0x30, 0x8D, 0x04, 0xDC, // timer A = $7530 (30000)
        0xA9, 0x75, 0x8D, 0x05, 0xDC,
        0xA9, 0x81, 0x8D, 0x0D, 0xDC, // TA IRQ on
        0xA9, 0x19, 0x8D, 0x0E, 0xDC, // start, one-shot, force load
        0xA9, 0x01,                   // LDA #1 (Z clear)
        0x58,                         // CLI
        0xD0, 0xFE,                   // $C02A BNE $C02A
        0x4C, 0x2C, 0xC0,             // $C02C JMP $C02C
        0xAD, 0x0D, 0xDC,             // $C02F handler: LDA $DC0D (acknowledge)
        0xA9, 0x00, 0x8D, 0x2B, 0xC0, // LDA #0, STA $C02B (branch falls through)
        0x4C, 0x81, 0xEA,             // JMP $EA81 (KERNAL: restore registers, RTI)
    ];
    m.load(0xC000, &code);
    m.cpu.set_pc(0xC000);
    assert_eq!(m.run(2_000_000), StopReason::Trap(0xC02C));
}
