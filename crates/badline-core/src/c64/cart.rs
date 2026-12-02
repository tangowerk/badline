//! Cartridges on the expansion port: ROML/ROMH banks, I/O1/I/O2 registers and the
//! GAME/EXROM lines, built from a [`Crt`] image.
//!
//! Mapper behaviour per hardware type from public cartridge documentation (CRT
//! format notes, Codebase64); timing details marked (verify) are not pinned by tests.

use crate::media::crt::{ChipKind, Crt};

/// Hardware types (CRT header numbering).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CartKind {
    /// Type 0: plain 8K/16K/Ultimax ROM, lines as in the header.
    Normal,
    /// Type 4: 16K; reading I/O1 switches to 8K mode, writing I/O1 to 16K mode.
    SimonsBasic,
    /// Type 5: bank register at $DE00 (bits 0-5), 8K or 16K mode.
    Ocean,
    /// Type 7: Fun Play / Power Play, bank in a scrambled $DE00 value, $86 = off.
    FunPlay,
    /// Type 8: 16K banks via $DF00 (bits 0-1 bank, 2 = off, 3 = lock register).
    SuperGames,
    /// Type 10: Epyx FastLoad – ROML or I/O1 accesses charge a capacitor that keeps
    /// EXROM low for a while; I/O2 always shows the last ROM page.
    EpyxFastload,
    /// Type 15: C64 Game System / System 3 – writing $DE00+n selects bank n.
    C64gs,
    /// Type 17: Dinamic – reading $DE00+n selects bank n.
    Dinamic,
    /// Type 19: Magic Desk / Domark / HES Australia – $DE00 bits 0-6 bank, bit 7 off.
    MagicDesk,
}

impl CartKind {
    pub fn from_hw_type(t: u16) -> Option<CartKind> {
        Some(match t {
            0 => CartKind::Normal,
            4 => CartKind::SimonsBasic,
            5 => CartKind::Ocean,
            7 => CartKind::FunPlay,
            8 => CartKind::SuperGames,
            10 => CartKind::EpyxFastload,
            15 => CartKind::C64gs,
            17 => CartKind::Dinamic,
            19 => CartKind::MagicDesk,
            _ => return None,
        })
    }

    pub fn name(self) -> &'static str {
        match self {
            CartKind::Normal => "Normal",
            CartKind::SimonsBasic => "Simons' BASIC",
            CartKind::Ocean => "Ocean",
            CartKind::FunPlay => "Fun Play",
            CartKind::SuperGames => "Super Games",
            CartKind::EpyxFastload => "Epyx FastLoad",
            CartKind::C64gs => "C64 Game System",
            CartKind::Dinamic => "Dinamic",
            CartKind::MagicDesk => "Magic Desk",
        }
    }
}

/// Cycles an Epyx FastLoad access keeps EXROM low (capacitor discharge; verify).
pub const EPYX_HOLD_CYCLES: u64 = 512;

type Bank = Box<[u8; 0x2000]>;

/// A cartridge plugged into the expansion port.
#[derive(Clone)]
pub struct Cartridge {
    pub kind: CartKind,
    pub name: String,
    /// ROML ($8000) and ROMH ($A000 or $E000) images per bank; `None` = no chip.
    roml: Vec<Option<Bank>>,
    romh: Vec<Option<Bank>>,
    /// Lines after reset (`true` = high).
    init_game: bool,
    init_exrom: bool,
    pub game: bool,
    pub exrom: bool,
    pub bank: usize,
    /// Super Games: register locked until reset.
    locked: bool,
    /// Epyx FastLoad: cycle at which EXROM goes high again.
    pub due: u64,
}

fn put(v: &mut Vec<Option<Bank>>, bank: usize, data: &[u8]) {
    if v.len() <= bank {
        v.resize(bank + 1, None);
    }
    let mut b: Bank = Box::new([0xFF; 0x2000]);
    if data.is_empty() {
        return;
    }
    // Smaller chips are mirrored (upper address lines not connected).
    for (i, x) in b.iter_mut().enumerate() {
        *x = data[i % data.len()];
    }
    v[bank] = Some(b);
}

