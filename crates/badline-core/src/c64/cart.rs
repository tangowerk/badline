//! Cartridges on the expansion port: ROML/ROMH banks, I/O1/I/O2 registers and the
//! GAME/EXROM lines, built from a [`Crt`] image.
//!
//! Mapper behaviour per hardware type from public cartridge documentation (CRT
//! format notes, Codebase64); timing details marked (verify) are not pinned by tests.

use super::flash::{Flash, FlashType};
use crate::media::crt::{Chip, ChipKind, Crt};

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
    /// Type 32: EasyFlash – 2 × Am29F040 (ROML/ROMH, 64 banks of 8K), bank register
    /// $DE00, control $DE02, 256 bytes RAM at $DF00.
    EasyFlash,
    /// Type 36: Retro Replay (subtype 1: Nordic Replay) – 64K ROM in an Am29F010,
    /// 32K RAM, $DE00/$DE01 registers, I/O2 (or I/O1) window, freeze button.
    RetroReplay,
    /// Type 1: Action Replay 4.x-6 – 32K ROM (4 × 8K), 8K RAM, control register in
    /// I/O1, I/O2 window, freeze button.
    ActionReplay,
    /// Type 3: Final Cartridge III – 64K ROM (4 × 16K), register at $DFFF (bank,
    /// EXROM/GAME, NMI, hide), I/O1/I/O2 show ROM, freeze button.
    FinalCartridge3,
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
            32 => CartKind::EasyFlash,
            36 => CartKind::RetroReplay,
            1 => CartKind::ActionReplay,
            3 => CartKind::FinalCartridge3,
            _ => return None,
        })
    }

    /// Whether the cartridge answers on the I/O page at `page` ($DE00 = I/O1,
    /// $DF00 = I/O2): bank registers, I/O ROM or RAM.
    pub fn uses_io(self, page: u16) -> bool {
        let io1 = page == 0xDE00;
        match self {
            CartKind::Normal => false,
            CartKind::SimonsBasic
            | CartKind::Ocean
            | CartKind::FunPlay
            | CartKind::C64gs
            | CartKind::Dinamic
            | CartKind::MagicDesk => io1,
            CartKind::SuperGames => !io1,
            CartKind::EpyxFastload
            | CartKind::EasyFlash
            | CartKind::RetroReplay
            | CartKind::ActionReplay
            | CartKind::FinalCartridge3 => true,
        }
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
            CartKind::EasyFlash => "EasyFlash",
            CartKind::RetroReplay => "Retro Replay",
            CartKind::ActionReplay => "Action Replay",
            CartKind::FinalCartridge3 => "Final Cartridge III",
        }
    }
}

/// Cycles an Epyx FastLoad access keeps EXROM low (capacitor discharge; verify).
pub const EPYX_HOLD_CYCLES: u64 = 512;

type Bank = std::sync::Arc<[u8; 0x2000]>;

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
    /// Writable boards (flash/RAM); `Rom` for the plain ROM mappers above.
    board: Board,
    /// The cartridge pulls NMI (freeze, Final Cartridge III register bit 6).
    pub nmi: bool,
    /// Freeze button pressed: NMI pulled, the freeze mapping follows once the CPU has
    /// pushed its interrupt frame (three writes in a row), see [`Cartridge::freeze_map`].
    pub freeze_armed: bool,
    /// CRT header fields kept for write-back.
    crt_version: u16,
    crt_subtype: u8,
    crt_lines: (bool, bool),
}

#[derive(Clone)]
enum Board {
    Rom,
    EasyFlash(Box<EasyFlash>),
    RetroReplay(Box<RetroReplay>),
}

/// EasyFlash state (EasyFlash programmer's documentation, skoe).
#[derive(Clone)]
struct EasyFlash {
    /// ROML and ROMH chips.
    lo: Flash,
    hi: Flash,
    ram: [u8; 256],
    /// $DE02: bit 7 LED, bit 2 mode (1 = GAME from bit 0, 0 = from the boot jumper),
    /// bit 1 EXROM (1 = low), bit 0 GAME (1 = low).
    control: u8,
}

