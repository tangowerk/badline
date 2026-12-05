//! AMD Am29F0x0 flash memory (Am29F040 on EasyFlash, Am29F010 on Retro Replay):
//! the command state machine and the embedded program/erase algorithms with their
//! status polling, from the AMD datasheets.
//!
//! Commands (byte mode; only A10-A0 are decoded for the unlock cycles, so both the
//! `$555/$2AA` and the `$5555/$2AAA` conventions work):
//! - read/reset: `$F0` to any address (or `$AA,$55,$F0`)
//! - autoselect: `$AA,$55,$90` – reads return manufacturer (A1-A0 = 0), device (1),
//!   sector protection (2) until reset
//! - byte program: `$AA,$55,$A0`, then address/data – can only clear bits
//! - chip erase: `$AA,$55,$80,$AA,$55,$10`
//! - sector erase: `$AA,$55,$80,$AA,$55`, then `$30` to an address in the sector;
//!   more `$30` writes within the erase timeout window add sectors
//!
//! While an embedded algorithm runs, every read returns status: DQ7 = complement of
//! the programmed bit 7 (0 while erasing), DQ6 toggles on each read, DQ3 = erase has
//! started (sector erase timer expired). Durations are the datasheet's typical values.

/// Cycles at ~985 kHz: typical byte program time (7 µs).
pub const PROGRAM_CYCLES: u64 = 7;
/// Sector erase timeout window (50 µs) during which more sectors can be added.
pub const ERASE_WINDOW_CYCLES: u64 = 50;
/// Typical sector erase time (1 s).
pub const SECTOR_ERASE_CYCLES: u64 = 985_000;
/// Typical chip erase time (8 s for the 29F040; scaled per sector count).
pub const CHIP_ERASE_CYCLES_PER_SECTOR: u64 = 985_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FlashType {
    /// Am29F040: 512 KiB, 8 sectors of 64 KiB, device id $A4.
    Am29F040,
    /// Am29F010: 128 KiB, 8 sectors of 16 KiB, device id $20.
    Am29F010,
}

impl FlashType {
    pub fn size(self) -> usize {
        match self {
            FlashType::Am29F040 => 0x80000,
            FlashType::Am29F010 => 0x20000,
        }
    }
    pub fn sector_size(self) -> usize {
        self.size() / 8
    }
    pub fn device_id(self) -> u8 {
        match self {
            FlashType::Am29F040 => 0xA4,
            FlashType::Am29F010 => 0x20,
        }
    }
}

/// AMD manufacturer code.
pub const MANUFACTURER_AMD: u8 = 0x01;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum State {
    Read,
    /// Unlock cycles seen so far (1 = $AA, 2 = $AA,$55).
    Unlock1,
    Unlock2,
    Autoselect,
    /// `$A0` accepted: next write programs.
    ProgramArm,
    /// `$80` accepted: erase setup, then the second unlock.
    EraseUnlock0,
    EraseUnlock1,
    EraseUnlock2,
    /// Program running until `busy_until`.
    Programming,
    /// Sector erase: collecting sectors until `busy_until` (window), then erasing.
    SectorWindow,
    Erasing,
}

/// One flash chip.
#[derive(Clone)]
pub struct Flash {
    pub kind: FlashType,
    /// Chip contents; shared between copies of a machine until one programs or
    /// erases it.
    pub data: std::sync::Arc<Vec<u8>>,
    state: State,
    /// Autoselect is left only by a reset command; it survives the program state.
    busy_until: u64,
    /// Bit 7 of the byte being programmed (status DQ7 = its complement).
    prog_bit7: u8,
    /// DQ6 toggle state.
    toggle: u8,
    /// Sectors marked for the running erase.
    sectors: u8,
    /// Set by any change of `data` (write-back).
    pub dirty: bool,
}

impl Flash {
    /// A chip with `image` at the start (shorter images leave the rest erased).
    pub fn new(kind: FlashType, image: &[u8]) -> Flash {
        let mut data = vec![0xFF; kind.size()];
        let n = image.len().min(data.len());
        data[..n].copy_from_slice(&image[..n]);
        Flash {
            kind,
            data: data.into(),
            state: State::Read,
            busy_until: 0,
            prog_bit7: 0,
            toggle: 0,
            sectors: 0,
            dirty: false,
        }
    }

