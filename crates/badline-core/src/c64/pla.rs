//! PLA (906114-01) address decoding for CPU accesses.
//!
//! The mode is formed from the 6510 port lines LORAM/HIRAM/CHAREN and the cartridge
//! lines GAME/EXROM (all active low on the real chip; here `true` = high level).
//! Derived from the published PLA logic equations ("The C64 PLA Dissected",
//! T. Giesel) and the C64 bank switching tables (Codebase64 / C64 PRG).
//! ROMs are selected only for reads; writes "under" a ROM go to RAM.

/// What a CPU access in a 4 KiB page is routed to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Target {
    Ram,
    Basic,
    Kernal,
    Char,
    Io,
    /// Cartridge ROML ($8000-$9FFF).
    RomL,
    /// Cartridge ROMH ($A000-$BFFF, or $E000-$FFFF in Ultimax mode).
    RomH,
    /// Nothing drives the bus (Ultimax gaps): reads see open bus, writes vanish.
    Open,
    /// Writes only: RAM, with the cartridge's ROML (or ROMH) selected as well – the
    /// PLA's ROML/ROMH terms have no R/W input in 8K/16K mode, so a cartridge with RAM
    /// or flash sees the write (aracidtest, VICE `C64/carts` readme "writeram").
    RamRomL,
    RamRomH,
}

/// Input lines of the PLA relevant for CPU accesses (`true` = high).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Lines {
    pub loram: bool,
    pub hiram: bool,
    pub charen: bool,
    pub game: bool,
    pub exrom: bool,
}

impl Lines {
    /// Mode number as in the usual bank switching tables:
    /// bit 4 EXROM, bit 3 GAME, bit 2 CHAREN, bit 1 HIRAM, bit 0 LORAM.
    pub fn mode(self) -> u8 {
        (self.exrom as u8) << 4
            | (self.game as u8) << 3
            | (self.charen as u8) << 2
            | (self.hiram as u8) << 1
            | self.loram as u8
    }

    pub fn from_mode(mode: u8) -> Self {
        Lines {
            loram: mode & 1 != 0,
            hiram: mode & 2 != 0,
            charen: mode & 4 != 0,
            game: mode & 8 != 0,
            exrom: mode & 16 != 0,
        }
    }

    pub fn ultimax(self) -> bool {
        self.exrom && !self.game
    }
}

/// Per-4K-page routing tables for reads and writes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Map {
    pub read: [Target; 16],
    pub write: [Target; 16],
}

/// Compute the routing for one PLA mode.
pub fn decode(l: Lines) -> Map {
    use Target::*;
    let mut read = [Ram; 16];
    let mut write = [Ram; 16];

    if l.ultimax() {
        // Ultimax: only $0000-$0FFF RAM, cartridge ROML/ROMH, I/O; the rest is open.
        // ROML/ROMH are selected for writes too (no R/W term), RAM is not.
        for p in 1..16 {
            read[p] = Open;
            write[p] = Open;
        }
        read[0x8] = RomL;
        read[0x9] = RomL;
        write[0x8] = RomL;
        write[0x9] = RomL;
        read[0xD] = Io;
        write[0xD] = Io;
        for p in 0xE..=0xF {
            read[p] = RomH;
            write[p] = RomH;
        }
        return Map { read, write };
    }

    let (lo, hi) = (l.loram, l.hiram);
    let cart16 = !l.exrom && !l.game;

    // $8000-$9FFF: ROML when a cartridge pulls EXROM low and LORAM & HIRAM are set.
    if !l.exrom && lo && hi {
        read[0x8] = RomL;
        read[0x9] = RomL;
        write[0x8] = RamRomL;
        write[0x9] = RamRomL;
    }
    // $A000-$BFFF: BASIC (GAME high) or ROMH (16K cartridge).
    if l.game && lo && hi {
        read[0xA] = Basic;
        read[0xB] = Basic;
    } else if cart16 && hi {
        read[0xA] = RomH;
        read[0xB] = RomH;
        write[0xA] = RamRomH;
        write[0xB] = RamRomH;
    }
    // $D000-$DFFF: I/O when CHAREN and (LORAM or HIRAM) – also with a 16K cartridge
    // (mode 5: LORAM, CHAREN, no HIRAM = I/O, the PLA's I/O terms don't depend on
    // GAME there); character ROM when not CHAREN and (LORAM or HIRAM), but with a 16K
    // cartridge only with HIRAM (PLA equations, Giesel).
    if l.charen && (lo || hi) {
        read[0xD] = Io;
        write[0xD] = Io;
    } else if !l.charen && (hi || (lo && l.game)) {
        read[0xD] = Char;
    }
    // $E000-$FFFF: KERNAL.
    if hi {
        read[0xE] = Kernal;
        read[0xF] = Kernal;
    }
    Map { read, write }
}

