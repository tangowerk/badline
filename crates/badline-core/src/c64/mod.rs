//! The C64 (PAL breadbin): 6510 + PLA memory map, color RAM and I/O dispatch.
//!
//! SID: digital part in [`sid`] (M6a/M6b), 6581 filter in [`sid_filter`] (M6c).

pub mod cart;
pub mod cia;
pub mod datasette;
pub mod debug;
pub mod detect;
pub mod flash;
pub mod input;
pub mod kernal;
pub mod lag;
pub mod modem;
pub mod palette;
pub mod pla;
pub mod port;
pub mod psid;
pub mod rip;
pub mod roms;
pub mod sid;
pub mod sid_filter;
pub mod sid_output;
pub mod sids;
mod traps;
pub mod vic;
pub mod wic64;

use crate::cpu::{Bus, Cpu};
use crate::drive::{self, DosRom, Drive, Iec};
use crate::machine::Machine;
use cia::{Cia, CiaModel};
use input::{Input, Typer};
use pla::{Lines, Map, Target};
use port::CpuPort;
pub use roms::Roms;
use sid::Sid;
use vic::{Vic, VicMem};

/// PAL φ2 clock in Hz (17.734475 MHz / 18).
pub const PAL_CLOCK_HZ: u32 = 985_248;
/// Power-line frequency feeding the CIA TOD pins on PAL machines.
pub const PAL_TOD_HZ: u32 = 50;

/// Periodic drive catch-up with the parallel cable (C64 cycles): bounds the FLAG2
/// delay for code that waits without touching CIA2 (an NMI on FLAG2).
const PAR_SYNC_CYCLES: u64 = 16;

/// Everything on the CPU's side of the bus.
#[derive(Clone)]
pub struct C64Bus {
    pub ram: Box<[u8; 0x10000]>,
    /// 1K × 4 bit color RAM (upper nibble unused, stored as 0).
    pub color: Box<[u8; 0x400]>,
    pub roms: Roms,
    pub port: CpuPort,
    /// Cartridge port lines, `true` = high (inactive).
    pub game: bool,
    pub exrom: bool,
    /// Cartridge in the expansion port (drives GAME/EXROM, ROML/ROMH, I/O1/I/O2).
    pub cart: Option<Box<cart::Cartridge>>,
    /// What the VIC sees instead of RAM (see [`VicMem::rom_sel`]), per PLA mode.
    vic_rom_sel: u16,
    vic_rom_banks: u16,
    /// The same for the VIC's φ2 accesses (they differ when a cartridge asserts GAME
    /// in φ2 only), and whether nothing drives the ROM area then.
    vic2_rom_sel: u16,
    vic2_rom_banks: u16,
    vic2_open: bool,
    pub vic: Vic,
    pub sid: Sid,
    /// More SID chips at their own addresses (dual/triple SID; empty = the stock
    /// machine). Each one answers its 32-byte window; the first SID keeps the rest of
    /// $D400-$D7FF.
    pub extra_sids: Vec<sids::ExtraSid>,
    pub cia1: Cia,
    pub cia2: Cia,
    pub input: Input,
    /// Serial bus with the attached drives (caught up lazily, see [`drive`]).
    pub iec: Iec,
    /// Last value written to $D7FF (VICE debug-cartridge exit code used by test
    /// programs: $00 = pass, $FF = fail).
    pub exit_code: Option<u8>,
    /// Value left on the data bus by the VIC's φ1 fetch; seen on reads of unmapped
    /// addresses (open bus) and in the upper nibble of color RAM reads.
    pub phi1_data: u8,
    /// Last value on the data bus in a CPU cycle (read, write, or the byte at the
    /// address of a read stalled by RDY).
    pub cpu_data: u8,
    /// Current cycle (for time-dependent behaviour like floating port bits).
    pub now: u64,
    /// CIA1 PA6/PA7 as last applied to the POT mux (`update_pots`).
    pot_mux: u8,
    map: Map,
    /// Datasette on the cassette port and the next cycle it needs service
    /// (`u64::MAX` while nothing moves).
    pub tape: Box<datasette::Datasette>,
    /// Next cycle the datasette or the modem needs service (`u64::MAX` = none).
    tape_next: u64,
    /// Next periodic drive catch-up while the parallel cable is plugged in (FLAG2
    /// reaches the C64 even when it does not touch CIA2); saved from format 11.
    par_next: u64,
    /// Modem on the user port or as a SwiftLink cartridge (#77).
    pub modem: Option<Box<modem::Modem>>,
    /// The modem's ACIA or the cartridge (freeze button, FC3 register) pulls NMI.
    modem_nmi: bool,
    /// WiC64 on the user port (#61).
    pub wic64: Option<Box<wic64::Wic64>>,
    /// One C64 cycle in drive time base units (PAL/NTSC, follows the VIC model; not
    /// saved, see [`C64::apply_clock`]).
    cycle_units: u64,
    /// Changes of the serial bus lines the C64 drives (CIA2 PA3-PA5: ATN, CLK,
    /// DATA), wrapping. Host-side load detection only (auto-warp); not saved.
    pub iec_toggles: u32,
}

/// Deterministic power-on RAM pattern of a C64C (ASSY 250469 R4, OKI M41464 RAMs,
/// measured by gpz – VICE `C64/raminitpattern` readme): repeating
/// $00,$00,$FF,$FF,$FF,$FF,$00,$00, inverted in $4000-$7FFF and $C000-$FFFF. The
/// readme lists it among the two real-machine patterns that pass all four of its
/// tests; the non-inverted variant leaves $FF in the RAM under $D012, which Lorenz
/// trap16/17 read as raster register (their wait loop runs with I/O banked out for
/// opcodes $8B/$AB) and then never leave. Real machines vary (verify per board).
pub fn power_on_ram(addr: u16) -> u8 {
    let v = if (addr.wrapping_add(2) >> 2) & 1 == 0 {
        0x00
    } else {
        0xFF
    };
    if addr & 0x4000 != 0 { !v } else { v }
}

impl C64Bus {
    pub fn new(roms: Roms) -> Self {
        let mut ram = Box::new([0u8; 0x10000]);
        for (a, b) in ram.iter_mut().enumerate() {
            *b = power_on_ram(a as u16);
        }
        let mut bus = C64Bus {
            ram,
            color: Box::new([0; 0x400]),
            roms,
            port: CpuPort::new(),
            game: true,
            exrom: true,
            cart: None,
            vic_rom_sel: 0x1000,
            vic_rom_banks: 0x4000,
            vic2_rom_sel: 0x1000,
            vic2_rom_banks: 0x4000,
            vic2_open: false,
            vic: Vic::new(),
            sid: Sid::new(),
            extra_sids: Vec::new(),
            cia1: Cia::new(CiaModel::Old),
            cia2: Cia::new(CiaModel::Old),
            input: Input::default(),
            iec: Iec::default(),
            exit_code: None,
            phi1_data: 0xFF,
            cpu_data: 0xFF,
            now: 0,
            pot_mux: 3,
            map: pla::decode(Lines::from_mode(31)),
            tape: Box::default(),
            tape_next: u64::MAX,
            par_next: 0,
            modem: None,
            modem_nmi: false,
            wic64: None,
            cycle_units: drive::C64_CYCLE_UNITS,
            iec_toggles: 0,
        };
        bus.update_map();
        bus
    }

    /// Recompute the datasette's next event and sense line after a change.
    /// Also covers the cartridge's NMI and an armed freeze (served every cycle until
    /// the CPU has pushed its interrupt frame), so the per-cycle path needs no check
    /// of its own.
    pub(crate) fn tape_sync(&mut self) {
        let modem = self.modem.as_ref().map_or(u64::MAX, |m| m.next);
        let modem = self.wic64.as_ref().map_or(modem, |w| modem.min(w.next()));
        let modem = if self.iec.par.0.is_some() {
            modem.min(self.par_next)
        } else {
            modem
        };
        let armed = self.cart.as_ref().is_some_and(|c| c.freeze_armed);
        self.tape_next = if armed {
            0
        } else {
            self.tape.next_event().min(modem)
        };
        self.port.cassette_sense = self.tape.sense();
        self.modem_nmi =
            self.modem.as_ref().is_some_and(|m| m.nmi) || self.cart.as_ref().is_some_and(|c| c.nmi);
    }

    /// Datasette event due in cycle `now` (before the CPU access): read pulses go
    /// to CIA1 FLAG.
    #[cold]
    #[inline(never)]
    fn tape_service(&mut self, cpu: &crate::cpu::Cpu) {
        let now = self.now;
        // Freeze: the cartridge maps its freeze code once the CPU has pushed its
        // interrupt frame (served here, before the vector fetch).
        if let Some(c) = &mut self.cart
            && c.freeze_armed
            && cpu.pushed_for_interrupt()
        {
            c.freeze_map();
            self.sync_cart();
        }
        if now >= self.tape.next_event() && self.tape.service(now) > 0 {
            self.cia1.sync(now);
            self.cia1.flag();
        }
        if let Some(m) = &mut self.modem
            && now >= m.next
            && m.service(now)
        {
            // RXD start bit on the user port: FLAG of CIA2.
            self.cia2.sync(now);
            self.cia2.flag();
        }
        if let Some(w) = &mut self.wic64
            && w.service(now)
        {
            self.cia2.sync(now);
            self.cia2.flag();
        }
        if self.iec.par.0.is_some() && now >= self.par_next {
            self.par_next = now + PAR_SYNC_CYCLES;
            self.sync_drives_read();
            self.par_flag();
        }
        self.tape_sync();
    }

    /// A CIA2 register write (not $DD00/$DD02) with the parallel cable: the drive
    /// sees port B change at the end of the cycle; a $DD01 access strobes PC2.
    #[cold]
    fn par_write(&mut self, reg: u8, value: u8) {
        self.sync_drives_write();
        self.cia2.write(reg, value);
        let r = reg & 0x0F;
        if r == 1 || r == 3 {
            self.iec.par_set_pb(self.cia2.pb_out());
        }
        if r == 1 {
            self.par_strobe();
            if self.wic64.is_some() {
                let pins = self.cia_port(2, 1).unwrap_or(0xFF);
                self.wic64_strobe(pins);
            }
        }
    }