    /// Back to read mode, abandoning any command (power-on).
    pub fn power_on(&mut self) {
        self.state = State::Read;
        self.sectors = 0;
    }

    fn mask(&self, addr: u32) -> usize {
        addr as usize & (self.kind.size() - 1)
    }

    /// The state at `now` with due embedded algorithms finished, and when it ends.
    fn effective(&self, now: u64) -> (State, u64) {
        match self.state {
            State::Programming if now >= self.busy_until => (State::Read, 0),
            State::SectorWindow if now >= self.busy_until => {
                let end = self.busy_until + SECTOR_ERASE_CYCLES * self.sectors.count_ones() as u64;
                if now >= end {
                    (State::Read, 0)
                } else {
                    (State::Erasing, end)
                }
            }
            State::Erasing if now >= self.busy_until => (State::Read, 0),
            s => (s, self.busy_until),
        }
    }

    fn settle(&mut self, now: u64) {
        (self.state, self.busy_until) = self.effective(now);
        if self.state == State::Read {
            self.sectors = 0;
        }
    }

    /// Erase marked sectors. The data changes at once; reads show status until the
    /// algorithm ends, so nobody can tell.
    fn erase_marked(&mut self) {
        let ss = self.kind.sector_size();
        for s in 0..8 {
            if self.sectors & (1 << s) != 0 {
                std::sync::Arc::make_mut(&mut self.data)[s * ss..(s + 1) * ss].fill(0xFF);
                self.dirty = true;
            }
        }
    }

    /// Side-effect-free read (debugger peek: no DQ6 toggle).
    pub fn peek(&self, addr: u32, now: u64) -> u8 {
        self.value(self.effective(now).0, addr)
    }

    pub fn read(&mut self, addr: u32, now: u64) -> u8 {
        self.settle(now);
        let v = self.value(self.state, addr);
        if matches!(
            self.state,
            State::Programming | State::SectorWindow | State::Erasing
        ) {
            self.toggle ^= 0x40;
        }
        v
    }

    fn value(&self, state: State, addr: u32) -> u8 {
        let dq6 = self.toggle;
        match state {
            State::Autoselect => match addr & 3 {
                0 => MANUFACTURER_AMD,
                1 => self.kind.device_id(),
                // Sector protection: none.
                _ => 0x00,
            },
            State::Programming => (!self.prog_bit7 & 0x80) | dq6,
            State::SectorWindow => dq6,
            State::Erasing => dq6 | 0x08,
            _ => self.data[self.mask(addr)],
        }
    }

    pub fn write(&mut self, addr: u32, value: u8, now: u64) {
        self.settle(now);
        let a = addr & 0x7FF;
        self.state = match (self.state, value) {
            // Busy: writes are ignored, except more sectors in the erase window.
            (State::Programming | State::Erasing, _) => return,
            (State::SectorWindow, 0x30) => {
                self.sectors |= 1 << (self.mask(addr) / self.kind.sector_size());
                self.erase_marked();
                self.busy_until = now + ERASE_WINDOW_CYCLES;
                return;
            }
            (State::SectorWindow, _) => {
                // Any other command ends the window: the erase starts at once (the
                // real chip would abort; software never does this).
                self.busy_until = now;
                self.settle(now);
                return;
            }
            (State::ProgramArm, v) => {
                let i = self.mask(addr);
                let new = self.data[i] & v;
                if new != self.data[i] {
                    std::sync::Arc::make_mut(&mut self.data)[i] = new;
                    self.dirty = true;
                }
                self.prog_bit7 = v & 0x80;
                self.busy_until = now + PROGRAM_CYCLES;
                State::Programming
            }
            (_, 0xF0) => State::Read,
            (State::Read | State::Autoselect, 0xAA) if a == 0x555 => State::Unlock1,
            (State::Unlock1, 0x55) if a == 0x2AA => State::Unlock2,
            (State::Unlock2, 0x90) if a == 0x555 => State::Autoselect,
            (State::Unlock2, 0xA0) if a == 0x555 => State::ProgramArm,
            (State::Unlock2, 0x80) if a == 0x555 => State::EraseUnlock0,
            (State::EraseUnlock0, 0xAA) if a == 0x555 => State::EraseUnlock1,
            (State::EraseUnlock1, 0x55) if a == 0x2AA => State::EraseUnlock2,
            (State::EraseUnlock2, 0x10) if a == 0x555 => {
                self.sectors = 0xFF;
                self.erase_marked();
                self.busy_until = now + CHIP_ERASE_CYCLES_PER_SECTOR * 8;
                State::Erasing
            }
            (State::EraseUnlock2, 0x30) => {
                self.sectors = 1 << (self.mask(addr) / self.kind.sector_size());
                self.erase_marked();
                self.busy_until = now + ERASE_WINDOW_CYCLES;
                State::SectorWindow
            }
            // Autoselect stays until reset; anything else invalid returns to read.
            (State::Autoselect, _) => State::Autoselect,
            _ => State::Read,
        };
    }
}