/// Retro Replay state (icomp wiki "Retro Replay" register description).
#[derive(Clone)]
struct RetroReplay {
    rom: Flash,
    ram: Box<[u8; 0x8000]>,
    /// Last $DE00 value (bank bits 3/4/7, RAM bit 5).
    ctrl: u8,
    /// $DE01 bits: 0 clockport, 1 AllowBank, 2 NoFreeze, 6 REU compatible.
    ext: u8,
    /// Bits 1, 2 and 6 of $DE01 are write-once (outside flash mode).
    ext_locked: bool,
    /// $DE00 bit 2: cartridge off until reset.
    disabled: bool,
    /// Nordic Replay (CRT subtype 1): $DE00 = RAM + "cart off" lines maps ROM at
    /// $8000 and RAM bank 0 at $A000 in 16K mode (Nordic Power compatibility).
    nordic: bool,
    /// Action Replay: no $DE01, no bank bit 7, 8K RAM, I/O1 = control register.
    ar: bool,
    /// Freeze button pressed, not yet acknowledged ($DE00 bit 6): Ultimax with only
    /// ROMH driven (rr-freeze real-HW dumps), NMI pulled.
    frozen: bool,
}

impl RetroReplay {
    fn bank(&self) -> usize {
        ((self.ctrl >> 3) & 3) as usize | ((self.ctrl >> 5) & 4) as usize
    }
    /// ROM bank at ROMH: with the RAM bit set, bank bits 3/4 select the RAM bank only
    /// unless AllowBank is set (rr-freeze real-HW dumps: ROMH shows ROM banks 0/4 for
    /// all eight values, with AllowBank all eight banks).
    fn romh_bank(&self) -> usize {
        if self.ram_on() && self.ext & 2 == 0 {
            self.bank() & 4
        } else {
            self.bank()
        }
    }
    fn ram_on(&self) -> bool {
        self.ctrl & 0x20 != 0
    }
    /// Nordic Power 16K mode (ROM at ROML, RAM bank 0 at ROMH).
    fn nordic_16k(&self) -> bool {
        self.nordic && self.ctrl & 0x23 == 0x22
    }
    fn ram_l(&self) -> usize {
        if self.ar {
            0
        } else {
            ((self.ctrl >> 3) & 3) as usize * 0x2000
        }
    }
    /// RAM bank in the I/O window: bank 0 unless AllowBank.
    fn ram_io(&self) -> usize {
        if self.ext & 2 != 0 { self.ram_l() } else { 0 }
    }
    fn rom_off(&self, addr: u16) -> u32 {
        (self.bank() * 0x2000) as u32 | (addr & 0x1FFF) as u32
    }
    fn romh_off(&self, addr: u16) -> u32 {
        (self.romh_bank() * 0x2000) as u32 | (addr & 0x1FFF) as u32
    }
    /// Lines for the current $DE00 value.
    fn lines(&self) -> (bool, bool) {
        if self.frozen {
            (false, true)
        } else if self.disabled {
            (true, true)
        } else if self.nordic_16k() {
            (false, false)
        } else {
            (self.ctrl & 1 == 0, self.ctrl & 2 != 0)
        }
    }
    /// Offset inside the 8K bank the I/O window shows, if `addr` is in it.
    fn io_window(&self, addr: u16) -> Option<u16> {
        if self.disabled || self.frozen {
            return None;
        }
        let reu = self.ext & 0x40 != 0;
        match addr {
            0xDF00..=0xDFFF if !reu => Some(0x1F00 | (addr & 0xFF)),
            0xDE02..=0xDEFF if reu => Some(0x1E00 | (addr & 0xFF)),
            _ => None,
        }
    }
    fn status(&self) -> u8 {
        // Bit 0 flash jumper, bit 2 freeze button: both off.
        (self.ctrl & 0x98) | (self.ext & 0x42)
    }
}

fn put(v: &mut Vec<Option<Bank>>, bank: usize, data: &[u8]) {
    if v.len() <= bank {
        v.resize(bank + 1, None);
    }
    let mut b = Box::new([0xFF; 0x2000]);
    if data.is_empty() {
        return;
    }
    // Smaller chips are mirrored (upper address lines not connected).
    for (i, x) in b.iter_mut().enumerate() {
        *x = data[i % data.len()];
    }
    // Shared between copies of the machine (run-ahead, rewind): ROM never changes.
    v[bank] = Some(Bank::from(b));
}