    /// FLAG2 from the parallel cable's CA2, after the drives caught up.
    #[inline]
    fn par_flag(&mut self) {
        if self.iec.par_take_flag() {
            self.cia2.sync(self.now);
            self.cia2.flag();
        }
    }

    /// PC2 after a $DD01 access: low in the next cycle, high again after it.
    #[cold]
    fn par_strobe(&mut self) {
        let rise = (self.now + 2) * self.cycle_units;
        self.iec.par_strobe(rise);
    }

    /// PC2 pulse after a $DD01 access with `pins` on port B: the WiC64's strobe.
    #[cold]
    #[inline(never)]
    fn wic64_strobe(&mut self, pins: u8) {
        let pa2 = self.cia2.pa_out() & 0x04 != 0;
        if let Some(w) = &mut self.wic64 {
            w.strobe(self.now, pins, pa2);
            self.tape_sync();
        }
    }

    /// The extra SID answering `addr` (an I/O address), if any.
    #[inline]
    fn extra_sid(&self, addr: u16) -> Option<usize> {
        if self.extra_sids.is_empty() {
            return None;
        }
        self.extra_sids.iter().position(|x| x.base == addr & 0xFFE0)
    }

    /// The modem's ACIA, if it answers at `addr` (I/O1/I/O2, mirrored every 4 bytes).
    /// A cartridge using the same page wins: a SwiftLink is a cartridge itself, so
    /// on a real C64 only one of them is plugged in (see [`C64::io_conflict`]).
    #[inline]
    fn acia_at(&self, addr: u16) -> bool {
        self.modem
            .as_ref()
            .and_then(|m| m.iface.acia_page())
            .is_some_and(|p| {
                addr & 0xFF00 == p && !self.cart.as_ref().is_some_and(|c| c.kind.uses_io(p))
            })
    }

    pub fn lines(&self) -> Lines {
        let p = self.port.pins();
        Lines {
            loram: p & 1 != 0,
            hiram: p & 2 != 0,
            charen: p & 4 != 0,
            game: self.game,
            exrom: self.exrom,
        }
    }

    /// Recompute the PLA routing (after port or cartridge line changes).
    pub fn update_map(&mut self) {
        let l = self.lines();
        self.map = pla::decode(l);
        // Ultimax: the VIC sees ROMH's upper 4K at $3000-$3FFF of every bank and no
        // character ROM (C64/carts/ultimax *-vic-ef pass).
        (self.vic_rom_sel, self.vic_rom_banks) = if l.ultimax() {
            (0x3000, 0)
        } else {
            (0x1000, 0x4000)
        };
        (self.vic2_rom_sel, self.vic2_rom_banks, self.vic2_open) =
            (self.vic_rom_sel, self.vic_rom_banks, false);
        if l.ultimax() && self.cart.as_ref().is_some_and(|c| c.game_phi2_only()) {
            // GAME low only in φ2: φ1 fetches see the normal map, φ2 fetches Ultimax
            // with nothing at ROMH (the bus keeps the φ1 byte).
            (self.vic_rom_sel, self.vic_rom_banks) = (0x1000, 0x4000);
            self.vic2_open = true;
        }
    }

    /// Take over the cartridge's lines and next event after an access or reset.
    #[inline]
    fn sync_cart(&mut self) {
        if let Some(c) = &self.cart
            && (c.game, c.exrom) != (self.game, self.exrom)
        {
            self.game = c.game;
            self.exrom = c.exrom;
            self.update_map();
        }
        // NMI and armed freeze ride on the event mechanism (`tape_sync`).
        let cart = self.cart.as_ref().is_some_and(|c| c.nmi || c.freeze_armed);
        if cart || self.modem_nmi || self.tape_next == 0 {
            self.tape_sync();
        }
    }

    /// Press the cartridge's freeze button (Retro Replay, Action Replay, Final
    /// Cartridge III); false without one.
    pub fn freeze_cart(&mut self) -> bool {
        let Some(c) = &mut self.cart else {
            return false;
        };
        let done = c.freeze();
        self.sync_cart();
        done
    }

    /// Plug in (or with `None` pull out) a cartridge; the lines follow at once. A real
    /// machine needs a power cycle around this – the caller decides.
    pub fn set_cartridge(&mut self, cart: Option<cart::Cartridge>) {
        self.cart = cart.map(Box::new);
        let now = self.now;
        if let Some(c) = &mut self.cart {
            c.power_on(now);
        }
        if self.cart.is_none() {
            self.game = true;
            self.exrom = true;
            self.update_map();
        }
        self.sync_cart();
    }

    /// Cartridge reset line (with the C64's reset).
    pub fn reset_cart(&mut self) {
        let now = self.now;
        if let Some(c) = &mut self.cart {
            c.reset(now);
        }
        self.sync_cart();
    }

    /// Apply time-driven cartridge line changes up to now (the Epyx capacitor). They
    /// are applied lazily: only ROML reads can tell (the VIC never sees ROML), so the
    /// ROML paths check expiry themselves; call this before inspecting the lines.
    pub fn settle_cart(&mut self) {
        let now = self.now;
        if let Some(c) = &mut self.cart {
            c.event(now);
        }
        self.sync_cart();
    }

