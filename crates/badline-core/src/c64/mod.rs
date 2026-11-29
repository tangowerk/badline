//! The C64 (PAL breadbin): 6510 + PLA memory map, color RAM and I/O dispatch.
//!
//! I/O chips are placeholders until their milestones (see [`stubs`]).

pub mod kernal;
pub mod pla;
pub mod port;
pub mod roms;
pub mod stubs;

use crate::cpu::{Bus, Cpu};
use crate::machine::Machine;
use pla::{Lines, Map, Target};
use port::CpuPort;
pub use roms::Roms;
use stubs::{CiaStub, SidStub, VicStub};

/// Everything on the CPU's side of the bus.
pub struct C64Bus {
    pub ram: Box<[u8; 0x10000]>,
    /// 1K × 4 bit color RAM (upper nibble unused, stored as 0).
    pub color: Box<[u8; 0x400]>,
    pub roms: Roms,
    pub port: CpuPort,
    /// Cartridge port lines, `true` = high (inactive).
    pub game: bool,
    pub exrom: bool,
    pub vic: VicStub,
    pub sid: SidStub,
    pub cia1: CiaStub,
    pub cia2: CiaStub,
    /// Value left on the data bus by the VIC's φ1 fetch; seen on reads of unmapped
    /// addresses (open bus) and in the upper nibble of color RAM reads.
    /// Constant until the VIC-II exists (M4).
    pub phi1_data: u8,
    /// Current cycle (for time-dependent behaviour like floating port bits).
    pub now: u64,
    map: Map,
}

/// Deterministic power-on RAM pattern: alternating blocks of 64 × $00 / 64 × $FF
/// (real chips vary; verify against a typical breadbin).
pub fn power_on_ram(addr: u16) -> u8 {
    if addr & 0x40 == 0 { 0x00 } else { 0xFF }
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
            vic: VicStub::new(),
            sid: SidStub::default(),
            cia1: CiaStub::default(),
            cia2: CiaStub::default(),
            phi1_data: 0xFF,
            now: 0,
            map: pla::decode(Lines::from_mode(31)),
        };
        bus.update_map();
        bus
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
        self.map = pla::decode(self.lines());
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

    fn read_target(&self, t: Target, addr: u16) -> u8 {
        match t {
            Target::Ram => self.ram[addr as usize],
            Target::Basic => self.roms.basic[(addr & 0x1FFF) as usize],
            Target::Kernal => self.roms.kernal[(addr & 0x1FFF) as usize],
            Target::Char => self.roms.chargen[(addr & 0x0FFF) as usize],
            Target::Io => self.io_read(addr),
            // No cartridge emulation yet: nothing drives the bus.
            Target::RomL | Target::RomH | Target::Open => self.phi1_data,
        }
    }

    fn io_read(&self, addr: u16) -> u8 {
        let reg = addr as u8;
        match (addr >> 8) & 0x0F {
            0x0..=0x3 => self.vic.read(reg),
            0x4..=0x7 => self.sid.read(reg),
            0x8..=0xB => (self.color[(addr & 0x3FF) as usize] & 0x0F) | (self.phi1_data & 0xF0),
            0xC => self.cia1.read(reg),
            0xD => self.cia2.read(reg),
            // I/O1, I/O2: cartridge area, open bus without a cartridge.
            _ => self.phi1_data,
        }
    }

    fn io_write(&mut self, addr: u16, value: u8) {
        let reg = addr as u8;
        match (addr >> 8) & 0x0F {
            0x0..=0x3 => self.vic.write(reg, value),
            0x4..=0x7 => self.sid.write(reg, value),
            0x8..=0xB => self.color[(addr & 0x3FF) as usize] = value & 0x0F,
            0xC => self.cia1.write(reg, value),
            0xD => self.cia2.write(reg, value),
            _ => {}
        }
    }

    /// VIC bank base address (CIA2 PA0/PA1, inverted).
    pub fn vic_bank(&self) -> u16 {
        ((!self.cia2.port_a() & 3) as u16) << 14
    }
}

impl Bus for C64Bus {
    #[inline]
    fn read(&mut self, addr: u16) -> u8 {
        self.peek(addr)
    }

    #[inline]
    fn write(&mut self, addr: u16, value: u8) {
        match addr {
            0 | 1 => {
                if addr == 0 {
                    self.port.write_ddr(value, self.now);
                } else {
                    self.port.write_data(value, self.now);
                }
                self.update_map();
                // The CPU does not drive the external data bus for its own port, so the
                // RAM below sees whatever floats there (verify).
                self.ram[addr as usize] = self.phi1_data;
            }
            _ => match self.map.write[(addr >> 12) as usize] {
                Target::Ram => self.ram[addr as usize] = value,
                Target::Io => self.io_write(addr, value),
                _ => {}
            },
        }
    }
}

/// A complete C64.
pub struct C64 {
    pub cpu: Cpu,
    pub bus: C64Bus,
    pub breakpoints: Vec<u16>,
}

impl C64 {
    /// Power on: RAM pattern, port inputs, CPU starts its reset sequence.
    pub fn new(roms: Roms) -> Self {
        C64 {
            cpu: Cpu::new(),
            bus: C64Bus::new(roms),
            breakpoints: Vec::new(),
        }
    }

    /// Reset button: CPU and port are reset, RAM is kept.
    pub fn reset(&mut self) {
        self.cpu.reset();
        self.bus.port = CpuPort::new();
        self.bus.update_map();
        self.bus.vic = VicStub::new();
        self.bus.cia1 = CiaStub::default();
        self.bus.cia2 = CiaStub::default();
        self.bus.sid = SidStub::default();
    }

    #[inline]
    pub fn tick(&mut self) {
        self.bus.now = self.cpu.cycles;
        self.cpu.irq = self.bus.vic.irq();
        self.cpu.tick(&mut self.bus);
        self.bus.vic.tick();
    }

    /// Run `n` cycles.
    pub fn run_cycles(&mut self, n: u64) {
        for _ in 0..n {
            self.tick();
        }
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

#[cfg(test)]
mod tests {
    use super::*;

    fn c64() -> C64 {
        C64::new(Roms::synthetic(0xE000))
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
        assert_eq!(m.bus.cia1.regs[3], 0x7F);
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
    fn raster_stub_counts_pal_lines() {
        let mut m = c64();
        m.run_cycles(63 * 311);
        assert_eq!(m.peek(0xD012), (311 & 0xFF) as u8);
        assert_eq!(m.peek(0xD011) & 0x80, 0x80);
        m.run_cycles(63);
        assert_eq!(m.peek(0xD012), 0);
    }
}
