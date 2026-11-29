//! Interrupt timing (not covered by SingleStepTests).
//! Expected behaviour per 64doc / visual6502 observations.

use badline_core::cpu::flags;
use badline_core::machine::BareMachine;

/// Program at $0200, IRQ/BRK vector -> $0300, NMI vector -> $0380, reset vector -> $0200.
fn machine(prog: &[u8]) -> BareMachine {
    let mut m = BareMachine::new();
    m.load(0x0200, prog);
    m.load(0xFFFA, &[0x80, 0x03, 0x00, 0x02, 0x00, 0x03]);
    m.load(0x0300, &[0xEA; 16]);
    m.load(0x0380, &[0xEA; 16]);
    m.cpu.set_pc(0x0200);
    m.cpu.s = 0xFF;
    m
}

#[test]
fn reset_sequence_takes_7_cycles_and_loads_vector() {
    let mut m = machine(&[0xEA]);
    m.cpu = badline_core::cpu::Cpu::new();
    for _ in 0..7 {
        m.tick();
    }
    assert!(m.cpu.at_instruction_boundary());
    assert_eq!(m.cpu.pc, 0x0200);
    assert_eq!(m.cpu.s, 0xFD);
    assert_ne!(m.cpu.p & flags::I, 0);
}

#[test]
fn irq_is_taken_after_current_instruction_and_takes_7_cycles() {
    let mut m = machine(&[0x58, 0xEA, 0xEA, 0xEA]); // CLI; NOP; NOP
    m.step(); // CLI
    m.cpu.irq = true;
    m.step(); // NOP (CLI latency: IRQ polled during this NOP)
    assert_eq!(m.cpu.pc, 0x0202);
    let c = m.step(); // interrupt sequence
    assert_eq!(c, 7);
    assert_eq!(m.cpu.pc, 0x0300);
    assert_eq!(m.bus.mem[0x01FD] & flags::B, 0, "B must be clear for IRQ");
    assert_eq!(
        u16::from_le_bytes([m.bus.mem[0x01FE], m.bus.mem[0x01FF]]),
        0x0202
    );
}

#[test]
fn cli_delays_irq_by_one_instruction() {
    // IRQ already asserted while I is set: CLI's own poll sees I=1, so the next
    // instruction still executes before the interrupt.
    let mut m = machine(&[0x58, 0xEA, 0xEA]);
    m.cpu.p |= flags::I;
    m.cpu.irq = true;
    m.step(); // CLI
    assert_eq!(m.cpu.pc, 0x0201);
    m.step(); // NOP executes
    assert_eq!(m.cpu.pc, 0x0202);
    m.step(); // IRQ
    assert_eq!(m.cpu.pc, 0x0300);
}

#[test]
fn sei_still_allows_one_pending_irq() {
    let mut m = machine(&[0x78, 0xEA]);
    m.cpu.p &= !flags::I;
    m.cpu.irq = true;
    m.step(); // SEI – poll happened before I was set
    m.step(); // IRQ taken
    assert_eq!(m.cpu.pc, 0x0300);
    assert_ne!(m.bus.mem[0x01FD] & flags::I, 0, "pushed P has I set");
}

#[test]
fn taken_branch_without_page_cross_delays_irq() {
    // BNE +0 (taken, no page cross). IRQ asserted at the start of the branch's 2nd cycle
    // is not seen by the branch; one more instruction executes first.
    let mut m = machine(&[0xD0, 0x00, 0xEA, 0xEA]);
    m.cpu.p &= !(flags::I | flags::Z);
    m.tick(); // T1 fetch
    m.cpu.irq = true;
    m.tick(); // T2
    m.tick(); // T3 (last)
    assert_eq!(m.cpu.pc, 0x0202);
    m.step(); // NOP still executes
    assert_eq!(m.cpu.pc, 0x0203);
    m.step();
    assert_eq!(m.cpu.pc, 0x0300);
}

#[test]
fn nmi_is_edge_triggered() {
    let mut m = machine(&[0xEA, 0xEA, 0xEA, 0xEA]);
    m.cpu.nmi = true;
    m.step(); // NOP
    m.step(); // NMI
    assert_eq!(m.cpu.pc, 0x0380);
    m.step(); // handler NOP – line still asserted, no retrigger
    assert_eq!(m.cpu.pc, 0x0381);
}

#[test]
fn nmi_hijacks_brk() {
    // NMI edge during BRK's push cycles: BRK pushes B=1 but vectors through $FFFA.
    let mut m = machine(&[0x00, 0x00]);
    m.cpu.p &= !flags::I;
    m.tick(); // T1
    m.tick(); // T2
    m.cpu.nmi = true;
    for _ in 0..5 {
        m.tick();
    }
    assert_eq!(m.cpu.pc, 0x0380);
    assert_ne!(m.bus.mem[0x01FD] & flags::B, 0);
}

#[test]
fn rdy_low_stalls_reads_but_not_writes() {
    // STA $10 (3 cycles: read, read, write).
    let mut m = machine(&[0x85, 0x10]);
    m.cpu.a = 0x42;
    m.tick();
    m.tick();
    m.cpu.rdy = false;
    m.tick(); // write cycle proceeds
    assert_eq!(m.bus.mem[0x10], 0x42);
    assert!(m.cpu.at_instruction_boundary());
    m.tick(); // opcode fetch (read) stalls
    assert_eq!(m.cpu.pc, 0x0202);
    m.cpu.rdy = true;
    m.tick();
    assert_eq!(m.cpu.pc, 0x0203);
}
