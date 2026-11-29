//! NMOS 6502/6510 opcode matrix, including all undocumented opcodes.

/// Operation performed by an opcode.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Op {
    // Loads / stores
    Lda,
    Ldx,
    Ldy,
    Lax,
    Sta,
    Stx,
    Sty,
    Sax,
    // ALU (read)
    Adc,
    Sbc,
    And,
    Ora,
    Eor,
    Cmp,
    Cpx,
    Cpy,
    Bit,
    Nop,
    Anc,
    Alr,
    Arr,
    Ane,
    Lxa,
    Sbx,
    Las,
    // Unstable stores
    Sha,
    Shx,
    Shy,
    Tas,
    // Read-modify-write
    Asl,
    Lsr,
    Rol,
    Ror,
    Inc,
    Dec,
    Slo,
    Rla,
    Sre,
    Rra,
    Dcp,
    Isc,
    // Implied
    Tax,
    Txa,
    Tay,
    Tya,
    Tsx,
    Txs,
    Inx,
    Iny,
    Dex,
    Dey,
    Clc,
    Sec,
    Cli,
    Sei,
    Clv,
    Cld,
    Sed,
    // Control flow / stack
    Branch,
    Jmp,
    JmpInd,
    Jsr,
    Rts,
    Rti,
    Brk,
    Pha,
    Php,
    Pla,
    Plp,
    Jam,
}

/// Addressing mode of an opcode. `Imp` also covers accumulator mode.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Imp,
    Imm,
    Zp,
    ZpX,
    ZpY,
    Abs,
    AbsX,
    AbsY,
    IndX,
    IndY,
    Rel,
    /// Mode is implied by the operation (JMP, JSR, RTS, RTI, BRK, stack ops, JAM).
    Special,
}

/// Bus access class of an operation on its effective address.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Access {
    Read,
    Write,
    Rmw,
}

impl Op {
    pub const fn access(self) -> Access {
        use Op::*;
        match self {
            Sta | Stx | Sty | Sax | Sha | Shx | Shy | Tas => Access::Write,
            Asl | Lsr | Rol | Ror | Inc | Dec | Slo | Rla | Sre | Rra | Dcp | Isc => Access::Rmw,
            _ => Access::Read,
        }
    }

    pub const fn mnemonic(self) -> &'static str {
        use Op::*;
        match self {
            Lda => "LDA",
            Ldx => "LDX",
            Ldy => "LDY",
            Lax => "LAX",
            Sta => "STA",
            Stx => "STX",
            Sty => "STY",
            Sax => "SAX",
            Adc => "ADC",
            Sbc => "SBC",
            And => "AND",
            Ora => "ORA",
            Eor => "EOR",
            Cmp => "CMP",
            Cpx => "CPX",
            Cpy => "CPY",
            Bit => "BIT",
            Nop => "NOP",
            Anc => "ANC",
            Alr => "ALR",
            Arr => "ARR",
            Ane => "ANE",
            Lxa => "LXA",
            Sbx => "SBX",
            Las => "LAS",
            Sha => "SHA",
            Shx => "SHX",
            Shy => "SHY",
            Tas => "TAS",
            Asl => "ASL",
            Lsr => "LSR",
            Rol => "ROL",
            Ror => "ROR",
            Inc => "INC",
            Dec => "DEC",
            Slo => "SLO",
            Rla => "RLA",
            Sre => "SRE",
            Rra => "RRA",
            Dcp => "DCP",
            Isc => "ISC",
            Tax => "TAX",
            Txa => "TXA",
            Tay => "TAY",
            Tya => "TYA",
            Tsx => "TSX",
            Txs => "TXS",
            Inx => "INX",
            Iny => "INY",
            Dex => "DEX",
            Dey => "DEY",
            Clc => "CLC",
            Sec => "SEC",
            Cli => "CLI",
            Sei => "SEI",
            Clv => "CLV",
            Cld => "CLD",
            Sed => "SED",
            Branch => "B??",
            Jmp | JmpInd => "JMP",
            Jsr => "JSR",
            Rts => "RTS",
            Rti => "RTI",
            Brk => "BRK",
            Pha => "PHA",
            Php => "PHP",
            Pla => "PLA",
            Plp => "PLP",
            Jam => "JAM",
        }
    }
}

use Mode::*;
use Op::*;