impl Cartridge {
    pub fn from_crt(crt: &Crt) -> Result<Cartridge, String> {
        let kind = CartKind::from_hw_type(crt.hw_type).ok_or_else(|| {
            format!(
                "unsupported cartridge hardware type {} (\"{}\")",
                crt.hw_type, crt.name
            )
        })?;
        let mut roml = Vec::new();
        let mut romh = Vec::new();
        for c in &crt.chips {
            if c.kind == ChipKind::Ram {
                continue;
            }
            // Fun Play images store the $DE00 register value as bank number (x64sc
            // reads them that way): logical bank = bits 3-5 | bit 0 << 3.
            let bank = if kind == CartKind::FunPlay {
                (((c.bank >> 3) & 7) | ((c.bank & 1) << 3)) as usize
            } else {
                c.bank as usize
            };
            match (c.load, c.data.len()) {
                (0x8000, n) if n > 0x2000 => {
                    put(&mut roml, bank, &c.data[..0x2000]);
                    put(&mut romh, bank, &c.data[0x2000..n.min(0x4000)]);
                }
                (0x8000, _) => put(&mut roml, bank, &c.data),
                (0xA000, _) | (0xE000, _) => {
                    put(&mut romh, bank, &c.data[..c.data.len().min(0x2000)])
                }
                (0xF000, _) => {
                    // 4K Ultimax image at $F000: upper half of ROMH.
                    let mut d = vec![0xFF; 0x1000];
                    d.extend_from_slice(&c.data[..c.data.len().min(0x1000)]);
                    put(&mut romh, bank, &d);
                }
                (a, _) => return Err(format!("CHIP at unsupported load address ${a:04X}")),
            }
        }
        let (mut game, mut exrom) = (crt.game, crt.exrom);
        match kind {
            // The header lines of these are not reliable across images.
            // Ocean: 8K or 16K mode as the header says (128K images run in 16K mode with
            // ROMH mirroring the ROML bank – x64sc's ROM test only passes that way).
            CartKind::Ocean => exrom = false,
            CartKind::SuperGames | CartKind::SimonsBasic => {
                exrom = false;
                game = kind == CartKind::SimonsBasic;
            }
            CartKind::FunPlay
            | CartKind::C64gs
            | CartKind::Dinamic
            | CartKind::MagicDesk
            | CartKind::EpyxFastload => {
                exrom = false;
                game = true;
            }
            CartKind::Normal => {}
        }
        let mut c = Cartridge {
            kind,
            name: crt.name.clone(),
            roml,
            romh,
            init_game: game,
            init_exrom: exrom,
            game,
            exrom,
            bank: 0,
            locked: false,
            due: u64::MAX,
        };
        c.reset(0);
        Ok(c)
    }

    /// Reset line (power-on and reset button).
    pub fn reset(&mut self, now: u64) {
        self.game = self.init_game;
        self.exrom = self.init_exrom;
        self.bank = 0;
        self.locked = false;
        self.due = u64::MAX;
        if self.kind == CartKind::EpyxFastload {
            // Visible after reset so the KERNAL finds its CBM80 signature; the
            // signature check reads ROML and keeps it charged (verify).
            self.due = now + EPYX_HOLD_CYCLES;
        }
    }

    pub fn banks(&self) -> usize {
        self.roml.len().max(self.romh.len()).max(1)
    }

    fn sel(&self, v: &[Option<Bank>], addr: u16) -> Option<u8> {
        v.get(self.bank)?
            .as_ref()
            .map(|b| b[(addr & 0x1FFF) as usize])
    }

    /// Side-effect-free ROML read ($8000-$9FFF); `None` = nothing drives the bus.
    pub fn peek_roml(&self, addr: u16) -> Option<u8> {
        self.sel(&self.roml, addr)
    }

    /// Side-effect-free ROMH read ($A000-$BFFF or $E000-$FFFF in Ultimax mode).
    pub fn peek_romh(&self, addr: u16) -> Option<u8> {
        match self.kind {
            // Ocean boards without a separate ROMH chip mirror the ROML bank (verify).
            CartKind::Ocean => self
                .sel(&self.romh, addr)
                .or_else(|| self.sel(&self.roml, addr)),
            _ => self.sel(&self.romh, addr),
        }
    }