crate::unit_enum!(FlashType { Am29F040, Am29F010 });
crate::unit_enum!(State {
    Read,
    Unlock1,
    Unlock2,
    Autoselect,
    ProgramArm,
    EraseUnlock0,
    EraseUnlock1,
    EraseUnlock2,
    Programming,
    SectorWindow,
    Erasing,
});
crate::fields!(Flash {
    kind,
    data,
    state,
    busy_until,
    prog_bit7,
    toggle,
    sectors,
    dirty
});

impl crate::state::Blank for Flash {
    fn blank() -> Self {
        Flash::new(FlashType::Am29F010, &[])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cmd(f: &mut Flash, seq: &[(u32, u8)], now: u64) {
        for &(a, v) in seq {
            f.write(a, v, now);
        }
    }

    #[test]
    fn autoselect_and_reset() {
        let mut f = Flash::new(FlashType::Am29F040, &[0x12, 0x34]);
        cmd(&mut f, &[(0x555, 0xAA), (0x2AA, 0x55), (0x555, 0x90)], 0);
        assert_eq!(f.read(0x10000, 1), 0x01);
        assert_eq!(f.read(0x10001, 1), 0xA4);
        f.write(0, 0xF0, 2);
        assert_eq!(f.read(1, 3), 0x34);
        // $5555/$2AAA addressing decodes the same.
        cmd(&mut f, &[(0x5555, 0xAA), (0x2AAA, 0x55), (0x5555, 0x90)], 4);
        assert_eq!(f.read(1, 5), 0xA4);
    }

    #[test]
    fn program_polls_then_reads_data() {
        let mut f = Flash::new(FlashType::Am29F040, &[]);
        cmd(
            &mut f,
            &[(0x555, 0xAA), (0x2AA, 0x55), (0x555, 0xA0), (0x1234, 0x5A)],
            100,
        );
        let s1 = f.read(0x1234, 101);
        let s2 = f.read(0x1234, 102);
        assert_eq!(s1 & 0x80, 0x80, "DQ7 = complement of bit 7 of $5A");
        assert_ne!(s1 & 0x40, s2 & 0x40, "DQ6 toggles");
        assert_eq!(f.read(0x1234, 100 + PROGRAM_CYCLES), 0x5A);
        assert!(f.dirty);
        // Programming can only clear bits.
        cmd(
            &mut f,
            &[(0x555, 0xAA), (0x2AA, 0x55), (0x555, 0xA0), (0x1234, 0xA5)],
            200,
        );
        assert_eq!(f.read(0x1234, 300), 0x00);
    }

    #[test]
    fn sector_erase_with_window() {
        let mut f = Flash::new(FlashType::Am29F010, &vec![0u8; 0x20000]);
        let seq = [
            (0x5555, 0xAA),
            (0x2AAA, 0x55),
            (0x5555, 0x80),
            (0x5555, 0xAA),
            (0x2AAA, 0x55),
            (0x4000, 0x30),
        ];
        cmd(&mut f, &seq, 0);
        f.write(0xC000, 0x30, 10);
        // Window: DQ3 = 0; then erasing: DQ3 = 1, DQ7 = 0.
        assert_eq!(f.read(0, 20) & 0x88, 0x00);
        assert_eq!(f.read(0, 100) & 0x88, 0x08);
        let done = 10 + ERASE_WINDOW_CYCLES + 2 * SECTOR_ERASE_CYCLES;
        assert_eq!(f.read(0x4000, done), 0xFF);
        assert_eq!(f.read(0xC000, done), 0xFF);
        assert_eq!(f.read(0x0000, done), 0x00);
        assert_eq!(f.read(0x8000, done), 0x00);
    }
}