    /// ROM the VIC sees in place of RAM in the current PLA mode.
    /// (Free function over disjoint fields so `vic` can be borrowed mutably.)
    #[inline]
    fn vic_rom<'a>(
        sel: u16,
        chargen: &'a [u8; 0x1000],
        cart: &'a Option<Box<cart::Cartridge>>,
    ) -> &'a [u8; 0x1000] {
        static OPEN: [u8; 0x1000] = [0xFF; 0x1000];
        if sel == 0x1000 {
            chargen
        } else {
            cart.as_ref().and_then(|c| c.vic_romh()).unwrap_or(&OPEN)
        }
    }

    pub fn set_cartridge_lines(&mut self, game: bool, exrom: bool) {
        self.game = game;
        self.exrom = exrom;
        self.update_map();
    }

    /// Side-effect-free CPU-view read (debugger peek).
    pub fn peek(&self, addr: u16) -> u8 {
        match addr {
            0 => self.port.ddr,
            1 => self.port.read_data(self.now),
            _ => self.read_target(self.map.read[(addr >> 12) as usize], addr),
        }
    }

    /// CIA1 port pins: chip outputs combined with keyboard matrix and joysticks.
    pub fn cia1_pins(&self) -> (u8, u8) {
        self.input.cia1_pins(self.cia1.pa_out(), self.cia1.pb_out())
    }

    /// IEC lines the C64 pulls low: CIA2 PA3/4/5 drive ATN/CLK/DATA through inverters.
    #[inline]
    pub fn c64_iec_pulls(&self) -> u8 {
        let out = self.cia2.pa_out();
        let mut p = 0;
        if out & 0x08 != 0 {
            p |= drive::IEC_ATN;
        }
        if out & 0x10 != 0 {
            p |= drive::IEC_CLK;
        }
        if out & 0x20 != 0 {
            p |= drive::IEC_DATA;
        }
        p
    }

    /// CIA2 port A pins: bits 6/7 read the CLK/DATA lines (as of the drives' last
    /// catch-up – reads of $DD00 sync first).
    pub fn cia2_pa_pins(&self) -> u8 {
        let c64 = self.c64_iec_pulls();
        let lines = c64 | self.iec.pulls(c64 & drive::IEC_ATN != 0);
        let mut pins = self.cia2.pa_out();
        if lines & drive::IEC_CLK != 0 {
            pins &= !0x40;
        }
        if lines & drive::IEC_DATA != 0 {
            pins &= !0x80;
        }
        pins
    }

    /// Before a CIA2 port read in the current cycle: run the drive cycles that end
    /// before the CIA samples its pins.
    ///
    /// IEC sync offsets (common time base, see [`drive`]): a CIA2 port read samples the
    /// lines half a C64 cycle before the cycle ends; a drive cycle still misses a C64 write
    /// if it ends up to a quarter C64 cycle after the C64 cycle of the write. Calibrated by
    /// a sweep over VICE `drive/selftest`, `openbus`, `iecdelay`, `interrupts/timera` and
    /// `viavarious/via1`: every combination with 0.4 <= read + write <= 1.0 cycles passes,
    /// this is the middle (verify against real hardware).
    /// The offsets are fractions of `cycle_units` (PAL/NTSC).
    #[inline]
    fn sync_drives_read(&mut self) {
        let c64 = self.c64_iec_pulls();
        let t = (self.now + 1) * self.cycle_units - self.cycle_units / 2;
        self.iec.catch_up(t, c64);
        if self.iec.par.0.is_some() {
            self.par_flag();
        }
    }

    /// Before a CIA2 port write in the current cycle (the outputs change at its end):
    /// run the drive cycles that sample their pins before that.
    #[inline]
    fn sync_drives_write(&mut self) {
        let c64 = self.c64_iec_pulls();
        let t = (self.now + 1) * self.cycle_units + self.cycle_units / 4;
        self.iec.catch_up(t, c64);
        if self.iec.par.0.is_some() {
            self.par_flag();
        }
    }

    fn cia_port(&self, cia: u8, reg: u8) -> Option<u8> {
        match (cia, reg & 0x0F) {
            (1, 0) => Some(self.cia1_pins().0),
            (1, 1) => Some(self.cia1_pins().1),
            (2, 0) => Some(self.cia2_pa_pins()),
            (2, 1) => {
                let modem = self
                    .modem
                    .as_ref()
                    .filter(|m| m.iface == modem::Interface::Userport)
                    .map(|m| m.pb_pins());
                let wic = self.wic64.as_ref().map(|w| w.pb_pins());
                let par = self.iec.par.0.is_some().then(|| self.iec.par_pa_out());
                match (modem, wic, par) {
                    (None, None, None) => None,
                    (a, b, c) => Some(
                        self.cia2.peek_at(1, self.now)
                            & a.unwrap_or(0xFF)
                            & b.unwrap_or(0xFF)
                            & c.unwrap_or(0xFF),
                    ),
                }
            }
            _ => None,
        }
    }

    fn read_target(&self, t: Target, addr: u16) -> u8 {
        match t {
            Target::Ram => self.ram[addr as usize],
            Target::Basic => self.roms.basic[(addr & 0x1FFF) as usize],
            Target::Kernal => self.roms.kernal[(addr & 0x1FFF) as usize],
            Target::Char => self.roms.chargen[(addr & 0x0FFF) as usize],
            Target::Io => self.io_read(addr),
            Target::RomL | Target::RomH => self.cart_peek(t, addr),
            Target::Open => self.open_peek(addr),
            Target::RamRomL | Target::RamRomH => self.phi1_data,
        }
    }

    /// Side-effect-free read of the I/O area ($D000-$DFFF) regardless of banking.
    pub fn io_peek(&self, addr: u16) -> u8 {
        self.io_read(addr)
    }

    fn io_read(&self, addr: u16) -> u8 {
        let reg = addr as u8;
        if let Some(i) = self.extra_sid(addr) {
            return self.extra_sids[i].sid.peek(reg, self.now);
        }
        match (addr >> 8) & 0x0F {
            0x0..=0x3 => self.vic.peek(reg),
            0x4..=0x7 => self.sid.peek(reg, self.now),
            0x8..=0xB => (self.color[(addr & 0x3FF) as usize] & 0x0F) | (self.phi1_data & 0xF0),
            0xC => self
                .cia_port(1, reg)
                .unwrap_or_else(|| self.cia1.peek_at(reg, self.now)),
            0xD => self
                .cia_port(2, reg)
                .unwrap_or_else(|| self.cia2.peek_at(reg, self.now)),
            // I/O1, I/O2: cartridge area, open bus where the cartridge drives nothing.
            _ if self.acia_at(addr) => self.modem.as_ref().unwrap().acia_peek(addr as u8),
            _ => self.cart_peek(Target::Io, addr),
        }
    }

    fn io_write(&mut self, addr: u16, value: u8) {
        let reg = addr as u8;
        if addr == 0xD7FF {
            // Last SID mirror byte; VICE's debug cartridge listens here.
            self.exit_code = Some(value);
        }
        if let Some(i) = self.extra_sid(addr) {
            let now = self.now;
            self.extra_sids[i].sid.write(reg, value, now);
            return;
        }
        match (addr >> 8) & 0x0F {
            0x0..=0x3 => self.vic.write(reg, value),
            0x4..=0x7 => self.sid.write(reg, value, self.now),
            0x8..=0xB => self.color[(addr & 0x3FF) as usize] = value & 0x0F,
            0xC => {
                self.cia1.sync(self.now);
                self.cia1.write(reg, value);
                // $DC00 / $DC02: PA6/PA7 switch the POT lines of the control ports.
                if reg & 0x0D == 0 && self.pot_mux != self.cia1.pa_out() >> 6 {
                    self.update_pots();
                }
            }
            0xD => {
                self.cia2.sync(self.now);
                if reg & 0x0D == 0 {
                    // $DD00 / $DD02: the drives see the old lines up to this cycle.
                    self.sync_drives_write();
                    let old = self.cia2.pa_out();
                    self.cia2.write(reg, value);
                    let new = self.cia2.pa_out();
                    if (old ^ new) & 0x38 != 0 {
                        self.iec_toggles = self.iec_toggles.wrapping_add(1);
                    }
                    if (old ^ new) & 0x04 != 0
                        && let Some(m) = &mut self.modem
                        && m.iface == modem::Interface::Userport
                    {
                        // PA2 = TXD; the new level counts from the next cycle.
                        m.txd(new & 0x04 != 0, self.now + 1);
                        self.tape_sync();
                    }
                } else if self.iec.par.0.is_some() {
                    self.par_write(reg, value);
                } else {
                    self.cia2.write(reg, value);
                    if reg & 0x0F == 1 && self.wic64.is_some() {
                        let pins = self.cia_port(2, 1).unwrap_or(0xFF);
                        self.wic64_strobe(pins);
                    }
                }
            }
            _ if self.acia_at(addr) => {
                let now = self.now;
                self.modem
                    .as_mut()
                    .unwrap()
                    .acia_write(addr as u8, value, now);
                self.tape_sync();
            }
            _ => self.cart_write(Target::Io, addr, value),
        }
    }

    /// Feed the SID the POT counts of the ports selected by CIA1 PA6/PA7 (after a mux
    /// or device change).
    pub fn update_pots(&mut self) {
        let pa = self.cia1.pa_out();
        self.pot_mux = pa >> 6;
        let lines = self.input.pot_lines();
        let v = [0, 1].map(|axis| input::pot_mux(pa, lines, axis));
        self.sid.set_pot_input(v, self.now);
    }

    /// VIC bank base address (CIA2 PA0/PA1 pins, inverted).
    pub fn vic_bank(&self) -> u16 {
        ((!self.cia2.pa_out() & 3) as u16) << 14
    }

    /// VIC φ1 half: fetch, BA, pixels; leaves the fetched byte on the bus.
    #[inline]
    pub fn vic_phi1(&mut self) {
        let bank = self.vic_bank();
        let mem = VicMem {
            ram: &self.ram,
            chargen: Self::vic_rom(self.vic_rom_sel, &self.roms.chargen, &self.cart),
            rom_sel: self.vic_rom_sel,
            rom_banks: self.vic_rom_banks,
            color: &self.color,
            bank,
            cpu_data: self.cpu_data,
            open: None,
        };
        self.vic.phi1(&mem);
        self.phi1_data = self.vic.phi1_data;
    }

    /// VIC φ2 half (after the CPU's access): c-access.
    #[inline]
    pub fn vic_phi2(&mut self) {
        let bank = self.vic_bank();
        let mem = VicMem {
            ram: &self.ram,
            chargen: Self::vic_rom(self.vic2_rom_sel, &self.roms.chargen, &self.cart),
            rom_sel: self.vic2_rom_sel,
            rom_banks: self.vic2_rom_banks,
            color: &self.color,
            bank,
            cpu_data: self.cpu_data,
            open: if self.vic2_open {
                Some(self.phi1_data)
            } else {
                None
            },
        };
        self.vic.phi2(&mem);
    }
}

impl Bus for C64Bus {
    #[inline]
    fn read(&mut self, addr: u16) -> u8 {
        let v = self.read_io(addr);
        self.cpu_data = v;
        v
    }

    #[inline]
    fn stalled_read(&mut self, addr: u16) {
        // SID: catch the real chip up instead of `Sid::peek`'s clone (same value; the
        // main loop of a tune polling OSC3 hits this in every DMA stall).
        if addr & 0xFC00 == 0xD400 && self.map.read[0xD] == Target::Io {
            let now = self.now;
            self.cpu_data = match self.extra_sid(addr) {
                Some(i) => self.extra_sids[i].sid.peek_mut(addr as u8, now),
                None => self.sid.peek_mut(addr as u8, now),
            };
            return;
        }
        self.cpu_data = self.peek(addr);
    }

    #[inline]
    fn write(&mut self, addr: u16, value: u8) {
        self.cpu_data = value;
        self.write_io(addr, value);
    }
}

impl C64Bus {
    #[inline]
    fn read_io(&mut self, addr: u16) -> u8 {
        let t = self.map.read[(addr >> 12) as usize];
        if t != Target::Io {
            // Fast path: RAM/ROM (the port at $00/$01 lives in RAM's page).
            if t == Target::Ram && addr > 1 {
                return self.ram[addr as usize];
            }
            if matches!(t, Target::RomL | Target::RomH) {
                return self.cart_read_rom(t, addr);
            }
            return self.peek(addr);
        }
        if (0xD000..0xD400).contains(&addr) && self.map.read[0xD] == Target::Io {
            return self.vic.read(addr as u8);
        }
        if (0xD400..0xD800).contains(&addr) && self.map.read[0xD] == Target::Io {
            if let Some(i) = self.extra_sid(addr) {
                return self.extra_sids[i].sid.read(addr as u8, self.now);
            }
            return self.sid.read(addr as u8, self.now);
        }
        if (0xDC00..0xDE00).contains(&addr) && self.map.read[(addr >> 12) as usize] == Target::Io {
            let reg = addr as u8;
            let cia = if addr < 0xDD00 { 1 } else { 2 };
            if cia == 2 && (reg & 0x0F == 0 || self.iec.par.0.is_some()) {
                // The parallel cable: every CIA2 read sees the drive (port B, FLAG2).
                self.sync_drives_read();
            }
            if let Some(v) = self.cia_port(cia, reg) {
                if cia == 2 && reg & 0x0F == 1 {
                    if self.iec.par.0.is_some() {
                        self.par_strobe();
                    }
                    self.wic64_strobe(v);
                }
                return v;
            }
            return if cia == 1 {
                self.cia1.sync(self.now);
                self.cia1.read(reg)
            } else {
                self.cia2.sync(self.now);
                self.cia2.read(reg)
            };
        }
        if addr >= 0xDE00
            && self.map.read[0xD] == Target::Io
            && let Some(i) = self.extra_sid(addr)
        {
            return self.extra_sids[i].sid.read(addr as u8, self.now);
        }
        if addr >= 0xDE00 && self.acia_at(addr) && self.map.read[0xD] == Target::Io {
            let now = self.now;
            let v = self.modem.as_mut().unwrap().acia_read(addr as u8, now);
            self.tape_sync();
            return v;
        }
        if addr >= 0xDE00 && self.cart.is_some() && self.map.read[0xD] == Target::Io {
            return self.cart_read_io(addr);
        }
        self.peek(addr)
    }

    /// Side-effect-free cartridge read (ROML/ROMH, `Io` = I/O1/I/O2); open bus where
    /// it drives nothing. Kept out of line: the no-cartridge paths stay small.
    #[cold]
    #[inline(never)]
    fn cart_peek(&self, t: Target, addr: u16) -> u8 {
        let c = self.cart.as_ref();
        match t {
            // An expired Epyx capacitor already let EXROM go high: RAM.
            Target::RomL if c.is_some_and(|c| self.now >= c.due) => Some(self.ram[addr as usize]),
            Target::RomL => c.and_then(|c| c.peek_roml(addr, self.now)),
            Target::RomH => c.and_then(|c| c.peek_romh(addr, self.now)),
            _ => c.and_then(|c| c.peek_io(addr, self.now)),
        }
        .unwrap_or(self.phi1_data)
    }