    pub fn read_roml(&mut self, addr: u16, now: u64) -> Option<u8> {
        if self.kind == CartKind::EpyxFastload {
            self.due = now + EPYX_HOLD_CYCLES;
        }
        self.peek_roml(addr)
    }

    /// Side-effect-free I/O1/I/O2 read ($DE00-$DFFF).
    pub fn peek_io(&self, addr: u16) -> Option<u8> {
        match self.kind {
            CartKind::EpyxFastload if addr >= 0xDF00 => self
                .roml
                .first()?
                .as_ref()
                .map(|b| b[0x1F00 | (addr & 0xFF) as usize]),
            _ => None,
        }
    }

    pub fn read_io(&mut self, addr: u16, now: u64) -> Option<u8> {
        match self.kind {
            CartKind::EpyxFastload if addr < 0xDF00 => {
                self.exrom = false;
                self.due = now + EPYX_HOLD_CYCLES;
            }
            CartKind::SimonsBasic if addr < 0xDF00 => self.game = true,
            CartKind::Dinamic if addr < 0xDF00 => self.bank = (addr & 0xFF) as usize % self.banks(),
            _ => {}
        }
        self.peek_io(addr)
    }

    pub fn write_io(&mut self, addr: u16, value: u8) {
        let io1 = addr < 0xDF00;
        let n = self.banks();
        match self.kind {
            CartKind::Ocean if io1 => self.bank = (value & 0x3F) as usize % n,
            CartKind::MagicDesk if io1 => {
                self.bank = (value & 0x7F) as usize % n;
                self.exrom = value & 0x80 != 0;
            }
            CartKind::FunPlay if io1 => {
                if value == 0x86 {
                    self.exrom = true;
                } else {
                    self.exrom = false;
                    self.bank = (((value >> 3) & 7) | ((value & 1) << 3)) as usize % n;
                }
            }
            CartKind::C64gs if io1 => self.bank = (addr & 0x3F) as usize % n,
            CartKind::SimonsBasic if io1 => self.game = false,
            CartKind::SuperGames if !io1 && !self.locked => {
                self.bank = (value & 3) as usize % n;
                let off = value & 4 != 0;
                self.game = off;
                self.exrom = off;
                self.locked = value & 8 != 0;
            }
            _ => {}
        }
    }

    /// Writes to ROML/ROMH (only routed to the cartridge in Ultimax mode): ROM ignores
    /// them.
    pub fn write_rom(&mut self, _addr: u16, _value: u8) {}

    /// Time-driven line changes (Epyx capacitor) up to `now`; the bus applies them
    /// lazily (see `C64Bus::settle_cart`).
    pub fn event(&mut self, now: u64) {
        if now >= self.due {
            self.due = u64::MAX;
            if self.kind == CartKind::EpyxFastload {
                self.exrom = true;
            }
        }
    }