/// Our clean-room EasyAPI driver for 2 × Am29F040 (`eapi/eapi.asm`, built with acme).
pub const EAPI_DRIVER: &[u8] = include_bytes!("eapi/eapi.bin");
/// Offset of the EasyAPI area in the ROMH image (bank 0, $B800) and its size.
const EAPI_OFFSET: usize = 0x1800;
const EAPI_SIZE: usize = 0x300;

/// Insert the EasyAPI driver into a ROMH image whose EasyAPI area has only the
/// "EAPI" signature and is blank otherwise – what EasyProg (and other emulators)
/// do with such images. Images with a driver of their own stay untouched.
fn inject_eapi(romh: &mut [u8]) -> bool {
    let Some(area) = romh.get_mut(EAPI_OFFSET..EAPI_OFFSET + EAPI_SIZE) else {
        return false;
    };
    let blank = area[4..].iter().all(|&b| b == 0xFF) || area[4..].iter().all(|&b| b == 0);
    if area[..4] != EAPI_DRIVER[..4] || !blank {
        return false;
    }
    area.fill(0xFF);
    area[..EAPI_DRIVER.len()].copy_from_slice(EAPI_DRIVER);
    true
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
            // EasyFlash: reset = boot jumper (GAME low) with EXROM high – Ultimax.
            CartKind::EasyFlash => {
                game = false;
                exrom = true;
            }
            // Final Cartridge III: register 0 after reset – 16K mode, bank 0.
            CartKind::FinalCartridge3 => {
                game = false;
                exrom = false;
            }
            // Retro Replay, Action Replay: $DE00 = 0 after reset – 8K mode.
            CartKind::RetroReplay | CartKind::ActionReplay => {
                game = true;
                exrom = false;
            }
        }
        let image = |v: &mut Vec<Option<Bank>>, banks: usize| {
            let mut d = vec![0xFF; banks * 0x2000];
            for (i, b) in v.drain(..).enumerate().take(banks) {
                if let Some(b) = b {
                    d[i * 0x2000..(i + 1) * 0x2000].copy_from_slice(&b[..]);
                }
            }
            d
        };
        let board = match kind {
            CartKind::EasyFlash => Board::EasyFlash(Box::new(EasyFlash {
                lo: Flash::new(FlashType::Am29F040, &image(&mut roml, 64)),
                hi: Flash::new(FlashType::Am29F040, &{
                    let mut d = image(&mut romh, 64);
                    inject_eapi(&mut d);
                    d
                }),
                ram: [0; 256],
                control: 0,
            })),
            CartKind::RetroReplay => Board::RetroReplay(Box::new(RetroReplay {
                rom: Flash::new(FlashType::Am29F010, &image(&mut roml, 16)),
                ram: Box::new([0; 0x8000]),
                ctrl: 0,
                ext: 0,
                ext_locked: false,
                disabled: false,
                nordic: crt.hw_subtype == 1,
                ar: false,
                frozen: false,
            })),
            CartKind::ActionReplay => Board::RetroReplay(Box::new(RetroReplay {
                rom: Flash::new(FlashType::Am29F010, &image(&mut roml, 16)),
                ram: Box::new([0; 0x8000]),
                ctrl: 0,
                ext: 0,
                ext_locked: false,
                disabled: false,
                nordic: false,
                ar: true,
                frozen: false,
            })),
            _ => Board::Rom,
        };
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
            board,
            nmi: false,
            freeze_armed: false,
            crt_version: crt.version,
            crt_subtype: crt.hw_subtype,
            crt_lines: (crt.exrom, crt.game),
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
        self.nmi = false;
        self.freeze_armed = false;
        match &mut self.board {
            Board::EasyFlash(ef) => ef.control = 0,
            Board::RetroReplay(rr) => {
                rr.ctrl = 0;
                rr.ext = 0;
                rr.ext_locked = false;
                rr.disabled = false;
                rr.frozen = false;
            }
            Board::Rom => {}
        }
        if self.kind == CartKind::EpyxFastload {
            // Visible after reset so the KERNAL finds its CBM80 signature; the
            // signature check reads ROML and keeps it charged (verify).
            self.due = now + EPYX_HOLD_CYCLES;
        }
    }

    /// Plugged in / powered on: flash chips back in read mode, then reset.
    pub fn power_on(&mut self, now: u64) {
        match &mut self.board {
            Board::EasyFlash(ef) => {
                ef.lo.power_on();
                ef.hi.power_on();
            }
            Board::RetroReplay(rr) => rr.rom.power_on(),
            Board::Rom => {}
        }
        self.reset(now);
    }

    /// Flash contents changed since loading (or the last [`Cartridge::mark_saved`]).
    pub fn dirty(&self) -> bool {
        match &self.board {
            Board::EasyFlash(ef) => ef.lo.dirty || ef.hi.dirty,
            Board::RetroReplay(rr) => rr.rom.dirty,
            Board::Rom => false,
        }
    }

    pub fn mark_saved(&mut self) {
        match &mut self.board {
            Board::EasyFlash(ef) => {
                ef.lo.dirty = false;
                ef.hi.dirty = false;
            }
            Board::RetroReplay(rr) => rr.rom.dirty = false,
            Board::Rom => {}
        }
    }

    /// Whether the cartridge has writable flash (write-back makes sense).
    pub fn has_flash(&self) -> bool {
        match &self.board {
            Board::Rom => false,
            Board::RetroReplay(rr) => !rr.ar,
            Board::EasyFlash(_) => true,
        }
    }

    /// The cartridge has a freeze button.
    pub fn can_freeze(&self) -> bool {
        matches!(
            self.kind,
            CartKind::RetroReplay | CartKind::ActionReplay | CartKind::FinalCartridge3
        )
    }

    /// Press the freeze button: the cartridge pulls NMI; its freeze mapping (Ultimax,
    /// bank 0) follows when the CPU starts the interrupt ([`Cartridge::freeze_map`]) –
    /// switching at once would pull the ROM from under a program running in BASIC or
    /// KERNAL ROM before the NMI is taken. Returns false without a freeze button (or
    /// with the Retro Replay's NoFreeze bit set, rr-freeze readme: a real RR ignores
    /// the button then).
    pub fn freeze(&mut self) -> bool {
        let ok = match &self.board {
            Board::RetroReplay(rr) => rr.ar || rr.ext & 4 == 0,
            Board::Rom => self.kind == CartKind::FinalCartridge3,
            Board::EasyFlash(_) => false,
        };
        if ok {
            self.nmi = true;
            self.freeze_armed = true;
        }
        ok
    }

    /// The CPU has pushed its interrupt frame after a freeze: map the freeze code.
    pub fn freeze_map(&mut self) {
        self.freeze_armed = false;
        match &mut self.board {
            Board::RetroReplay(rr) => {
                rr.frozen = true;
                rr.disabled = false;
                rr.ctrl = 0;
                (self.game, self.exrom) = rr.lines();
                self.bank = rr.bank();
            }
            Board::Rom => {
                self.bank = 0;
                self.game = false;
                self.exrom = true;
                self.locked = false;
            }
            Board::EasyFlash(_) => {}
        }
    }

    /// The cartridge as a CRT image with the current flash contents (`None` for ROM
    /// cartridges). Erased banks are left out.
    pub fn to_crt(&self) -> Option<Crt> {
        let mut chips = Vec::new();
        let mut push = |data: &[u8], bank: usize, load: u16| {
            if data.iter().any(|&b| b != 0xFF) {
                chips.push(Chip {
                    kind: ChipKind::Flash,
                    bank: bank as u16,
                    load,
                    data: data.to_vec(),
                });
            }
        };
        let hw_type = match &self.board {
            Board::EasyFlash(ef) => {
                for b in 0..64 {
                    let r = b * 0x2000..(b + 1) * 0x2000;
                    push(&ef.lo.data[r.clone()], b, 0x8000);
                    push(&ef.hi.data[r], b, 0xA000);
                }
                32
            }
            Board::RetroReplay(rr) if rr.ar => return None,
            Board::RetroReplay(rr) => {
                for b in 0..8 {
                    push(&rr.rom.data[b * 0x2000..(b + 1) * 0x2000], b, 0x8000);
                }
                36
            }
            Board::Rom => return None,
        };
        Some(Crt {
            version: self.crt_version,
            hw_type,
            hw_subtype: self.crt_subtype,
            exrom: self.crt_lines.0,
            game: self.crt_lines.1,
            name: self.name.clone(),
            chips,
        })
    }

    pub fn banks(&self) -> usize {
        match &self.board {
            Board::EasyFlash(_) => 64,
            Board::RetroReplay(_) => 8,
            Board::Rom => self.roml.len().max(self.romh.len()).max(1),
        }
    }

    fn sel(&self, v: &[Option<Bank>], addr: u16) -> Option<u8> {
        v.get(self.bank)?
            .as_ref()
            .map(|b| b[(addr & 0x1FFF) as usize])
    }

    fn ef_off(&self, addr: u16) -> u32 {
        (self.bank as u32) << 13 | (addr & 0x1FFF) as u32
    }

    /// Side-effect-free ROML read ($8000-$9FFF); `None` = nothing drives the bus.
    pub fn peek_roml(&self, addr: u16, now: u64) -> Option<u8> {
        match &self.board {
            Board::Rom => self.sel(&self.roml, addr),
            Board::EasyFlash(ef) => Some(ef.lo.peek(self.ef_off(addr), now)),
            Board::RetroReplay(rr) if rr.frozen => None,
            Board::RetroReplay(rr) if rr.ram_on() && !rr.nordic_16k() => {
                Some(rr.ram[rr.ram_l() | (addr & 0x1FFF) as usize])
            }
            Board::RetroReplay(rr) => Some(rr.rom.peek(rr.rom_off(addr), now)),
        }
    }

    /// Ultimax gap ($1000-$7FFF, $A000-$CFFF) driven by the cartridge: the Nordic
    /// Replay frozen in Nordic Power mode keeps its RAM at $A000 (rr-freeze real-HW
    /// dumps of the Nordic Replay).
    pub fn peek_open(&self, addr: u16) -> Option<u8> {
        match &self.board {
            Board::RetroReplay(rr) if rr.frozen && rr.nordic_16k() && addr & 0xE000 == 0xA000 => {
                Some(rr.ram[rr.ram_io() | (addr & 0x1FFF) as usize])
            }
            _ => None,
        }
    }

    pub fn write_open(&mut self, addr: u16, value: u8) {
        if let Board::RetroReplay(rr) = &mut self.board
            && rr.frozen
            && rr.nordic_16k()
            && addr & 0xE000 == 0xA000
        {
            rr.ram[rr.ram_io() | (addr & 0x1FFF) as usize] = value;
        }
    }

    /// Side-effect-free ROMH read ($A000-$BFFF or $E000-$FFFF in Ultimax mode).
    pub fn peek_romh(&self, addr: u16, now: u64) -> Option<u8> {
        match &self.board {
            Board::EasyFlash(ef) => Some(ef.hi.peek(self.ef_off(addr), now)),
            Board::RetroReplay(rr) if rr.nordic_16k() && !rr.frozen => {
                Some(rr.ram[rr.ram_io() | (addr & 0x1FFF) as usize])
            }
            // One 8K bank shows at ROML and ROMH.
            Board::RetroReplay(rr) => Some(rr.rom.peek(rr.romh_off(addr), now)),
            Board::Rom => match self.kind {
                // Ocean boards without a separate ROMH chip mirror the ROML bank (verify).
                CartKind::Ocean => self
                    .sel(&self.romh, addr)
                    .or_else(|| self.sel(&self.roml, addr)),
                _ => self.sel(&self.romh, addr),
            },
        }
    }

    pub fn read_roml(&mut self, addr: u16, now: u64) -> Option<u8> {
        if self.kind == CartKind::EpyxFastload {
            self.due = now + EPYX_HOLD_CYCLES;
        }
        let off = self.ef_off(addr);
        match &mut self.board {
            Board::EasyFlash(ef) => Some(ef.lo.read(off, now)),
            Board::RetroReplay(rr) if !rr.frozen && !(rr.ram_on() && !rr.nordic_16k()) => {
                let o = rr.rom_off(addr);
                Some(rr.rom.read(o, now))
            }
            _ => self.peek_roml(addr, now),
        }
    }

    pub fn read_romh(&mut self, addr: u16, now: u64) -> Option<u8> {
        let off = self.ef_off(addr);
        match &mut self.board {
            Board::EasyFlash(ef) => Some(ef.hi.read(off, now)),
            Board::RetroReplay(rr) if !rr.nordic_16k() || rr.frozen => {
                let o = rr.romh_off(addr);
                Some(rr.rom.read(o, now))
            }
            _ => self.peek_romh(addr, now),
        }
    }

    /// Side-effect-free I/O1/I/O2 read ($DE00-$DFFF).
    pub fn peek_io(&self, addr: u16, now: u64) -> Option<u8> {
        match &self.board {
            Board::EasyFlash(ef) if addr >= 0xDF00 => Some(ef.ram[(addr & 0xFF) as usize]),
            Board::EasyFlash(_) => None,
            Board::RetroReplay(rr) if rr.disabled => None,
            // Action Replay: I/O1 is the write-only control register.
            Board::RetroReplay(rr) if rr.ar && addr < 0xDF00 => None,
            Board::RetroReplay(rr) if addr <= 0xDE01 => Some(rr.status()),
            Board::RetroReplay(rr) => {
                let o = rr.io_window(addr)?;
                Some(if rr.ram_on() {
                    rr.ram[rr.ram_io() | o as usize]
                } else {
                    rr.rom.peek(rr.rom_off(o), now)
                })
            }
            Board::Rom => match self.kind {
                CartKind::EpyxFastload if addr >= 0xDF00 => self
                    .roml
                    .first()?
                    .as_ref()
                    .map(|b| b[0x1F00 | (addr & 0xFF) as usize]),
                // Final Cartridge III: the last two pages of the ROML bank, whatever
                // the lines say (its fast loader runs from there with the cart "off").
                CartKind::FinalCartridge3 => self.sel(&self.roml, 0x1E00 | (addr & 0x1FF)),
                _ => None,
            },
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
        self.peek_io(addr, now)
    }

    pub fn write_io(&mut self, addr: u16, value: u8) {
        let io1 = addr < 0xDF00;
        let n = self.banks();
        match &mut self.board {
            Board::EasyFlash(ef) => {
                match addr {
                    0xDF00..=0xDFFF => ef.ram[(addr & 0xFF) as usize] = value,
                    // Registers decoded at $DE00 and $DE02 only (verify mirrors).
                    0xDE00 => self.bank = (value & 0x3F) as usize,
                    0xDE02 => {
                        ef.control = value & 0x87;
                        // Mode 0: GAME follows the boot jumper (low).
                        self.game = value & 4 != 0 && value & 1 == 0;
                        self.exrom = value & 2 == 0;
                    }
                    _ => {}
                }
                return;
            }
            Board::RetroReplay(rr) => {
                if rr.disabled {
                    return;
                }
                // The Action Replay decodes its register in all of I/O1.
                let addr = if rr.ar && io1 { 0xDE00 } else { addr };
                match addr {
                    0xDE00 => {
                        rr.ctrl = if rr.ar { value & 0x7F } else { value };
                        if rr.frozen && value & 0x40 != 0 {
                            // Freeze acknowledged: back to the lines of the register.
                            rr.frozen = false;
                            self.nmi = false;
                        }
                        rr.disabled = !rr.frozen && value & 4 != 0;
                    }
                    0xDE01 if rr.ar => {}
                    0xDE01 => {
                        // Bank bits mirror into $DE00; bits 1/2/6 only once.
                        rr.ctrl = (rr.ctrl & !0x98) | (value & 0x98);
                        let keep = if rr.ext_locked { 0x46 } else { 0 };
                        rr.ext = (rr.ext & keep) | (value & 0x47 & !keep);
                        rr.ext_locked = true;
                    }
                    _ => {
                        if let Some(o) = rr.io_window(addr)
                            && rr.ram_on()
                        {
                            rr.ram[rr.ram_io() | o as usize] = value;
                        }
                    }
                }
                (self.game, self.exrom) = rr.lines();
                self.bank = rr.bank();
                return;
            }
            Board::Rom => {}
        }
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
            CartKind::FinalCartridge3 if addr == 0xDFFF && !self.locked => {
                self.bank = (value & 3) as usize % n;
                self.exrom = value & 0x10 != 0;
                self.game = value & 0x20 != 0;
                self.nmi = value & 0x40 == 0;
                self.locked = value & 0x80 != 0;
            }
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

    /// Write with ROML selected ($8000-$9FFF): `ultimax` = the PLA routes the write
    /// to the cartridge only, otherwise (8K/16K mode) the C64 RAM below gets it too.
    /// Returns whether the C64 RAM is written. ROM ignores the write.
    pub fn write_roml(&mut self, addr: u16, value: u8, now: u64, ultimax: bool) -> bool {
        let off = self.ef_off(addr);
        match &mut self.board {
            // Flash only sees writes in Ultimax mode (EAPI switches to it to program).
            Board::EasyFlash(ef) if ultimax => ef.lo.write(off, value, now),
            // The Retro Replay's RAM takes ROML writes only in Ultimax mode; the Nordic
            // Replay also in 8K/16K mode (aracidtest arramtest2, VICE C64/carts).
            Board::RetroReplay(rr) if rr.ram_on() && !rr.nordic_16k() && (ultimax || rr.nordic) => {
                rr.ram[rr.ram_l() | (addr & 0x1FFF) as usize] = value;
            }
            _ => {}
        }
        !ultimax
    }

    /// Write with ROMH selected ($A000-$BFFF in 16K mode, $E000-$FFFF in Ultimax);
    /// returns whether the C64 RAM is written as well.
    pub fn write_romh(&mut self, addr: u16, value: u8, now: u64, ultimax: bool) -> bool {
        let off = self.ef_off(addr);
        match &mut self.board {
            Board::EasyFlash(ef) if ultimax => ef.hi.write(off, value, now),
            // Nordic Power mode: $A000 writes reach the cartridge RAM only (real Nordic
            // Power and Nordic Replay, VICE `nordicpower` readme).
            Board::RetroReplay(rr) if rr.nordic_16k() && !rr.frozen => {
                rr.ram[rr.ram_io() | (addr & 0x1FFF) as usize] = value;
                return false;
            }
            _ => {}
        }
        !ultimax
    }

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

    /// The Retro Replay asserts GAME in φ2 only: in its Ultimax mode the VIC's φ1
    /// fetches see the normal map, its φ2 fetches Ultimax with no ROM driving ROMH
    /// (`C64/carts/ultimax` readme and real-HW reference, `ultimax-vic-rr`).
    pub fn game_phi2_only(&self) -> bool {
        matches!(self.board, Board::RetroReplay(_))
    }

    /// Upper 4K of the current ROMH bank: what the VIC sees at $3000-$3FFF of every
    /// bank in Ultimax mode (flash status reads are not modelled for the VIC).
    pub fn vic_romh(&self) -> Option<&[u8; 0x1000]> {
        let slice = match &self.board {
            Board::EasyFlash(ef) => {
                let o = self.bank * 0x2000 + 0x1000;
                &ef.hi.data[o..o + 0x1000]
            }
            // The Retro Replay drives ROMH for CPU cycles only: in Ultimax mode the VIC
            // sees nothing there (`C64/carts/ultimax` readme, real-HW reference).
            Board::RetroReplay(_) => return None,
            Board::Rom => &self.romh.get(self.bank)?.as_ref()?[0x1000..],
        };
        slice.try_into().ok()
    }
}

crate::unit_enum!(CartKind {
    Normal,
    SimonsBasic,
    Ocean,
    FunPlay,
    SuperGames,
    EpyxFastload,
    C64gs,
    Dinamic,
    MagicDesk,
    EasyFlash,
    RetroReplay,
    ActionReplay,
    FinalCartridge3,
});

impl crate::state::Field for Cartridge {
    fn field(&mut self, s: &mut crate::state::Snap) {
        let Cartridge {
            kind,
            name,
            roml,
            romh,
            init_game,
            init_exrom,
            game,
            exrom,
            bank,
            locked,
            due,
            board,
            nmi,
            freeze_armed,
            crt_version,
            crt_subtype,
            crt_lines,
        } = self;
        kind.field(s);
        name.field(s);
        roml.field(s);
        romh.field(s);
        init_game.field(s);
        init_exrom.field(s);
        game.field(s);
        exrom.field(s);
        bank.field(s);
        locked.field(s);
        due.field(s);
        board.field(s);
        crt_version.field(s);
        crt_subtype.field(s);
        crt_lines.field(s);
        // Freeze (format 8).
        if s.format() >= 8 {
            nmi.field(s);
            freeze_armed.field(s);
        } else if s.loading() {
            *nmi = false;
            *freeze_armed = false;
        }
    }
}

impl crate::state::Blank for Cartridge {
    fn blank() -> Self {
        Cartridge {
            kind: CartKind::Normal,
            name: String::new(),
            roml: Vec::new(),
            romh: Vec::new(),
            init_game: true,
            init_exrom: true,
            game: true,
            exrom: true,
            bank: 0,
            locked: false,
            due: 0,
            board: Board::Rom,
            nmi: false,
            freeze_armed: false,
            crt_version: 0,
            crt_subtype: 0,
            crt_lines: (true, true),
        }
    }
}

impl crate::state::Field for Board {
    fn field(&mut self, s: &mut crate::state::Snap) {
        use crate::state::Blank;
        let tag = match self {
            Board::Rom => 0,
            Board::EasyFlash(_) => 1,
            Board::RetroReplay(_) => 2,
        };
        let t = s.tag(tag, 3);
        if s.loading() && t != tag {
            *self = match t {
                0 => Board::Rom,
                1 => Board::EasyFlash(Box::new(EasyFlash {
                    lo: Flash::blank(),
                    hi: Flash::blank(),
                    ram: [0; 256],
                    control: 0,
                })),
                _ => Board::RetroReplay(Box::new(RetroReplay {
                    rom: Flash::blank(),
                    ram: Box::new([0; 0x8000]),
                    ctrl: 0,
                    ext: 0,
                    ext_locked: false,
                    disabled: false,
                    nordic: false,
                    ar: false,
                    frozen: false,
                })),
            };
        }
        match self {
            Board::Rom => {}
            Board::EasyFlash(b) => b.field(s),
            Board::RetroReplay(b) => b.field(s),
        }
    }
}

crate::fields!(EasyFlash {
    lo,
    hi,
    ram,
    control
});
impl crate::state::Field for RetroReplay {
    fn field(&mut self, s: &mut crate::state::Snap) {
        let RetroReplay {
            rom,
            ram,
            ctrl,
            ext,
            ext_locked,
            disabled,
            nordic,
            ar,
            frozen,
        } = self;
        rom.field(s);
        ram.field(s);
        ctrl.field(s);
        ext.field(s);
        ext_locked.field(s);
        disabled.field(s);
        nordic.field(s);
        // Action Replay and freeze (format 8).
        if s.format() >= 8 {
            ar.field(s);
            frozen.field(s);
        } else if s.loading() {
            *ar = false;
            *frozen = false;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
        assert_eq!(c.peek_roml(0x8000, 0), Some(0));
        assert_eq!(c.peek_romh(0xA000, 0), Some(2));
        assert_eq!(c.peek_romh(0xBFFF, 0), Some(3));
    }

    #[test]
    fn ocean_banks() {
        let chips = (0..8).map(|b| (b, 0x8000, 0x2000)).collect();
        let mut c = Cartridge::from_crt(&crt(5, false, true, chips)).unwrap();
        c.write_io(0xDE00, 5);
        assert_eq!(c.peek_roml(0x8000, 0), Some(5 * 16));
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
        assert_eq!(f.peek_roml(0x8000, 0), Some(0x90));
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
        assert!(Cartridge::from_crt(&crt(2, false, true, vec![(0, 0x8000, 0x2000)])).is_err());
    }
}