    /// Ultimax gap: open bus, unless the cartridge drives it (Nordic Replay frozen in
    /// Nordic Power mode: its RAM at $A000).
    #[cold]
    #[inline(never)]
    fn open_peek(&self, addr: u16) -> u8 {
        self.cart
            .as_ref()
            .and_then(|c| c.peek_open(addr))
            .unwrap_or(self.phi1_data)
    }

    #[cold]
    #[inline(never)]
    fn cart_write(&mut self, t: Target, addr: u16, value: u8) {
        let now = self.now;
        if let Some(c) = &mut self.cart {
            let ram = match t {
                Target::Io => {
                    c.write_io(addr, value);
                    false
                }
                Target::Open => {
                    c.write_open(addr, value);
                    false
                }
                Target::RomL => c.write_roml(addr, value, now, true),
                Target::RamRomL => c.write_roml(addr, value, now, false),
                Target::RomH => c.write_romh(addr, value, now, true),
                _ => c.write_romh(addr, value, now, false),
            };
            if ram {
                self.ram[addr as usize] = value;
            }
            self.sync_cart();
        } else if matches!(t, Target::RamRomL | Target::RamRomH) {
            // Lines forced without a cartridge (`set_cartridge_lines`).
            self.ram[addr as usize] = value;
        }
    }

    #[cold]
    #[inline(never)]
    fn cart_read_io(&mut self, addr: u16) -> u8 {
        let now = self.now;
        let v = self.cart.as_mut().and_then(|c| c.read_io(addr, now));
        self.sync_cart();
        v.unwrap_or(self.phi1_data)
    }

    #[cold]
    #[inline(never)]
    fn cart_read_rom(&mut self, t: Target, addr: u16) -> u8 {
        let now = self.now;
        if t == Target::RomL && self.cart.as_ref().is_some_and(|c| now >= c.due) {
            self.settle_cart();
            return self.read_io(addr);
        }
        let v = self.cart.as_mut().and_then(|c| {
            if t == Target::RomL {
                c.read_roml(addr, now)
            } else {
                c.read_romh(addr, now)
            }
        });
        self.sync_cart();
        v.unwrap_or(self.phi1_data)
    }

    #[inline]
    fn write_io(&mut self, addr: u16, value: u8) {
        match addr {
            0 | 1 => {
                if addr == 0 {
                    self.port.write_ddr(value, self.now);
                } else {
                    self.port.write_data(value, self.now);
                }
                self.update_map();
                self.tape.port_pins(self.port.pins(), self.now);
                self.tape_sync();
                // The CPU does not drive the external data bus for its own port, so the
                // RAM below sees whatever floats there (verify).
                self.ram[addr as usize] = self.phi1_data;
            }
            _ => match self.map.write[(addr >> 12) as usize] {
                Target::Ram => self.ram[addr as usize] = value,
                Target::Io => self.io_write(addr, value),
                t @ (Target::RomL | Target::RomH) => self.cart_write(t, addr, value),
                // RAM and the cartridge (which decides about the RAM write).
                t @ (Target::RamRomL | Target::RamRomH) => self.cart_write(t, addr, value),
                Target::Open => self.cart_write(Target::Open, addr, value),
                _ => {}
            },
        }
    }
}

/// A complete C64.
#[derive(Clone)]
pub struct C64 {
    pub cpu: Cpu,
    pub bus: C64Bus,
    pub breakpoints: Vec<u16>,
    /// Scripted typing through the keyboard matrix (see [`C64::type_keys`]).
    pub typer: Option<Typer>,
    /// TOD pulse phase accumulator (`mains_hz` per `clock_hz`).
    tod_phase: u32,
    /// System clock and mains frequency of the VIC model (not saved, see
    /// [`C64::apply_clock`]).
    clock_hz: u32,
    mains_hz: u32,
    /// Light pen held to the screen (see [`C64::set_lightpen`]).
    lightpen: Option<input::LightPen>,
    /// A virtual drive is attached: look for KERNAL LOAD/SAVE traps.
    trap_check: bool,
    /// Host audio: spread extra SIDs in stereo (first SID left, second right) instead
    /// of summing them. Not machine state, not saved.
    pub sid_stereo: bool,
}

impl C64 {
    /// Power on: RAM pattern, port inputs, CPU starts its reset sequence.
    pub fn new(roms: Roms) -> Self {
        let mut cpu = Cpu::new();
        cpu.ane_magic = crate::cpu::ANE_MAGIC_C64;
        C64 {
            cpu,
            bus: C64Bus::new(roms),
            breakpoints: Vec::new(),
            typer: None,
            tod_phase: 0,
            clock_hz: PAL_CLOCK_HZ,
            mains_hz: PAL_TOD_HZ,
            lightpen: None,
            trap_check: false,
            sid_stereo: true,
        }
    }

    /// System clock in Hz (PAL 985 248, NTSC 1 022 727).
    pub fn clock_hz(&self) -> u32 {
        self.clock_hz
    }

    /// Derive the clock-dependent state from the VIC model: TOD mains, the drive time
    /// base, the SID's sample clock.
    /// `switch`: a model change (catch the SID up at the old clock, rescale the tape);
    /// `false` after a state load, where everything is already in the model's clock.
    fn apply_clock(&mut self, switch: bool) {
        let t = self.bus.vic.timing();
        self.clock_hz = t.clock_hz;
        self.mains_hz = t.mains_hz;
        self.tod_phase %= t.clock_hz;
        self.bus.cycle_units = t.cycle_units;
        if self.bus.sid.clock_hz() != t.clock_hz as u64 {
            if switch {
                let now = self.bus.now;
                self.bus.sid.clock_to(now);
            }
            self.bus.sid.set_clock(t.clock_hz as u64);
        }
        for x in &mut self.bus.extra_sids {
            if x.sid.clock_hz() != t.clock_hz as u64 {
                if switch {
                    x.sid.clock_to(self.bus.now);
                }
                x.sid.set_clock(t.clock_hz as u64);
            }
        }
        self.bus.tape.set_clock(t.clock_hz as u64, switch);
        if let Some(m) = &mut self.bus.modem {
            m.set_clock(t.clock_hz);
        }
        self.bus.tape_sync();
    }

    /// Attach a modem (#77) or remove it (`None`; the host drops its connection).
    pub fn set_modem(&mut self, iface: Option<modem::Interface>) {
        self.bus.modem =
            iface.map(|i| Box::new(modem::Modem::new(i, self.bus.vic.timing().clock_hz)));
        self.bus.tape_sync();
    }

    /// Take the modem out (it survives a power cycle with its connection).
    pub fn take_modem(&mut self) -> Option<Box<modem::Modem>> {
        let m = self.bus.modem.take();
        self.bus.tape_sync();
        m
    }

    /// Plug a modem taken from another machine back in.
    pub fn put_modem(&mut self, m: Option<Box<modem::Modem>>) {
        self.bus.modem = m;
        let hz = self.bus.vic.timing().clock_hz;
        if let Some(m) = &mut self.bus.modem {
            m.set_clock(hz);
        }
        self.bus.tape_sync();
    }

    pub fn modem(&self) -> Option<&modem::Modem> {
        self.bus.modem.as_deref()
    }

    /// A SwiftLink and a cartridge on the same I/O page: the cartridge has the page,
    /// the SwiftLink stays silent. Returns the page then.
    pub fn io_conflict(&self) -> Option<u16> {
        let page = self.bus.modem.as_ref()?.iface.acia_page()?;
        self.bus
            .cart
            .as_ref()
            .is_some_and(|c| c.kind.uses_io(page))
            .then_some(page)
    }

    /// What the modem wants from the host (dial, data, hang-up) since the last call.
    pub fn modem_events(&mut self) -> Vec<modem::ModemEvent> {
        self.bus
            .modem
            .as_mut()
            .map_or_else(Vec::new, |m| m.take_events())
    }

    /// Host side of the modem: the dial result.
    pub fn modem_connected(&mut self, result: Result<(), modem::DialFail>) {
        let now = self.cpu.cycles;
        if let Some(m) = &mut self.bus.modem {
            m.connected(result, now);
        }
        self.bus.tape_sync();
    }

    /// Host side of the modem: data from the remote side.
    pub fn modem_receive(&mut self, data: &[u8]) {
        let now = self.cpu.cycles;
        if let Some(m) = &mut self.bus.modem {
            m.receive(data, now);
        }
        self.bus.tape_sync();
    }

    /// Host side of the modem: the remote side closed the connection.
    pub fn modem_carrier_lost(&mut self) {
        let now = self.cpu.cycles;
        if let Some(m) = &mut self.bus.modem {
            m.carrier_lost(now);
        }
        self.bus.tape_sync();
    }

    /// Plug a WiC64 into the user port (`false` pulls it).
    pub fn set_wic64(&mut self, on: bool) {
        self.bus.wic64 = on.then(|| Box::new(wic64::Wic64::new()));
        self.bus.tape_sync();
    }

    /// Host side of the WiC64: the request waiting for an answer.
    pub fn wic64_pending(&self) -> Option<&wic64::Request> {
        self.bus.wic64.as_ref().and_then(|w| w.pending())
    }

    /// Host side of the WiC64: anything else on the module at the current cycle
    /// (reboot, dropped request, timeouts); `None` without a WiC64.
    pub fn wic64_host<R>(&mut self, f: impl FnOnce(&mut wic64::Wic64, u64) -> R) -> Option<R> {
        let now = self.cpu.cycles;
        let r = self.bus.wic64.as_deref_mut().map(|w| f(w, now));
        self.bus.tape_sync();
        r
    }

    /// Host side of the WiC64: answer request `id` now.
    pub fn wic64_respond(&mut self, id: u64, r: wic64::Response) {
        let now = self.cpu.cycles;
        if let Some(w) = &mut self.bus.wic64 {
            w.respond(id, r, now);
        }
        self.bus.tape_sync();
    }

