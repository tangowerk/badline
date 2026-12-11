//! PSID/RSID tune files (HVSC `SID_file_format.txt`): header parsing and a minimal
//! player driver. PSID tunes get a small IRQ driver (VBI raster IRQ or CIA 1 timer,
//! per the song's speed bit) that calls the play routine with the tune's bank
//! setting; RSID tunes run their init routine in a booted C64 environment and
//! install their own interrupts. The driver is generated here – no third-party code.

use super::C64;
use super::sid::SidModel;

/// A PSID v3/v4 SID address byte ($xx → $Dxx0): even, $42-$7E or $E0-$FE.
fn sid_address(b: u8) -> Option<u16> {
    (b & 1 == 0 && ((0x42..=0x7E).contains(&b) || (0xE0..=0xFE).contains(&b)))
        .then_some(0xD000 | (b as u16) << 4)
}

/// A PSID model field (2 bits): 1 = 6581, 2 = 8580, else unknown/both.
fn sid_model(bits: u16) -> Option<SidModel> {
    match bits & 3 {
        1 => Some(SidModel::Mos6581),
        2 => Some(SidModel::Mos8580),
        _ => None,
    }
}

#[derive(Clone, Debug)]
pub struct SidTune {
    pub rsid: bool,
    pub version: u16,
    pub load: u16,
    pub init: u16,
    pub play: u16,
    pub songs: u16,
    pub start_song: u16,
    pub speed: u32,
    pub name: String,
    pub author: String,
    pub released: String,
    pub flags: u16,
    pub start_page: u8,
    pub page_length: u8,
    /// Second and third SID (PSID v3/v4): address and the model the header asks for
    /// (`None` = unknown or any – use the first SID's).
    pub extra_sids: Vec<(u16, Option<SidModel>)>,
    /// C64 data (without the load address).
    pub data: Vec<u8>,
}

fn text(b: &[u8]) -> String {
    b.iter()
        .take_while(|&&c| c != 0)
        .map(|&c| c as char)
        .collect()
}

impl SidTune {
    pub fn parse(file: &[u8]) -> Result<SidTune, String> {
        if file.len() < 0x76 {
            return Err("not a SID file (too short)".into());
        }
        let rsid = match &file[0..4] {
            b"PSID" => false,
            b"RSID" => true,
            _ => return Err("not a SID file (no PSID/RSID magic)".into()),
        };
        let be16 = |o: usize| u16::from_be_bytes([file[o], file[o + 1]]);
        let version = be16(4);
        let offset = be16(6) as usize;
        if offset > file.len() || offset < 0x76 {
            return Err("bad data offset".into());
        }
        let mut load = be16(8);
        let mut data = &file[offset..];
        if load == 0 {
            if data.len() < 2 {
                return Err("missing load address".into());
            }
            load = u16::from_le_bytes([data[0], data[1]]);
            data = &data[2..];
        }
        if load as usize + data.len() > 0x10000 {
            return Err("tune does not fit into memory".into());
        }
        let v2 = version >= 2 && file.len() >= 0x7C;
        let flags = if v2 { be16(0x76) } else { 0 };
        let mut extra_sids = Vec::new();
        for (n, off, shift) in [(3, 0x7A, 6), (4, 0x7B, 8)] {
            if version >= n
                && v2
                && let Some(addr) = sid_address(file[off])
                && !extra_sids.iter().any(|&(a, _)| a == addr)
            {
                extra_sids.push((addr, sid_model(flags >> shift)));
            } else if version >= n {
                // No third SID without a second one.
                break;
            }
        }
        let mut init = be16(0x0A);
        if init == 0 {
            init = load;
        }
        Ok(SidTune {
            rsid,
            version,
            load,
            init,
            play: be16(0x0C),
            songs: be16(0x0E).max(1),
            start_song: be16(0x10).max(1),
            speed: u32::from_be_bytes([file[0x12], file[0x13], file[0x14], file[0x15]]),
            name: text(&file[0x16..0x36]),
            author: text(&file[0x36..0x56]),
            released: text(&file[0x56..0x76]),
            flags,
            start_page: if v2 { file[0x78] } else { 0 },
            page_length: if v2 { file[0x79] } else { 0 },
            extra_sids,
            data: data.to_vec(),
        })
    }

    pub fn end(&self) -> u32 {
        self.load as u32 + self.data.len() as u32
    }

    /// The tune is flagged NTSC-only (header flags bits 2-3 = %10; %11 = both, %00 =
    /// unknown). Frontends switch to an NTSC machine for these (#141 S2).
    pub fn ntsc_only(&self) -> bool {
        self.flags >> 2 & 3 == 2
    }

    /// True if `song` (1-based) uses the CIA timer instead of the VBI.
    pub fn uses_cia(&self, song: u16) -> bool {
        let bit = (song.max(1) - 1).min(31);
        self.speed >> bit & 1 != 0
    }

    /// $01 value for calling `addr` (PSID convention).
    fn bank_for(addr: u16) -> u8 {
        match addr {
            0..=0x9FFF => 0x37,
            0xA000..=0xCFFF => 0x36,
            0xD000..=0xDFFF => 0x34,
            _ => 0x35,
        }
    }