/// Opcode matrix, indexed by opcode byte.
#[rustfmt::skip]
pub static OPCODES: [(Op, Mode); 256] = [
    // 0x00
    (Brk, Special), (Ora, IndX), (Jam, Special), (Slo, IndX), (Nop, Zp),  (Ora, Zp),  (Asl, Zp),  (Slo, Zp),
    (Php, Special), (Ora, Imm),  (Asl, Imp),     (Anc, Imm),  (Nop, Abs), (Ora, Abs), (Asl, Abs), (Slo, Abs),
    // 0x10
    (Branch, Rel),  (Ora, IndY), (Jam, Special), (Slo, IndY), (Nop, ZpX), (Ora, ZpX), (Asl, ZpX), (Slo, ZpX),
    (Clc, Imp),     (Ora, AbsY), (Nop, Imp),     (Slo, AbsY), (Nop, AbsX),(Ora, AbsX),(Asl, AbsX),(Slo, AbsX),
    // 0x20
    (Jsr, Special), (And, IndX), (Jam, Special), (Rla, IndX), (Bit, Zp),  (And, Zp),  (Rol, Zp),  (Rla, Zp),
    (Plp, Special), (And, Imm),  (Rol, Imp),     (Anc, Imm),  (Bit, Abs), (And, Abs), (Rol, Abs), (Rla, Abs),
    // 0x30
    (Branch, Rel),  (And, IndY), (Jam, Special), (Rla, IndY), (Nop, ZpX), (And, ZpX), (Rol, ZpX), (Rla, ZpX),
    (Sec, Imp),     (And, AbsY), (Nop, Imp),     (Rla, AbsY), (Nop, AbsX),(And, AbsX),(Rol, AbsX),(Rla, AbsX),
    // 0x40
    (Rti, Special), (Eor, IndX), (Jam, Special), (Sre, IndX), (Nop, Zp),  (Eor, Zp),  (Lsr, Zp),  (Sre, Zp),
    (Pha, Special), (Eor, Imm),  (Lsr, Imp),     (Alr, Imm),  (Jmp, Special),(Eor, Abs),(Lsr, Abs),(Sre, Abs),
    // 0x50
    (Branch, Rel),  (Eor, IndY), (Jam, Special), (Sre, IndY), (Nop, ZpX), (Eor, ZpX), (Lsr, ZpX), (Sre, ZpX),
    (Cli, Imp),     (Eor, AbsY), (Nop, Imp),     (Sre, AbsY), (Nop, AbsX),(Eor, AbsX),(Lsr, AbsX),(Sre, AbsX),
    // 0x60
    (Rts, Special), (Adc, IndX), (Jam, Special), (Rra, IndX), (Nop, Zp),  (Adc, Zp),  (Ror, Zp),  (Rra, Zp),
    (Pla, Special), (Adc, Imm),  (Ror, Imp),     (Arr, Imm),  (JmpInd, Special),(Adc, Abs),(Ror, Abs),(Rra, Abs),
    // 0x70
    (Branch, Rel),  (Adc, IndY), (Jam, Special), (Rra, IndY), (Nop, ZpX), (Adc, ZpX), (Ror, ZpX), (Rra, ZpX),
    (Sei, Imp),     (Adc, AbsY), (Nop, Imp),     (Rra, AbsY), (Nop, AbsX),(Adc, AbsX),(Ror, AbsX),(Rra, AbsX),
    // 0x80
    (Nop, Imm),     (Sta, IndX), (Nop, Imm),     (Sax, IndX), (Sty, Zp),  (Sta, Zp),  (Stx, Zp),  (Sax, Zp),
    (Dey, Imp),     (Nop, Imm),  (Txa, Imp),     (Ane, Imm),  (Sty, Abs), (Sta, Abs), (Stx, Abs), (Sax, Abs),
    // 0x90
    (Branch, Rel),  (Sta, IndY), (Jam, Special), (Sha, IndY), (Sty, ZpX), (Sta, ZpX), (Stx, ZpY), (Sax, ZpY),
    (Tya, Imp),     (Sta, AbsY), (Txs, Imp),     (Tas, AbsY), (Shy, AbsX),(Sta, AbsX),(Shx, AbsY),(Sha, AbsY),
    // 0xA0
    (Ldy, Imm),     (Lda, IndX), (Ldx, Imm),     (Lax, IndX), (Ldy, Zp),  (Lda, Zp),  (Ldx, Zp),  (Lax, Zp),
    (Tay, Imp),     (Lda, Imm),  (Tax, Imp),     (Lxa, Imm),  (Ldy, Abs), (Lda, Abs), (Ldx, Abs), (Lax, Abs),
    // 0xB0
    (Branch, Rel),  (Lda, IndY), (Jam, Special), (Lax, IndY), (Ldy, ZpX), (Lda, ZpX), (Ldx, ZpY), (Lax, ZpY),
    (Clv, Imp),     (Lda, AbsY), (Tsx, Imp),     (Las, AbsY), (Ldy, AbsX),(Lda, AbsX),(Ldx, AbsY),(Lax, AbsY),
    // 0xC0
    (Cpy, Imm),     (Cmp, IndX), (Nop, Imm),     (Dcp, IndX), (Cpy, Zp),  (Cmp, Zp),  (Dec, Zp),  (Dcp, Zp),
    (Iny, Imp),     (Cmp, Imm),  (Dex, Imp),     (Sbx, Imm),  (Cpy, Abs), (Cmp, Abs), (Dec, Abs), (Dcp, Abs),
    // 0xD0
    (Branch, Rel),  (Cmp, IndY), (Jam, Special), (Dcp, IndY), (Nop, ZpX), (Cmp, ZpX), (Dec, ZpX), (Dcp, ZpX),
    (Cld, Imp),     (Cmp, AbsY), (Nop, Imp),     (Dcp, AbsY), (Nop, AbsX),(Cmp, AbsX),(Dec, AbsX),(Dcp, AbsX),
    // 0xE0
    (Cpx, Imm),     (Sbc, IndX), (Nop, Imm),     (Isc, IndX), (Cpx, Zp),  (Sbc, Zp),  (Inc, Zp),  (Isc, Zp),
    (Inx, Imp),     (Sbc, Imm),  (Nop, Imp),     (Sbc, Imm),  (Cpx, Abs), (Sbc, Abs), (Inc, Abs), (Isc, Abs),
    // 0xF0
    (Branch, Rel),  (Sbc, IndY), (Jam, Special), (Isc, IndY), (Nop, ZpX), (Sbc, ZpX), (Inc, ZpX), (Isc, ZpX),
    (Sed, Imp),     (Sbc, AbsY), (Nop, Imp),     (Isc, AbsY), (Nop, AbsX),(Sbc, AbsX),(Inc, AbsX),(Isc, AbsX),
];