    /// Select the SID chip (6581/8580); the register and oscillator state is kept.
    pub fn set_sid_model(&mut self, model: sid::SidModel) {
        self.bus.sid.set_model(model);
    }

    /// Select the board audio output stage (`Board::Auto` follows the SID model).
    pub fn set_sid_board(&mut self, board: sid::Board) {
        self.bus.sid.set_board(board);
        for x in &mut self.bus.extra_sids {
            x.sid.set_board(board);
        }
    }

    /// Fit extra SID chips (dual/triple SID): `(address, model)` each, see
    /// [`sids::valid_base`]; empty = the stock machine. Chips already at an address
    /// with the same model stay as they are (a running tune keeps playing).
    pub fn set_extra_sids(&mut self, chips: &[(u16, sid::SidModel)]) -> Result<(), String> {
        for (i, &(base, _)) in chips.iter().enumerate() {
            if !sids::valid_base(base) {
                return Err(format!(
                    "SID address ${base:04X}: use $D420-$D7E0 or $DE00-$DFE0 in steps of $20"
                ));
            }
            if chips[..i].iter().any(|&(b, _)| b == base) {
                return Err(format!("SID address ${base:04X} given twice"));
            }
        }
        let now = self.cpu.cycles;
        self.bus.sid.clock_to(now);
        let old = std::mem::take(&mut self.bus.extra_sids);
        for &(base, model) in chips {
            let chip = match old
                .iter()
                .find(|x| x.base == base && x.sid.model() == model)
            {
                Some(x) => x.clone(),
                None => sids::ExtraSid::new(base, model, &self.bus.sid),
            };
            self.bus.extra_sids.push(chip);
        }
        Ok(())
    }

    /// The extra SID chips fitted: `(address, model)` each.
    pub fn extra_sids(&self) -> Vec<(u16, sid::SidModel)> {
        self.bus
            .extra_sids
            .iter()
            .map(|x| (x.base, x.sid.model()))
            .collect()
    }

    /// 8580 digi boost (mixer DC hardware mod) on or off.
    /// Delay the 50 Hz mains pulses on the TOD pins by `cycles` CPU cycles. The mains
    /// is not locked to the CPU clock on a real machine, so its phase against the video
    /// frame is arbitrary; tests that depend on that beat (VICE `CIA/tod/hzsync6`,
    /// "not 100% stable - rerun on failure") get rerun with other phases.
    pub fn shift_mains_phase(&mut self, cycles: u32) {
        let (hz, mains) = (self.clock_hz, self.mains_hz);
        let period = hz / mains;
        let back = (cycles % period) * mains;
        self.tod_phase = (self.tod_phase + hz - back) % hz;
    }

    pub fn set_sid_digiboost(&mut self, on: bool) {
        let now = self.bus.now;
        self.bus.sid.clock_to(now);
        self.bus.sid.set_digiboost(on);
        for x in &mut self.bus.extra_sids {
            x.sid.clock_to(now);
            x.sid.set_digiboost(on);
        }
    }

    /// Select the CIA revision of both chips (their register state is kept).
    pub fn set_cia_model(&mut self, model: CiaModel) {
        self.bus.cia1.model = model;
        self.bus.cia2.model = model;
    }

    /// Switch the VIC-II revision. Within PAL (6569/8565) the raster keeps running;
    /// a switch between PAL and NTSC also changes the system clock (SID, TOD mains,
    /// drive time base) and restarts the frame – meant for power-on.
    pub fn set_vic_model(&mut self, model: vic::VicModel) {
        self.sync_drives();
        self.bus.vic.set_model(model);
        self.apply_clock(true);
    }

    /// Hold a light pen to the screen (`None` takes it away). Lives in control port 1:
    /// the pen drives the LP line (wired-AND with CIA1 PB4), its button a joystick line.
    pub fn set_lightpen(&mut self, pen: Option<input::LightPen>) {
        self.bus.vic.set_pen(pen.map(|p| (p.x, p.y, p.min_luma)));
        self.bus.input.pen_joy = match pen {
            Some(p) if p.button => p.kind.button_bits(),
            _ => 0,
        };
        let pen_pot = match pen {
            Some(p) if p.button && p.kind.button_pot().is_some() => p.kind.button_pot(),
            Some(p) if p.button2 => p.kind.button2_pot(),
            _ => None,
        };
        let (dx, dy) = pen.map_or((0, 0), |p| p.kind.offset());
        self.bus.vic.set_pen_offset(dx, dy);
        if pen_pot != self.bus.input.pen_pot {
            self.bus.input.pen_pot = pen_pot;
            self.bus.update_pots();
        }
        self.lightpen = pen;
    }

    /// Plug a POT device into control port 1 or 2 (`port` 0/1) or update its state
    /// (paddle positions, mouse position, buttons). Joysticks stay connected in
    /// parallel, like on the real port.
    pub fn set_port_device(&mut self, port: usize, dev: input::PotDevice) {
        self.bus.input.pot_dev[port] = dev;
        self.bus.input.dev_joy[port] = dev.joy_bits();
        self.bus.update_pots();
    }

    pub fn port_device(&self, port: usize) -> input::PotDevice {
        self.bus.input.pot_dev[port]
    }

    /// Move a 1351 mouse in `port` by (dx, dy) mouse steps (y up = positive, as the
    /// 1351 counts); no effect on other devices.
    pub fn move_mouse(&mut self, port: usize, dx: i32, dy: i32) {
        if let input::PotDevice::Mouse1351 { x, y, left, right } = self.bus.input.pot_dev[port] {
            let dev = input::PotDevice::Mouse1351 {
                x: x.wrapping_add(dx as u16),
                y: y.wrapping_add(dy as u16),
                left,
                right,
            };
            self.set_port_device(port, dev);
        }
    }

    pub fn lightpen(&self) -> Option<input::LightPen> {
        self.lightpen
    }

    /// Reset button: CPU and port are reset, RAM is kept.
    pub fn reset(&mut self) {
        self.cpu.reset();
        self.bus.port = CpuPort::new();
        self.bus.update_map();
        let now = self.cpu.cycles;
        self.bus.tape.port_pins(self.bus.port.pins(), now);
        self.bus.tape_sync();
        // The VIC-II has no reset input: it keeps running and keeps its registers.
        self.bus.cia1 = Cia::new(self.bus.cia1.model);
        self.bus.cia2 = Cia::new(self.bus.cia2.model);
        self.bus.sid.reset();
        for x in &mut self.bus.extra_sids {
            x.sid.reset();
        }
        self.bus.reset_cart();
        // The reset line is on the IEC bus too.
        self.sync_drives();
        self.bus.iec.reset();
        // CIA2 came back with port B as input: the cable sees the lines released.
        let pb = self.bus.cia2.pb_out();
        self.bus.iec.par_set_pb(pb);
    }

    /// Insert a tape into the datasette (at its start; `None` ejects).
    pub fn insert_tape(&mut self, tap: Option<&crate::media::tap::Tap>) {
        let now = self.cpu.cycles;
        match tap {
            Some(t) => self.bus.tape.insert(t, now),
            None => self.bus.tape.eject(now),
        }
        self.bus.tape_sync();
    }

    /// Press a datasette key (PLAY, RECORD, F.FWD, REW, STOP).
    pub fn tape_press(&mut self, b: datasette::Button) {
        let now = self.cpu.cycles;
        self.bus.tape.press(b, now);
        self.bus.tape_sync();
    }

    /// Wind the tape back to its start at once (host shortcut).
    pub fn tape_rewind_to_start(&mut self) {
        let now = self.cpu.cycles;
        self.bus.tape.rewind_to_start(now);
        self.bus.tape_sync();
    }

    /// Unplug the datasette (with its tape and state) to move it to another machine.
    pub fn take_tape(&mut self) -> Box<datasette::Datasette> {
        let d = std::mem::take(&mut self.bus.tape);
        self.bus.tape_sync();
        d
    }

    /// Plug a datasette from [`C64::take_tape`] into this machine.
    pub fn put_tape(&mut self, mut d: Box<datasette::Datasette>) {
        let now = self.cpu.cycles;
        d.rebase(now);
        d.port_pins(self.bus.port.pins(), now);
        self.bus.tape = d;
        self.bus.tape_sync();
    }

    /// Mechanical parameters of the datasette (motor ramps, wow & flutter).
    pub fn set_tape_config(&mut self, cfg: datasette::TapeConfig) {
        self.bus.tape.cfg = cfg;
    }

    /// The tape contents including everything recorded so far (`None` = no tape).
    pub fn tape_image(&mut self) -> Option<crate::media::tap::Tap> {
        if !self.bus.tape.inserted() {
            return None;
        }
        let now = self.cpu.cycles;
        let t = self.bus.tape.to_tap(now);
        self.bus.tape_sync();
        Some(t)
    }

    /// Attach a 1541 with the given DOS ROM as `device` (8 or 9), or remove it (`None`).
    pub fn set_drive(&mut self, device: u8, rom: Option<DosRom>) {
        self.set_drive_expanded(device, rom, None);
    }

    /// Attach a 1541 with a RAM/ROM expansion at $8000-$BFFF (DolphinDOS 2: see
    /// [`crate::drive::Expansion::from_image`]), or remove it (`rom` None).
    pub fn set_drive_expanded(
        &mut self,
        device: u8,
        rom: Option<DosRom>,
        exp: Option<crate::drive::Expansion>,
    ) {
        let c64 = self.bus.c64_iec_pulls();
        let drive = rom.map(|r| {
            let mut d = Drive::new(r, device);
            d.bus.exp.0 = exp.map(Box::new);
            d
        });
        let t = self.cpu.cycles * self.bus.cycle_units;
        self.bus.iec.set_drive(device, drive, t, c64);
        // A new drive on the parallel cable sees the C64's port B at once.
        let par = self.parallel();
        if par.is_some() {
            self.set_parallel(par);
        }
    }