    /// Upper 4K of the current ROMH bank: what the VIC sees at $3000-$3FFF of every
    /// bank in Ultimax mode.
    pub fn vic_romh(&self) -> Option<&[u8; 0x1000]> {
        let b = self.romh.get(self.bank)?.as_ref()?;
        b[0x1000..].try_into().ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::media::crt::Chip;

    fn crt(hw: u16, exrom: bool, game: bool, chips: Vec<(u16, u16, usize)>) -> Crt {
        Crt {
            version: 0x100,
            hw_type: hw,
            hw_subtype: 0,
            exrom,
            game,
            name: "T".into(),
            chips: chips
                .into_iter()
                .map(|(bank, load, size)| Chip {
                    kind: ChipKind::Rom,
                    bank,
                    load,
                    data: (0..size)
                        .map(|i| (bank as usize * 16 + (i >> 12)) as u8)
                        .collect(),
                })
                .collect(),
        }
    }

    #[test]
    fn normal_16k_splits_chip() {
        let c = Cartridge::from_crt(&crt(0, false, false, vec![(0, 0x8000, 0x4000)])).unwrap();
        assert_eq!((c.game, c.exrom), (false, false));
        assert_eq!(c.peek_roml(0x8000), Some(0));
        assert_eq!(c.peek_romh(0xA000), Some(2));
        assert_eq!(c.peek_romh(0xBFFF), Some(3));
    }

    #[test]
    fn ocean_banks() {
        let chips = (0..8).map(|b| (b, 0x8000, 0x2000)).collect();
        let mut c = Cartridge::from_crt(&crt(5, false, true, chips)).unwrap();
        c.write_io(0xDE00, 5);
        assert_eq!(c.peek_roml(0x8000), Some(5 * 16));
        c.write_io(0xDE00, 0x40 | 3);
        assert_eq!(c.bank, 3);
    }

    #[test]
    fn magic_desk_disable() {
        let chips = (0..4).map(|b| (b, 0x8000, 0x2000)).collect();
        let mut c = Cartridge::from_crt(&crt(19, false, true, chips)).unwrap();
        c.write_io(0xDE00, 0x82);
        assert!(c.exrom);
        c.write_io(0xDE00, 0x01);
        assert!(!c.exrom);
        assert_eq!(c.bank, 1);
    }

    #[test]
    fn super_games_lock() {
        let chips = (0..4).map(|b| (b, 0x8000, 0x4000)).collect();
        let mut c = Cartridge::from_crt(&crt(8, false, false, chips)).unwrap();
        c.write_io(0xDF00, 0x08 | 2);
        assert_eq!(c.bank, 2);
        c.write_io(0xDF00, 0x04);
        assert_eq!(c.bank, 2);
        assert!(!c.exrom);
        c.reset(0);
        c.write_io(0xDF00, 0x04);
        assert!(c.exrom && c.game);
    }

    #[test]
    fn epyx_capacitor() {
        let mut c = Cartridge::from_crt(&crt(10, false, true, vec![(0, 0x8000, 0x2000)])).unwrap();
        assert!(!c.exrom);
        c.event(EPYX_HOLD_CYCLES);
        assert!(c.exrom);
        c.read_io(0xDE00, 1000);
        assert!(!c.exrom);
        assert_eq!(c.due, 1000 + EPYX_HOLD_CYCLES);
        // I/O2 shows the last page of the ROM without recharging.
        assert_eq!(c.read_io(0xDF10, 2000), Some(1));
        assert_eq!(c.due, 1000 + EPYX_HOLD_CYCLES);
    }

    #[test]
    fn simons_and_dinamic_and_funplay() {
        let mut s = Cartridge::from_crt(&crt(
            4,
            false,
            false,
            vec![(0, 0x8000, 0x2000), (0, 0xA000, 0x2000)],
        ))
        .unwrap();
        assert!(s.game);
        s.write_io(0xDE00, 0);
        assert!(!s.game);
        s.read_io(0xDE00, 0);
        assert!(s.game);
        let chips: Vec<_> = (0..16).map(|b| (b, 0x8000, 0x2000)).collect();
        let mut d = Cartridge::from_crt(&crt(17, false, true, chips.clone())).unwrap();
        d.read_io(0xDE07, 0);
        assert_eq!(d.bank, 7);
        // Fun Play images number their chips by register value (bits 3-5 + bit 0).
        let fp: Vec<_> = (0..16u16)
            .map(|b| (((b << 3) & 0x38) | (b >> 3), 0x8000, 0x2000))
            .collect();
        let mut f = Cartridge::from_crt(&crt(7, false, true, fp)).unwrap();
        f.write_io(0xDE00, 0x08 | 1);
        assert_eq!(f.bank, 9);
        // The image stores the register value ($09) as bank number.
        assert_eq!(f.peek_roml(0x8000), Some(0x90));
        f.write_io(0xDE00, 0x86);
        assert!(f.exrom);
    }

    #[test]
    fn ultimax_romh_for_vic() {
        let c = Cartridge::from_crt(&crt(0, true, false, vec![(0, 0xE000, 0x2000)])).unwrap();
        assert_eq!((c.game, c.exrom), (false, true));
        assert_eq!(c.vic_romh().unwrap()[0], 1);
    }

    #[test]
    fn unknown_type_is_an_error() {
        assert!(Cartridge::from_crt(&crt(36, false, true, vec![(0, 0x8000, 0x2000)])).is_err());
    }
}
