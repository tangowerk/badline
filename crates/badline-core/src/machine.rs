//! Common machine interface plus the bare test machine: a 6510 core on a flat 64 KiB
//! RAM bus (no C64 memory map), used by the CPU test suites and the headless runner.

use crate::cpu::{Bus, Cpu};

/// Flat 64 KiB RAM with optional bus-access recording.
pub struct FlatRam {
    pub mem: Box<[u8; 0x10000]>,
    /// When `Some`, every bus access is appended as (addr, value, is_write).
    pub log: Option<Vec<(u16, u8, bool)>>,
}

impl Default for FlatRam {
    fn default() -> Self {
        Self::new()
    }
}

impl FlatRam {
    pub fn new() -> Self {
        FlatRam {
            mem: Box::new([0; 0x10000]),
            log: None,
        }
    }
}

impl Bus for FlatRam {
    #[inline]
    fn read(&mut self, addr: u16) -> u8 {
        let v = self.mem[addr as usize];
        if let Some(log) = &mut self.log {
            log.push((addr, v, false));
        }
        v
    }

    #[inline]
    fn write(&mut self, addr: u16, value: u8) {
        self.mem[addr as usize] = value;
        if let Some(log) = &mut self.log {
            log.push((addr, value, true));
        }
    }
}

/// Why a `run` stopped.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StopReason {
    /// Cycle budget exhausted.
    CycleLimit,
    /// PC hit a breakpoint (at an instruction boundary).
    Breakpoint(u16),
    /// An instruction jumped to itself (`JMP *` / branch to self) – typical test trap.
    Trap(u16),
    /// CPU executed a JAM opcode.
    Jammed,
}

/// Interface shared by all machines (bare test machine, C64) for runners and debuggers.
pub trait Machine {
    fn cpu(&self) -> &Cpu;
    fn cpu_mut(&mut self) -> &mut Cpu;
    /// Advance the whole machine by one φ2 cycle.
    fn tick(&mut self);
    /// Side-effect-free read through the CPU's current memory view.
    fn peek(&self, addr: u16) -> u8;
    /// Write through the CPU's current memory view (like a CPU write cycle).
    fn poke(&mut self, addr: u16, value: u8);
    /// Copy a program image into memory (RAM on machines with banking).
    fn load(&mut self, addr: u16, data: &[u8]);
    fn breakpoints(&self) -> &[u16];
    fn breakpoints_mut(&mut self) -> &mut Vec<u16>;

    /// Execute ticks until the current instruction completes; returns cycles used.
    fn step(&mut self) -> u32 {
        let mut n = 0;
        loop {
            self.tick();
            n += 1;
            let cpu = self.cpu();
            if cpu.at_instruction_boundary() || cpu.is_jammed() || n > 10_000 {
                return n;
            }
        }
    }

    /// Run instruction by instruction until a stop condition or `max_cycles` is reached.
    /// Breakpoints are checked before executing the instruction at PC, except at the
    /// starting PC (so a run can resume from a breakpoint).
    fn run(&mut self, max_cycles: u64) -> StopReason {
        let start = self.cpu().cycles;
        let mut first = true;
        loop {
            if self.cpu().is_jammed() {
                return StopReason::Jammed;
            }
            let pc = self.cpu().pc;
            if !first && self.breakpoints().contains(&pc) {
                return StopReason::Breakpoint(pc);
            }
            first = false;
            if self.cpu().cycles - start >= max_cycles {
                return StopReason::CycleLimit;
            }
            self.step();
            if self.cpu().pc == pc && self.cpu().at_instruction_boundary() {
                return StopReason::Trap(pc);
            }
        }
    }
}

/// CPU + flat RAM.
pub struct BareMachine {
    pub cpu: Cpu,
    pub bus: FlatRam,
    pub breakpoints: Vec<u16>,
}

impl Default for BareMachine {
    fn default() -> Self {
        Self::new()
    }
}

impl BareMachine {
    pub fn new() -> Self {
        BareMachine {
            cpu: Cpu::new(),
            bus: FlatRam::new(),
            breakpoints: Vec::new(),
        }
    }

    pub fn load(&mut self, addr: u16, data: &[u8]) {
        for (i, b) in data.iter().enumerate() {
            self.bus.mem[(addr as usize + i) & 0xFFFF] = *b;
        }
    }

    pub fn tick(&mut self) {
        self.cpu.tick(&mut self.bus);
    }

    /// Execute one full instruction; returns cycles used.
    pub fn step(&mut self) -> u32 {
        self.cpu.step_instruction(&mut self.bus)
    }

    pub fn run(&mut self, max_cycles: u64) -> StopReason {
        Machine::run(self, max_cycles)
    }
}

impl Machine for BareMachine {
    fn cpu(&self) -> &Cpu {
        &self.cpu
    }
    fn cpu_mut(&mut self) -> &mut Cpu {
        &mut self.cpu
    }
    fn tick(&mut self) {
        self.cpu.tick(&mut self.bus);
    }
    fn step(&mut self) -> u32 {
        self.cpu.step_instruction(&mut self.bus)
    }
    fn peek(&self, addr: u16) -> u8 {
        self.bus.mem[addr as usize]
    }
    fn poke(&mut self, addr: u16, value: u8) {
        self.bus.mem[addr as usize] = value;
    }
    fn load(&mut self, addr: u16, data: &[u8]) {
        BareMachine::load(self, addr, data);
    }
    fn breakpoints(&self) -> &[u16] {
        &self.breakpoints
    }
    fn breakpoints_mut(&mut self) -> &mut Vec<u16> {
        &mut self.breakpoints
    }
}

impl std::fmt::Display for StopReason {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            StopReason::CycleLimit => write!(f, "cycle limit reached"),
            StopReason::Breakpoint(pc) => write!(f, "breakpoint at ${pc:04X}"),
            StopReason::Trap(pc) => write!(f, "trap (jump/branch to self) at ${pc:04X}"),
            StopReason::Jammed => write!(f, "CPU jammed"),
        }
    }
}