    /// Plug the user-port parallel cable (DolphinDOS, SpeedDOS) into drive `device`'s
    /// VIA1 port A, or unplug it (`None`). The speeders need their own KERNAL
    /// ([`C64::set_kernal`]) and drive ROM.
    pub fn set_parallel(&mut self, device: Option<u8>) {
        self.sync_drives();
        self.bus.iec.set_parallel(device);
        let pb = self.bus.cia2.pb_out();
        self.bus.iec.par_set_pb(pb);
        self.bus.par_next = self.cpu.cycles;
        self.bus.tape_sync();
    }

    /// The drive the parallel cable is plugged into.
    pub fn parallel(&self) -> Option<u8> {
        self.bus.iec.par.0.as_ref().map(|p| p.slot + 8)
    }

    /// Replace the KERNAL ROM (8 KiB) – power-cycle afterwards to boot it.
    pub fn set_kernal(&mut self, kernal: &[u8]) -> Result<(), String> {
        if kernal.len() != self.bus.roms.kernal.len() {
            return Err(format!("a KERNAL ROM has 8192 bytes, got {}", kernal.len()));
        }
        self.bus.roms.kernal.copy_from_slice(kernal);
        Ok(())
    }

    /// Insert (or with `None` eject) a disk into drive `device` the way a hand does it:
    /// a timed light-barrier sequence the DOS sees as a disk change (the new disk is
    /// readable after ~0.1-0.4 s). Returns false when no drive is attached there.
    pub fn insert_disk(&mut self, device: u8, disk: Option<crate::media::Disk>) -> bool {
        self.sync_drives();
        match self.bus.iec.drives[(device.clamp(8, 9) - 8) as usize].as_deref_mut() {
            Some(d) => {
                d.insert(disk);
                true
            }
            None => false,
        }
    }

    /// Put a disk into drive `device` at once, as if it had been there at power-on
    /// (no disk-change sequence). Returns false when no drive is attached there.
    pub fn attach_disk(&mut self, device: u8, disk: Option<crate::media::Disk>) -> bool {
        self.sync_drives();
        match self.bus.iec.drives[(device.clamp(8, 9) - 8) as usize].as_deref_mut() {
            Some(d) => {
                d.attach(disk);
                true
            }
            None => false,
        }
    }

    pub fn drive(&self, device: u8) -> Option<&Drive> {
        self.bus.iec.drives[(device.clamp(8, 9) - 8) as usize].as_deref()
    }

    /// Set the mechanical parameters (RPM, inertia, wobble, noise, seed) of drive
    /// `device`. Returns false when no drive is attached there.
    pub fn set_drive_config(&mut self, device: u8, cfg: crate::drive::MechConfig) -> bool {
        self.sync_drives();
        match self.bus.iec.drives[(device.clamp(8, 9) - 8) as usize].as_deref_mut() {
            Some(d) => {
                d.set_config(cfg);
                true
            }
            None => false,
        }
    }

    /// Cover (`true`) or uncover the write-protect notch of the disk in drive
    /// `device`. Returns false when there is no disk.
    pub fn set_write_protect(&mut self, device: u8, on: bool) -> bool {
        self.sync_drives();
        let Some(d) = self.bus.iec.drives[(device.clamp(8, 9) - 8) as usize].as_deref_mut() else {
            return false;
        };
        d.host_change();
        let Some(disk) = d.bus.mech.disk() else {
            return false;
        };
        disk.write_protect = on;
        true
    }

    /// The disk in drive `device` with all writes so far applied (for saving it).
    pub fn disk_mut(&mut self, device: u8) -> Option<&mut crate::media::Disk> {
        self.sync_drives();
        let d = self.bus.iec.drives[(device.clamp(8, 9) - 8) as usize].as_deref_mut()?;
        // The caller may change the disk: no run-ahead over the old contents.
        d.host_change();
        d.bus.mech.disk()
    }

    /// A live disk's track arrived (or grew) from the real drive: put it in, also
    /// under the head (the read position follows the angle). Refused (false) once the
    /// emulated drive wrote that track since the host last took the writes – its
    /// contents are the emulated drive's then.
    pub fn set_live_track(
        &mut self,
        device: u8,
        half: usize,
        track: crate::media::FluxTrack,
    ) -> bool {
        self.sync_drives();
        let Some(d) = self.bus.iec.drives[(device.clamp(8, 9) - 8) as usize].as_deref_mut() else {
            return false;
        };
        d.host_change();
        let head = d.bus.mech.half_track as usize;
        let Some(disk) = d.bus.mech.disk() else {
            return false;
        };
        if half >= disk.tracks.len()
            || disk
                .live
                .as_ref()
                .is_some_and(|l| l.written >> half & 1 != 0)
        {
            return false;
        }
        disk.tracks[half] = track;
        if head == half {
            d.bus.mech.reseek();
        }
        true
    }

    /// Turn the disk in drive `device` to `angle` (0..`media::REV`) – a live disk is
    /// kept in step with the real one.
    pub fn set_disk_angle(&mut self, device: u8, angle: u32) {
        self.sync_drives();
        if let Some(d) = self.bus.iec.drives[(device.clamp(8, 9) - 8) as usize].as_deref_mut() {
            d.host_change();
            d.bus.mech.set_angle(angle);
        }
    }

    /// Rotation angle of the disk in drive `device` (exact at the current cycle).
    pub fn disk_angle(&mut self, device: u8) -> Option<u32> {
        self.sync_drives();
        let d = self.bus.iec.drives[(device.clamp(8, 9) - 8) as usize].as_deref_mut()?;
        d.sync_disk();
        Some(d.bus.mech.angle())
    }

    /// Catch the drives up to the current cycle (done automatically at `$DD00`
    /// accesses and at the end of [`C64::run_cycles`]; call before inspecting a drive).
    pub fn sync_drives(&mut self) {
        let c64 = self.bus.c64_iec_pulls();
        self.bus
            .iec
            .catch_up(self.cpu.cycles * self.bus.cycle_units, c64);
    }

    #[inline]
    pub fn tick(&mut self) {
        if self.trap_check && self.cpu.at_instruction_boundary() {
            self.check_vdrive_trap();
        }
        self.bus.now = self.cpu.cycles;
        self.bus.vic_phi1();
        if self.bus.now >= self.bus.tape_next {
            self.bus.tape_service(&self.cpu);
        }
        self.cpu.rdy = !self.bus.vic.ba_low;
        self.cpu.irq = self.bus.vic.irq() || self.bus.cia1.irq;
        self.cpu.nmi = self.bus.cia2.irq || self.bus.input.restore || self.bus.modem_nmi;
        self.cpu.tick(&mut self.bus);
        let lp = self
            .bus
            .input
            .lightpen_low(self.bus.cia1.pa_out(), self.bus.cia1.pb_out());
        self.bus.vic.set_lightpen(lp);
        self.bus.vic_phi2();
        self.bus.cia1.clock(self.bus.now);
        self.bus.cia2.clock(self.bus.now);
        self.tod_phase += self.mains_hz;
        if self.tod_phase >= self.clock_hz {
            self.tod_phase -= self.clock_hz;
            self.bus.cia1.tod_pulse();
            self.bus.cia2.tod_pulse();
        }
        if let Some(t) = &mut self.typer {
            t.tick(&mut self.bus.input);
            if t.is_done() {
                self.typer = None;
            }
        }
    }

    /// SID output sample rate (0 = no audio collected).
    pub fn audio_rate(&self) -> u32 {
        self.bus.sid.sample_rate()
    }

    /// Start (rate > 0) or stop (0) collecting SID output samples at `rate` Hz.
    pub fn set_audio_rate(&mut self, rate: u32) {
        let now = self.cpu.cycles;
        self.bus.sid.clock_to(now);
        self.bus.sid.set_sample_rate(rate);
        for x in &mut self.bus.extra_sids {
            x.sid.clock_to(now);
            x.sid.follow_timing(&self.bus.sid);
        }
    }

    /// Nudge a running sample rate (host drift control; no filter reset, no click).
    pub fn retune_audio_rate(&mut self, rate: u32) {
        let now = self.cpu.cycles;
        self.bus.sid.clock_to(now);
        self.bus.sid.retune_sample_rate(rate);
        for x in &mut self.bus.extra_sids {
            x.sid.clock_to(now);
            x.sid.retune_sample_rate(rate);
        }
    }

    /// SID output samples (mono, -1..1) produced up to now; call regularly (per frame).
    pub fn take_audio(&mut self) -> Vec<f32> {
        self.take_audio_stereo().0
    }

    /// Like [`C64::take_audio`], plus the voice panorama's side signal (#40; empty
    /// while mono): left = sample + side, right = sample − side.
    /// Extra SIDs are mixed in (see [`sids::mix`]; stereo while `sid_stereo`).
    pub fn take_audio_stereo(&mut self) -> (Vec<f32>, Vec<f32>) {
        let now = self.cpu.cycles;
        self.bus.sid.clock_to(now);
        let first = (self.bus.sid.take_samples(), self.bus.sid.take_side());
        if self.bus.extra_sids.is_empty() {
            return first;
        }
        let mut chips = vec![first];
        for x in &mut self.bus.extra_sids {
            x.sid.clock_to(now);
            chips.push((x.sid.take_samples(), x.sid.take_side()));
        }
        sids::mix(&mut chips, self.sid_stereo)
    }

    /// The host's voice mixer (#40: mute/solo, panorama) – not machine state.
    pub fn set_mixer(&mut self, m: crate::c64::sid::Mixer) {
        let now = self.cpu.cycles;
        self.bus.sid.clock_to(now);
        self.bus.sid.set_mixer(m);
        for x in &mut self.bus.extra_sids {
            x.sid.clock_to(now);
            x.sid.set_mixer(m);
        }
    }

    /// Oscilloscope tap (#39): per-voice output alongside the audio samples while
    /// on. Take it right after [`C64::take_audio`] (same samples).
    pub fn set_scope(&mut self, on: bool) {
        let sc = &mut self.bus.sid.scope;
        sc.on = on;
        if !on {
            sc.voices = Default::default();
        }
    }