crate::unit_enum!(Target {
    Ram,
    Basic,
    Kernal,
    Char,
    Io,
    RomL,
    RomH,
    Open,
    RamRomL,
    RamRomH
});
crate::fields!(Map { read, write });

#[cfg(test)]
mod tests {
    use super::*;
    use Target::*;

    fn row(mode: u8) -> [Target; 6] {
        let m = decode(Lines::from_mode(mode));
        [
            m.read[0x1],
            m.read[0x8],
            m.read[0xA],
            m.read[0xC],
            m.read[0xD],
            m.read[0xE],
        ]
    }

    #[test]
    fn standard_configurations_without_cartridge() {
        // EXROM=1 GAME=1 (modes 24-31).
        assert_eq!(row(31), [Ram, Ram, Basic, Ram, Io, Kernal]);
        assert_eq!(row(30), [Ram, Ram, Ram, Ram, Io, Kernal]);
        assert_eq!(row(29), [Ram, Ram, Ram, Ram, Io, Ram]);
        assert_eq!(row(28), [Ram, Ram, Ram, Ram, Ram, Ram]);
        assert_eq!(row(27), [Ram, Ram, Basic, Ram, Char, Kernal]);
        assert_eq!(row(26), [Ram, Ram, Ram, Ram, Char, Kernal]);
        assert_eq!(row(25), [Ram, Ram, Ram, Ram, Char, Ram]);
        assert_eq!(row(24), [Ram, Ram, Ram, Ram, Ram, Ram]);
    }

    #[test]
    fn cartridge_configurations() {
        // 8K cartridge (EXROM=0 GAME=1).
        assert_eq!(row(15), [Ram, RomL, Basic, Ram, Io, Kernal]);
        assert_eq!(row(14), [Ram, Ram, Ram, Ram, Io, Kernal]);
        // 16K cartridge (EXROM=0 GAME=0).
        assert_eq!(row(7), [Ram, RomL, RomH, Ram, Io, Kernal]);
        assert_eq!(row(6), [Ram, Ram, RomH, Ram, Io, Kernal]);
        // LORAM + CHAREN without HIRAM: I/O stays visible (Super Bread Box relies on it,
        // runs on x64sc); without CHAREN no character ROM.
        assert_eq!(row(5), [Ram, Ram, Ram, Ram, Io, Ram]);
        assert_eq!(row(1), [Ram, Ram, Ram, Ram, Ram, Ram]);
        assert_eq!(row(4), [Ram, Ram, Ram, Ram, Ram, Ram]);
        assert_eq!(row(3), [Ram, RomL, RomH, Ram, Char, Kernal]);
        // Ultimax (EXROM=1 GAME=0), independent of the port lines.
        for mode in 16..24 {
            assert_eq!(row(mode), [Open, RomL, Open, Open, Io, RomH], "mode {mode}");
        }
    }

    #[test]
    fn writes_go_to_ram_under_roms_and_cartridge() {
        for mode in (0..32).filter(|m| !Lines::from_mode(*m).ultimax()) {
            let m = decode(Lines::from_mode(mode));
            for p in 0..16 {
                let expect = match m.read[p] {
                    Io => Io,
                    RomL => RamRomL,
                    RomH => RamRomH,
                    _ => Ram,
                };
                assert_eq!(m.write[p], expect, "mode {mode} page {p:X}");
            }
        }
    }
}
