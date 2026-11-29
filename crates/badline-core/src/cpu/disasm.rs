//! Minimal 6502 disassembler (VICE-monitor-like syntax).

use super::table::{Mode, OPCODES, Op};

/// Instruction length in bytes for an opcode.
pub fn length(opcode: u8) -> u16 {
    let (op, mode) = OPCODES[opcode as usize];
    match mode {
        Mode::Imp => 1,
        Mode::Imm | Mode::Zp | Mode::ZpX | Mode::ZpY | Mode::IndX | Mode::IndY | Mode::Rel => 2,
        Mode::Abs | Mode::AbsX | Mode::AbsY => 3,
        Mode::Special => match op {
            Op::Jmp | Op::JmpInd | Op::Jsr => 3,
            _ => 1,
        },
    }
}

/// Disassemble the instruction at `pc`, reading bytes through `peek`.
/// Returns the text and the instruction length.
pub fn disassemble(pc: u16, mut peek: impl FnMut(u16) -> u8) -> (String, u16) {
    let opcode = peek(pc);
    let (op, mode) = OPCODES[opcode as usize];
    let len = length(opcode);
    let b1 = peek(pc.wrapping_add(1));
    let b2 = peek(pc.wrapping_add(2));
    let w = u16::from_le_bytes([b1, b2]);
    let mnem = if op == Op::Branch {
        ["BPL", "BMI", "BVC", "BVS", "BCC", "BCS", "BNE", "BEQ"][(opcode >> 5) as usize]
    } else {
        op.mnemonic()
    };
    let operand = match mode {
        Mode::Imp => match op {
            Op::Asl | Op::Lsr | Op::Rol | Op::Ror => " A".to_string(),
            _ => String::new(),
        },
        Mode::Imm => format!(" #${b1:02X}"),
        Mode::Zp => format!(" ${b1:02X}"),
        Mode::ZpX => format!(" ${b1:02X},X"),
        Mode::ZpY => format!(" ${b1:02X},Y"),
        Mode::Abs => format!(" ${w:04X}"),
        Mode::AbsX => format!(" ${w:04X},X"),
        Mode::AbsY => format!(" ${w:04X},Y"),
        Mode::IndX => format!(" (${b1:02X},X)"),
        Mode::IndY => format!(" (${b1:02X}),Y"),
        Mode::Rel => format!(" ${:04X}", pc.wrapping_add(2).wrapping_add(b1 as i8 as u16)),
        Mode::Special => match op {
            Op::Jmp | Op::Jsr => format!(" ${w:04X}"),
            Op::JmpInd => format!(" (${w:04X})"),
            _ => String::new(),
        },
    };
    let bytes: Vec<String> = (0..len)
        .map(|i| format!("{:02X}", peek(pc.wrapping_add(i))))
        .collect();
    (format!("{:<8} {mnem}{operand}", bytes.join(" ")), len)
}
