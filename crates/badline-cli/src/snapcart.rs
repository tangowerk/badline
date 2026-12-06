//! Snapshot cartridge (#58): the running machine's memory and chip registers as a
//! startable EasyFlash CRT. Plugged into a C64 (badline, another emulator, an
//! EasyFlash 3 or an Ultimate), it restores 64K RAM, colour RAM, VIC, SID, CIAs
//! and the CPU, switches itself off and continues the program.
//!
//! The restore code is `assets/snapcart/snapcart.asm` (bank 0 ROMH, Ultimax boot).
//! Not restored: the drives (a program that loads more later needs its disk in the
//! same state), the datasette, internal chip states that no register reaches (SID
//! envelope and oscillator phase, the VIC's raster position, CIA timer phase), and
//! up to 23 bytes of the stack page below the stack pointer (RTI frame + stub).

use badline_core::c64::C64;
use badline_core::machine::Machine;
use badline_core::media::crt::{Chip, ChipKind, Crt};

const CODE: &[u8; 0x2000] = include_bytes!("../assets/snapcart/snapcart.bin");

/// Offsets in the data block (bank 0 ROML), as in snapcart.asm.
const COLOR: usize = 0x000;
const VIC: usize = 0x400;
const SID: usize = 0x440;
const CIA1: usize = 0x460;
const CIA2: usize = 0x480;
const FINAL_S: usize = 0x4A0;
const STUB: usize = 0x4A1;

/// Runs the machine to the next instruction boundary (where the CPU state is
/// complete) – call before [`build`].
pub fn settle(c64: &mut C64) {
    if !c64.cpu.at_instruction_boundary() {
        c64.step();
    }
}

fn cia_block(c: &badline_core::c64::cia::Cia, now: u64) -> [u8; 32] {
    let mut d = [0u8; 32];
    let peek = |r: u8| c.peek_at(r, now);
    d[0] = c.pra;
    d[1] = c.prb;
    d[2] = c.ddra;
    d[3] = c.ddrb;
    d[4] = peek(4);
    d[5] = peek(5);
    d[6] = c.ta.latch as u8;
    d[7] = (c.ta.latch >> 8) as u8;
    d[8] = peek(6);
    d[9] = peek(7);
    d[10] = c.tb.latch as u8;
    d[11] = (c.tb.latch >> 8) as u8;
    d[12] = c.ta.cr;
    d[13] = c.tb.cr;
    d[14] = c.imr;
    d[15..19].copy_from_slice(&c.tod.time);
    d
}

/// The snapshot as an EasyFlash CRT image. The CPU must be at an instruction
/// boundary ([`settle`]).
pub fn build(c64: &C64, name: &str) -> Result<Vec<u8>, String> {
    let cpu = &c64.cpu;
    if !cpu.at_instruction_boundary() {
        return Err("the CPU is inside an instruction".into());
    }
    let s = cpu.s;
    // Stub (20 bytes) + RTI frame (3) below the stack pointer, without wrapping.
    if s < 22 {
        return Err(format!(
            "the stack is nearly full (S = ${s:02X}) – no room for the restart code"
        ));
    }
    let mut ram = c64.bus.ram.to_vec();
    let page = |a: u8| 0x100 | a as usize;
    ram[page(s)] = (cpu.pc >> 8) as u8;
    ram[page(s - 1)] = cpu.pc as u8;
    ram[page(s - 2)] = cpu.p;
    let stub_at = page(s - 22);
    let port = &c64.bus.port;
    let stub = [
        0xA9, 0x04, 0x8D, 0x02, 0xDE, // cartridge off
        0xA9, port.ddr, 0x85, 0x00, // 6510 port
        0xA9, port.data, 0x85, 0x01, //
        0xA9, cpu.a, 0xA2, cpu.x, 0xA0, cpu.y, //
        0x40,  // RTI
    ];
    ram[stub_at..stub_at + stub.len()].copy_from_slice(&stub);

    let now = c64.bus.now;
    let mut data = vec![0xFFu8; 0x2000];
    data[COLOR..COLOR + 0x400].copy_from_slice(&c64.bus.color[..]);
    data[VIC..VIC + 0x2F].copy_from_slice(&c64.bus.vic.regs[..0x2F]);
    data[SID..SID + 25].copy_from_slice(&c64.bus.sid.regs());
    data[CIA1..CIA1 + 32].copy_from_slice(&cia_block(&c64.bus.cia1, now));
    data[CIA2..CIA2 + 32].copy_from_slice(&cia_block(&c64.bus.cia2, now));
    data[FINAL_S] = s - 3;
    data[STUB] = stub_at as u8;
    data[STUB + 1] = (stub_at >> 8) as u8;

    let chip = |bank: u16, load: u16, d: &[u8]| Chip {
        kind: ChipKind::Flash,
        bank,
        load,
        data: d.to_vec(),
    };
    let mut chips = vec![chip(0, 0x8000, &data), chip(0, 0xA000, CODE)];
    for b in 0..4u16 {
        let base = b as usize * 0x4000;
        chips.push(chip(b + 1, 0x8000, &ram[base..base + 0x2000]));
        chips.push(chip(b + 1, 0xA000, &ram[base + 0x2000..base + 0x4000]));
    }
    let crt = Crt {
        version: 0x0100,
        hw_type: 32,
        hw_subtype: 0,
        exrom: true,
        game: false,
        name: name.chars().take(32).collect(),
        chips,
    };
    Ok(crt.to_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn code_is_the_assembled_rom() {
        // Reset vector into the ROMH bank at $E000.
        let reset = u16::from_le_bytes([CODE[0x1FFC], CODE[0x1FFD]]);
        assert_eq!(reset, 0xE000);
    }
}