    pub fn take_scope(&mut self) -> [Vec<i16>; 3] {
        std::mem::take(&mut self.bus.sid.scope.voices)
    }

    /// Run-ahead (#35): a copy of the machine `frames` completed frames further on,
    /// without audio. Its last frame is what a program with that many frames of
    /// input lag will show for the input as it is now; the machine itself does not
    /// move. Copies are cheap: disk tracks and cartridge ROM/flash are shared until
    /// written.
    pub fn run_ahead(&self, frames: u32) -> Box<C64> {
        let mut m = Box::new(self.clone());
        m.set_audio_rate(0);
        for _ in 0..frames {
            let f = m.bus.vic.frame;
            while m.bus.vic.frame == f {
                m.tick();
            }
        }
        m.sync_drives();
        m
    }

    /// Run `n` cycles.
    pub fn run_cycles(&mut self, n: u64) {
        for _ in 0..n {
            self.tick();
        }
        self.sync_drives();
    }
}

impl Machine for C64 {
    fn cpu(&self) -> &Cpu {
        &self.cpu
    }
    fn cpu_mut(&mut self) -> &mut Cpu {
        &mut self.cpu
    }
    fn tick(&mut self) {
        C64::tick(self);
    }
    fn peek(&self, addr: u16) -> u8 {
        self.bus.peek(addr)
    }
    fn poke(&mut self, addr: u16, value: u8) {
        self.bus.write(addr, value);
    }
    fn load(&mut self, addr: u16, data: &[u8]) {
        for (i, b) in data.iter().enumerate() {
            self.bus.ram[(addr as usize + i) & 0xFFFF] = *b;
        }
    }
    fn breakpoints(&self) -> &[u16] {
        &self.breakpoints
    }
    fn breakpoints_mut(&mut self) -> &mut Vec<u16> {
        &mut self.breakpoints
    }
}

impl C64 {
    /// Save the whole machine (see [`crate::state`]). Debugger breakpoints are not part of
    /// the state; nothing is synced, so saving never changes the run.
    pub fn save_state(&mut self) -> Vec<u8> {
        crate::state::save(crate::state::MachineKind::C64, |s| self.snap(s))
    }

    /// A machine from a state written by [`C64::save_state`] (breakpoints empty).
    pub fn from_state(data: &[u8]) -> Result<C64, crate::state::StateError> {
        use crate::state::Blank;
        let mut c = C64::new(Roms::blank());
        crate::state::load(data, crate::state::MachineKind::C64, |s| c.snap(s))?;
        c.apply_clock(false);
        Ok(c)
    }