    fn overlaps(&self, start: u32, end: u32) -> bool {
        start < self.end() && (self.load as u32) < end
    }

    /// Address for the driver (needs `len` bytes): the tape buffer if free, else the
    /// file's free page hint, else a page next to the tune.
    fn driver_address(&self, len: u32) -> Result<u16, String> {
        if !self.overlaps(0x0334, 0x0334 + len) {
            return Ok(0x0334);
        }
        if self.start_page == 0xFF {
            return Err("tune leaves no room for a driver".into());
        }
        if self.start_page >= 0x04 && self.page_length > 0 {
            return Ok((self.start_page as u16) << 8);
        }
        let after = (self.end() + 0xFF) & !0xFF;
        if after + len <= 0xA000 {
            return Ok(after as u16);
        }
        let before = (self.load as u32 & !0xFF).saturating_sub(0x100);
        if before >= 0x0400 {
            return Ok(before as u16);
        }
        Err("no free page for the driver".into())
    }
}

/// Tiny 6502 emitter with label patching.
struct Asm {
    base: u16,
    code: Vec<u8>,
}

impl Asm {
    fn pc(&self) -> u16 {
        self.base + self.code.len() as u16
    }
    fn b(&mut self, bytes: &[u8]) {
        self.code.extend_from_slice(bytes);
    }
    fn abs(&mut self, op: u8, addr: u16) {
        let [lo, hi] = addr.to_le_bytes();
        self.b(&[op, lo, hi]);
    }
    fn lda_imm(&mut self, v: u8) {
        self.b(&[0xA9, v]);
    }
    fn sta(&mut self, addr: u16) {
        if addr < 0x100 {
            self.b(&[0x85, addr as u8]);
        } else {
            self.abs(0x8D, addr);
        }
    }
}