    fn snap(&mut self, s: &mut crate::state::Snap) {
        use crate::state::Field;
        let C64 {
            cpu,
            bus,
            breakpoints: _,
            typer,
            tod_phase,
            clock_hz: _,
            mains_hz: _,
            lightpen,
            trap_check,
            sid_stereo: _,
        } = self;
        let C64Bus {
            ram,
            color,
            roms,
            port,
            game,
            exrom,
            cart,
            vic_rom_sel,
            vic_rom_banks,
            vic2_rom_sel,
            vic2_rom_banks,
            vic2_open,
            vic,
            sid,
            extra_sids,
            cia1,
            cia2,
            input,
            iec,
            exit_code,
            phi1_data,
            cpu_data,
            now,
            pot_mux,
            map,
            tape,
            tape_next,
            par_next,
            modem,
            modem_nmi,
            wic64,
            cycle_units: _,
            iec_toggles: _,
        } = bus;
        s.chunk(*b"ROMS", |s| roms.field(s));
        s.chunk(*b"CPU ", |s| cpu.field(s));
        s.chunk(*b"RAM ", |s| {
            ram.field(s);
            color.field(s);
        });
        s.chunk(*b"BUS ", |s| {
            port.field(s);
            game.field(s);
            exrom.field(s);
            vic_rom_sel.field(s);
            vic_rom_banks.field(s);
            vic2_rom_sel.field(s);
            vic2_rom_banks.field(s);
            vic2_open.field(s);
            exit_code.field(s);
            phi1_data.field(s);
            cpu_data.field(s);
            now.field(s);
            pot_mux.field(s);
            map.field(s);
            tape_next.field(s);
            tod_phase.field(s);
            trap_check.field(s);
            if s.format() >= 11 {
                par_next.field(s);
            } else if s.loading() {
                *par_next = 0;
            }
        });
        s.chunk(*b"VIC ", |s| vic.field(s));
        s.chunk(*b"SID ", |s| sid.field(s));
        s.chunk(*b"CIA1", |s| cia1.field(s));
        s.chunk(*b"CIA2", |s| cia2.field(s));
        s.chunk(*b"INPT", |s| {
            input.field(s);
            typer.field(s);
            lightpen.field(s);
        });
        s.chunk(*b"IEC ", |s| iec.field(s));
        s.chunk(*b"CART", |s| cart.field(s));
        s.chunk(*b"TAPE", |s| tape.field(s));
        if s.format() >= 6 {
            s.chunk(*b"MODM", |s| {
                modem.field(s);
                modem_nmi.field(s);
            });
        }
        if s.format() >= 9 {
            s.chunk(*b"WIC6", |s| wic64.field(s));
        }
        if s.format() >= 10 {
            s.chunk(*b"SIDX", |s| extra_sids.field(s));
        } else if s.loading() {
            extra_sids.clear();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn c64() -> C64 {
        C64::new(Roms::synthetic(0xE000))
    }

    /// The user-port parallel cable (M54 S4): port B ↔ VIA1 port A as wired-AND,
    /// PC2 → CB1 after a $DD01 access, CA2 → FLAG2, the DolphinDOS RAM/ROM expansion,
    /// and both in a savestate.
    #[test]
    fn parallel_cable_and_drive_expansion() {
        use crate::cpu::Bus;
        let mut m = C64::new(Roms::synthetic(0x1000));
        m.poke(0x1000, 0x4C); // JMP $1000
        m.poke(0x1001, 0x00);
        m.poke(0x1002, 0x10);
        let mut image = vec![0u8; 0x8000];
        image[0x2000] = 0xA7; // $A000
        image[0x7FFC] = 0x00; // reset → $0300
        image[0x7FFD] = 0x03;
        let (exp, dos) = crate::drive::Expansion::from_image(&image).unwrap();
        m.set_drive_expanded(8, Some(dos), Some(exp));
        m.set_parallel(Some(8));
        assert_eq!(m.parallel(), Some(8));
        {
            let d = m.bus.iec.drives[0].as_deref_mut().unwrap();
            for (i, b) in [0x4C, 0x00, 0x03].into_iter().enumerate() {
                d.bus.write(0x0300 + i as u16, b); // JMP $0300
            }
            d.bus.write(0x8123, 0x5A);
            assert_eq!(d.bus.read(0x8123), 0x5A, "expansion RAM");
            assert_eq!(d.bus.read(0xA000), 0xA7, "expansion ROM");
            d.bus.write(0xA000, 0x00);
            assert_eq!(d.bus.read(0xA000), 0xA7, "ROM ignores writes");
            d.bus.write(0x180C, 0x0E); // CA2 high (manual), CB1 falling edge
        }
        m.run_cycles(100);
        let pa = |m: &mut C64| {
            m.sync_drives();
            m.bus.iec.drives[0].as_ref().unwrap().bus.via1.pa_pins()
        };
        // C64 → drive.
        m.bus.write(0xDD03, 0xFF);
        m.bus.write(0xDD01, 0xA5);
        m.run_cycles(10);
        assert_eq!(pa(&mut m), 0xA5);
        // Drive → C64, wired-AND with the C64's outputs.
        m.bus.write(0xDD03, 0x00);
        {
            let d = m.bus.iec.drives[0].as_deref_mut().unwrap();
            d.bus.write(0x1803, 0xFF);
            d.bus.write(0x1801, 0x3C);
        }
        m.run_cycles(10);
        assert_eq!(m.bus.read(0xDD01), 0x3C);
        m.bus.write(0xDD03, 0x0F);
        m.bus.write(0xDD01, 0x05);
        m.run_cycles(10);
        assert_eq!(m.bus.read(0xDD01), 0x34);
        assert_eq!(pa(&mut m), 0x34);
        // PC2: the $DD01 accesses above set the drive's CB1 flag.
        let ifr = |m: &mut C64| {
            m.sync_drives();
            m.bus.iec.drives[0].as_ref().unwrap().bus.via1.peek(0x0D)
        };
        assert_ne!(ifr(&mut m) & 0x10, 0, "CB1 flag after a PC2 strobe");
        m.bus.iec.drives[0]
            .as_deref_mut()
            .unwrap()
            .bus
            .write(0x180D, 0x10);
        m.run_cycles(10);
        assert_eq!(ifr(&mut m) & 0x10, 0);
        m.bus.read(0xDD01);
        m.run_cycles(10);
        assert_ne!(ifr(&mut m) & 0x10, 0, "a read strobes too");
        // CA2 low → FLAG2 (ICR bit 4), seen without a CIA2 access by the C64.
        m.bus.read(0xDD0D);
        assert_eq!(m.bus.cia2.peek_at(0x0D, m.cpu.cycles) & 0x10, 0);
        m.bus.iec.drives[0]
            .as_deref_mut()
            .unwrap()
            .bus
            .write(0x180C, 0x0C);
        m.run_cycles(40);
        assert_ne!(m.bus.cia2.peek_at(0x0D, m.cpu.cycles) & 0x10, 0, "FLAG2");
        // Savestate keeps cable and expansion.
        let st = m.save_state();
        let mut n = C64::from_state(&st).unwrap();
        assert_eq!(n.parallel(), Some(8));
        let (a, b) = (
            crate::state::chunks(&st).unwrap(),
            crate::state::chunks(&n.save_state()).unwrap(),
        );
        for ((na, ca), (_, cb)) in a.iter().zip(&b) {
            if ca != cb {
                let i = ca.iter().zip(cb).position(|(x, y)| x != y);
                panic!(
                    "chunk {na} differs at {i:?} ({} vs {} bytes)",
                    ca.len(),
                    cb.len()
                );
            }
        }
        let d = n.bus.iec.drives[0].as_deref_mut().unwrap();
        assert_eq!(d.bus.read(0x8123), 0x5A);
        assert_eq!(d.bus.read(0xA000), 0xA7);
        // A reset releases port B (CIA2 inputs) on the cable too.
        m.bus.write(0xDD03, 0xFF);
        m.bus.write(0xDD01, 0x00);
        m.run_cycles(10);
        assert_eq!(pa(&mut m) & 0xC3, 0x00);
        m.reset();
        m.run_cycles(10);
        assert_eq!(pa(&mut m) & 0xC3, 0xC3, "after a reset");
        // Unplugged: port B no longer sees the drive.
        m.set_parallel(None);
        assert_eq!(m.parallel(), None);
        m.run_cycles(10);
        assert_eq!(m.bus.read(0xDD01) & 0xF0, 0xF0);
    }

    #[test]
    fn power_on_maps_basic_kernal_io() {
        let m = c64();
        assert_eq!(m.peek(0xA000), 0xBA);
        assert_eq!(m.peek(0xE000), 0x4E);
        assert_eq!(m.peek(0xFFFC), 0x00);
        assert_eq!(m.peek(0xFFFD), 0xE0);
        // $D020 border color register (upper nibble unused, reads 1).
        assert_eq!(m.peek(0xD020) & 0xF0, 0xF0);
    }

    /// A second SID answers its 32-byte window only; the first keeps the rest of
    /// $D400-$D7FF (mirrors included). Writes reach the chip, reads of its OSC3 too.
    #[test]
    fn extra_sid_takes_its_window() {
        let mut m = c64();
        m.set_extra_sids(&[
            (0xD420, sid::SidModel::Mos8580),
            (0xDE00, sid::SidModel::Mos6581),
        ])
        .unwrap();
        m.poke(0xD420, 0x34);
        m.poke(0xD421, 0x12);
        m.poke(0xD440, 0x78); // mirror of the first SID's $D400
        m.poke(0xDE01, 0x56);
        assert_eq!(m.bus.extra_sids[0].sid.voices[0].freq, 0x1234);
        assert_eq!(m.bus.extra_sids[1].sid.voices[0].freq, 0x5600);
        assert_eq!(m.bus.sid.voices[0].freq, 0x0078);
        assert_eq!(m.extra_sids()[0], (0xD420, sid::SidModel::Mos8580));
        assert!(
            m.set_extra_sids(&[(0xD400, sid::SidModel::Mos6581)])
                .is_err()
        );
        assert!(
            m.set_extra_sids(&[(0xD430, sid::SidModel::Mos6581)])
                .is_err()
        );
        // Saved and loaded with the machine.
        let state = m.save_state();
        let back = C64::from_state(&state).unwrap();
        assert_eq!(back.extra_sids(), m.extra_sids());
        assert_eq!(back.bus.extra_sids[0].sid.voices[0].freq, 0x1234);
        m.set_extra_sids(&[]).unwrap();
        m.poke(0xD420, 0x9A);
        assert_eq!(m.bus.sid.voices[0].freq, 0x009A);
    }

    /// Extra SIDs emit their samples in the same cycles as the first: a silent second
    /// chip adds nothing to the mono mix, and in stereo the first SID is the left side.
    #[test]
    fn extra_sid_streams_line_up() {
        let mut m = c64();
        m.set_audio_rate(48_000);
        m.run_cycles(12_345);
        m.set_extra_sids(&[(0xD420, sid::SidModel::Mos6581)])
            .unwrap();
        let mut probe = m.clone();
        probe.set_extra_sids(&[]).unwrap();
        for c in [&mut m, &mut probe] {
            c.poke(0xD418, 0x0F);
            c.poke(0xD401, 0x20);
            c.poke(0xD406, 0xF0);
            c.poke(0xD404, 0x21);
        }
        for _ in 0..5 {
            m.run_cycles(20_000);
            probe.run_cycles(20_000);
            m.sid_stereo = false;
            let (mono, _) = m.take_audio_stereo();
            let (alone, _) = probe.take_audio_stereo();
            assert_eq!(mono.len(), alone.len());
            // The idle second chip only adds its (high-passed, decaying) DC.
            let d = mono
                .iter()
                .zip(&alone)
                .map(|(a, b)| (a - b).abs())
                .fold(0.0, f32::max);
            assert!(d < 0.05, "{d}");
        }
        m.sid_stereo = true;
        m.run_cycles(20_000);
        probe.run_cycles(20_000);
        let (mid, side) = m.take_audio_stereo();
        let (alone, _) = probe.take_audio_stereo();
        assert_eq!(side.len(), mid.len());
        for k in 0..mid.len() {
            assert!((mid[k] + side[k] - alone[k]).abs() < 1e-5);
        }
    }

    #[test]
    fn writes_under_rom_land_in_ram() {
        let mut m = c64();
        m.poke(0xA000, 0x12);
        m.poke(0xE123, 0x34);
        assert_eq!(m.peek(0xA000), 0xBA);
        assert_eq!(m.bus.ram[0xA000], 0x12);
        // Bank everything out: DDR=7, data=0 -> all RAM except... nothing.
        m.poke(0x00, 0x07);
        m.poke(0x01, 0x00);
        assert_eq!(m.peek(0xA000), 0x12);
        assert_eq!(m.peek(0xE123), 0x34);
    }

    #[test]
    fn charen_switches_char_rom_and_io() {
        let mut m = c64();
        m.poke(0x00, 0x2F);
        m.poke(0x01, 0x33); // CHAREN=0
        assert_eq!(m.peek(0xD000), 0xC4);
        m.poke(0xD000, 0x55); // write goes to RAM below
        assert_eq!(m.bus.ram[0xD000], 0x55);
        m.poke(0x01, 0x37);
        m.poke(0xD020, 0x05);
        assert_eq!(m.peek(0xD020), 0xF5);
        assert_ne!(m.bus.ram[0xD020], 0x05);
        m.poke(0x01, 0x34); // all RAM
        assert_eq!(m.peek(0xD000), 0x55);
    }

    #[test]
    fn color_ram_is_four_bits() {
        let mut m = c64();
        m.bus.phi1_data = 0xA0;
        m.poke(0xD800, 0xFE);
        assert_eq!(m.peek(0xD800), 0xAE);
    }

    #[test]
    fn io_mirrors() {
        let mut m = c64();
        m.poke(0xD3E0, 0x03); // VIC mirror of $D020
        assert_eq!(m.peek(0xD020), 0xF3);
        m.poke(0xDCF3, 0x7F); // CIA1 mirror of $DC03
        assert_eq!(m.bus.cia1.ddrb, 0x7F);
    }

    #[test]
    fn port_writes_hit_ram_with_open_bus_value() {
        let mut m = c64();
        m.bus.phi1_data = 0x5A;
        m.poke(0x01, 0x37);
        assert_eq!(m.bus.ram[1], 0x5A);
        assert_eq!(m.peek(0x01) & 0x07, 0x07);
    }

    #[test]
    fn ultimax_open_bus() {
        let mut m = c64();
        m.bus.ram[0x2000] = 0x11;
        m.bus.phi1_data = 0x77;
        m.bus.set_cartridge_lines(false, true);
        assert_eq!(m.peek(0x2000), 0x77);
        m.poke(0x2000, 0x22);
        assert_eq!(
            m.bus.ram[0x2000], 0x11,
            "Ultimax writes to open areas vanish"
        );
        assert_eq!(m.peek(0x0800), m.bus.ram[0x0800]);
    }

    #[test]
    fn reset_vector_runs_from_kernal() {
        let mut m = c64();
        for _ in 0..7 {
            m.tick();
        }
        assert_eq!(m.cpu.pc, 0xE000);
    }

    #[test]
    fn raster_counts_pal_lines() {
        let mut m = c64();
        m.run_cycles(63 * 311 + 1);
        assert_eq!(m.peek(0xD012), (311 & 0xFF) as u8);
        assert_eq!(m.peek(0xD011) & 0x80, 0x80);
        m.run_cycles(63);
        assert_eq!(
            m.peek(0xD012),
            (311 & 0xFF) as u8,
            "line 0 cycle 1 still reads 311"
        );
        m.run_cycles(1);
        assert_eq!(m.peek(0xD012), 0);
    }

    #[test]
    fn vic_sees_romh_in_ultimax_mode() {
        use crate::media::crt::{Chip, ChipKind, Crt};
        let mut m = c64();
        let mut romh = vec![0x11; 0x2000];
        romh[0x1000..].fill(0x5A);
        let crt = Crt {
            version: 0x100,
            hw_type: 0,
            hw_subtype: 0,
            exrom: true,
            game: false,
            name: String::new(),
            chips: vec![Chip {
                kind: ChipKind::Rom,
                bank: 0,
                load: 0xE000,
                data: romh,
            }],
        };
        let view = |b: &C64Bus, addr: u16, bank: u16| {
            VicMem {
                ram: &b.ram,
                chargen: C64Bus::vic_rom(b.vic_rom_sel, &b.roms.chargen, &b.cart),
                rom_sel: b.vic_rom_sel,
                rom_banks: b.vic_rom_banks,
                color: &b.color,
                bank,
                cpu_data: 0,
                open: None,
            }
            .read(addr)
        };
        m.bus.ram[0x9000] = 0x22;
        m.bus.ram[0x3000] = 0x33;
        // Normal: char ROM in bank 0/2 at $1000, RAM at $3000.
        assert_eq!(view(&m.bus, 0x1000, 0x8000), m.bus.roms.chargen[0]);
        assert_eq!(view(&m.bus, 0x3000, 0), 0x33);
        m.bus
            .set_cartridge(Some(cart::Cartridge::from_crt(&crt).unwrap()));
        assert!(m.bus.lines().ultimax());
        // Ultimax: ROMH's upper 4K at $3000 of every bank, RAM at $1000.
        for bank in [0, 0x4000, 0x8000, 0xC000] {
            assert_eq!(view(&m.bus, 0x3000, bank), 0x5A);
        }
        assert_eq!(view(&m.bus, 0x1000, 0x8000), 0x22);
    }
}