impl C64 {
    /// Start `song` (1-based; 0 = the file's start song) of a tune. The machine must
    /// be booted to READY. Returns the driver address.
    pub fn start_sid_tune(&mut self, tune: &SidTune, song: u16) -> Result<u16, String> {
        let song = if song == 0 { tune.start_song } else { song };
        if song > tune.songs {
            return Err(format!("song {song} of {}", tune.songs));
        }
        // The SID chips the tune is written for (a stereo tune gets its second chip,
        // a mono tune none).
        let first = self.bus.sid.model();
        let chips: Vec<_> = tune
            .extra_sids
            .iter()
            .map(|&(a, m)| (a, m.unwrap_or(first)))
            .collect();
        self.set_extra_sids(&chips)?;
        let start = tune.load as usize;
        self.bus.ram[start..start + tune.data.len()].copy_from_slice(&tune.data);
        let base = tune.driver_address(0x60)?;
        let cia = tune.uses_cia(song);
        let play = if tune.rsid { 0 } else { tune.play };
        let init_bank = if tune.rsid {
            0x37
        } else {
            SidTune::bank_for(tune.init)
        };
        let play_bank = SidTune::bank_for(play);
        let mut a = Asm {
            base,
            code: Vec::new(),
        };
        // Init: bank, A = song - 1, JSR init.
        a.b(&[0x78]); // SEI
        a.lda_imm(init_bank);
        a.sta(0x01);
        a.b(&[0xA2, 0x00, 0xA0, 0x00]); // LDX #0, LDY #0
        a.lda_imm((song - 1) as u8);
        a.abs(0x20, tune.init); // JSR init
        a.b(&[0x78]); // SEI
        let mut fix_k = None;
        let mut fix_r = None;
        if play != 0 {
            a.lda_imm(0x35);
            a.sta(0x01);
            // Vector bytes patched below (immediate operand, +5 = high byte's).
            a.lda_imm(0);
            fix_k = Some(a.code.len() - 1);
            a.sta(0x0314);
            a.lda_imm(0);
            a.sta(0x0315);
            a.lda_imm(0);
            fix_r = Some(a.code.len() - 1);
            a.sta(0xFFFE);
            a.lda_imm(0);
            a.sta(0xFFFF);
            if cia {
                a.lda_imm(0x81);
                a.sta(0xDC0D); // CIA 1 timer A IRQ on (timer as init left it)
            } else {
                a.lda_imm(0x7F);
                a.sta(0xDC0D); // CIA 1 IRQs off
                a.abs(0xAD, 0xDC0D); // LDA $DC0D (ack)
                a.abs(0xAD, 0xD011);
                a.b(&[0x29, 0x7F]); // AND #$7F
                a.sta(0xD011);
                a.lda_imm(0x00);
                a.sta(0xD012); // raster IRQ at line 0
                a.lda_imm(0x01);
                a.sta(0xD01A);
                a.sta(0xD019);
            }
            a.lda_imm(init_bank);
            a.sta(0x01);
        }
        a.b(&[0x58]); // CLI
        let idle = a.pc();
        a.abs(0x4C, idle); // JMP *
        if play != 0 {
            let handler_r = a.pc();
            a.b(&[0x48, 0x8A, 0x48, 0x98, 0x48]); // PHA TXA PHA TYA PHA
            let handler_k = a.pc();
            a.b(&[0xA5, 0x01, 0x48]); // LDA $01, PHA
            a.lda_imm(0x35);
            a.sta(0x01);
            if cia {
                a.abs(0xAD, 0xDC0D); // ack CIA 1
            } else {
                a.lda_imm(0xFF);
                a.sta(0xD019); // ack VIC
            }
            a.lda_imm(play_bank);
            a.sta(0x01);
            a.abs(0x20, play); // JSR play
            a.b(&[0x68, 0x85, 0x01]); // PLA, STA $01
            a.b(&[0x68, 0xA8, 0x68, 0xAA, 0x68, 0x40]); // PLA TAY PLA TAX PLA RTI
            let [kl, kh] = handler_k.to_le_bytes();
            let [rl, rh] = handler_r.to_le_bytes();
            let (k, r) = (fix_k.unwrap(), fix_r.unwrap());
            a.code[k] = kl;
            a.code[k + 5] = kh;
            a.code[r] = rl;
            a.code[r + 5] = rh;
        }
        let end = base as usize + a.code.len();
        if tune.overlaps(base as u32, end as u32) || end > 0x10000 {
            return Err("driver would overlap the tune".into());
        }
        self.bus.ram[base as usize..end].copy_from_slice(&a.code);
        self.cpu.set_pc(base);
        Ok(base)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn header(magic: &[u8; 4], load: u16, init: u16, play: u16, data: &[u8]) -> Vec<u8> {
        let mut f = vec![0u8; 0x7C];
        f[0..4].copy_from_slice(magic);
        f[4..6].copy_from_slice(&2u16.to_be_bytes());
        f[6..8].copy_from_slice(&0x7Cu16.to_be_bytes());
        f[8..10].copy_from_slice(&load.to_be_bytes());
        f[0x0A..0x0C].copy_from_slice(&init.to_be_bytes());
        f[0x0C..0x0E].copy_from_slice(&play.to_be_bytes());
        f[0x0E..0x10].copy_from_slice(&3u16.to_be_bytes());
        f[0x10..0x12].copy_from_slice(&2u16.to_be_bytes());
        f[0x16..0x1A].copy_from_slice(b"Test");
        f.extend_from_slice(data);
        f
    }

    #[test]
    fn parse_psid_header() {
        let t = SidTune::parse(&header(b"PSID", 0x1000, 0x1000, 0x1003, &[0x60; 8])).unwrap();
        assert!(!t.rsid);
        assert_eq!(
            (t.load, t.init, t.play, t.songs, t.start_song),
            (0x1000, 0x1000, 0x1003, 3, 2)
        );
        assert_eq!(t.name, "Test");
        assert_eq!(t.data.len(), 8);
        assert_eq!(t.driver_address(0x60).unwrap(), 0x0334);
    }

    #[test]
    fn load_address_from_data() {
        let t = SidTune::parse(&header(b"RSID", 0, 0, 0, &[0x00, 0x04, 0x60])).unwrap();
        assert!(t.rsid);
        assert_eq!((t.load, t.init), (0x0400, 0x0400));
        assert_eq!(t.data, vec![0x60]);
        // Tape buffer free (tune at $0400).
        assert_eq!(t.driver_address(0x60).unwrap(), 0x0334);
    }

    #[test]
    fn speed_bits() {
        let mut t = SidTune::parse(&header(b"PSID", 0x1000, 0, 0, &[0x60])).unwrap();
        t.speed = 0b10;
        assert!(!t.uses_cia(1));
        assert!(t.uses_cia(2));
    }

    #[test]
    fn extra_sid_addresses() {
        let mut f = header(b"PSID", 0x1000, 0, 0, &[0x60]);
        f[5] = 4;
        f[0x7A] = 0x42;
        f[0x7B] = 0xE0;
        // Second SID 8580 (bits 6-7 = 2), third unknown.
        f[0x77] = 0b1000_0000;
        let t = SidTune::parse(&f).unwrap();
        assert_eq!(
            t.extra_sids,
            vec![(0xD420, Some(SidModel::Mos8580)), (0xDE00, None)]
        );
        // v3 ignores the third byte; odd or out-of-range addresses mean none.
        f[5] = 3;
        assert_eq!(SidTune::parse(&f).unwrap().extra_sids.len(), 1);
        f[0x7A] = 0x43;
        assert!(SidTune::parse(&f).unwrap().extra_sids.is_empty());
        f[0x7A] = 0x80;
        assert!(SidTune::parse(&f).unwrap().extra_sids.is_empty());
        f[5] = 2;
        f[0x7A] = 0x42;
        assert!(SidTune::parse(&f).unwrap().extra_sids.is_empty());
    }

    #[test]
    fn ntsc_flag() {
        let mut t = SidTune::parse(&header(b"PSID", 0x1000, 0, 0, &[0x60])).unwrap();
        for (bits, ntsc) in [(0b00, false), (0b01, false), (0b10, true), (0b11, false)] {
            t.flags = bits << 2 | 0x30;
            assert_eq!(t.ntsc_only(), ntsc, "{bits:02b}");
        }
    }
}
