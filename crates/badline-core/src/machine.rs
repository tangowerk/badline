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
    ///
    /// A trap is a jump or branch to itself that is still there, unmodified, when the
    /// CPU is back at it [`TRAP_CONFIRM_CYCLES`] later: an interrupt handler may patch
    /// such a wait loop (self-modifying demos), and a fetch stalled by RDY also leaves
    /// PC unchanged without being a self-jump.
    fn run(&mut self, max_cycles: u64) -> StopReason {
        let start = self.cpu().cycles;
        let mut first = true;
        // Trap candidate: PC, its code bytes, cycle it was seen.
        let mut cand: Option<(u16, [u8; 3], u64)> = None;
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
            if !self.cpu().at_instruction_boundary() {
                continue;
            }
            let now = self.cpu().pc;
            let cycles = self.cpu().cycles;
            match cand {
                Some((cpc, code, since)) => {
                    // Unchanged code can only be left through interrupts, which
                    // return to it: confirm once the CPU is back after the window.
                    if self.code_at(cpc) != code {
                        cand = None;
                    } else if cycles - since >= TRAP_CONFIRM_CYCLES && now == cpc {
                        return StopReason::Trap(cpc);
                    }
                }
                None if now == pc && self.self_jump(pc) => {
                    cand = Some((pc, self.code_at(pc), cycles));
                }
                None => {}
            }
        }
    }

    /// The three bytes at `pc`.
    fn code_at(&self, pc: u16) -> [u8; 3] {
        [
            self.peek(pc),
            self.peek(pc.wrapping_add(1)),
            self.peek(pc.wrapping_add(2)),
        ]
    }

    /// The instruction at `pc` jumps or branches to `pc` itself.
    fn self_jump(&self, pc: u16) -> bool {
        let [op, lo, hi] = self.code_at(pc);
        let target = u16::from_le_bytes([lo, hi]);
        match op {
            0x4C => target == pc,
            0x6C => {
                // NMOS JMP ($xxFF) wraps within the page.
                let hi_addr = (target & 0xFF00) | (target.wrapping_add(1) & 0x00FF);
                u16::from_le_bytes([self.peek(target), self.peek(hi_addr)]) == pc
            }
            op if op & 0x1F == 0x10 => lo == 0xFE,
            _ => false,
        }
    }
}

/// How long a jump/branch to itself must stay unmodified before [`Machine::run`]
/// reports a trap (two PAL frames).
pub const TRAP_CONFIRM_CYCLES: u64 = 40_000;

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

impl BareMachine {
    /// Save the machine (see [`crate::state`]); breakpoints are not part of the state.
    pub fn save_state(&mut self) -> Vec<u8> {
        crate::state::save(crate::state::MachineKind::Bare, |s| self.snap(s))
    }

    /// A machine from a state written by [`BareMachine::save_state`].
    pub fn from_state(data: &[u8]) -> Result<BareMachine, crate::state::StateError> {
        let mut m = BareMachine::new();
        crate::state::load(data, crate::state::MachineKind::Bare, |s| m.snap(s))?;
        Ok(m)
    }

    fn snap(&mut self, s: &mut crate::state::Snap) {
        use crate::state::Field;
        let BareMachine {
            cpu,
            bus: FlatRam { mem, log },
            breakpoints: _,
        } = self;
        s.chunk(*b"CPU ", |s| cpu.field(s));
        s.chunk(*b"RAM ", |s| {
            mem.field(s);
            log.field(s);
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bare(code: &[u8], at: u16) -> BareMachine {
        let mut m = BareMachine::new();
        m.load(at, code);
        m.cpu.set_pc(at);
        m
    }

    #[test]
    fn jmp_to_self_is_a_trap() {
        let mut m = bare(&[0xEA, 0x4C, 0x01, 0x02], 0x0200);
        assert_eq!(m.run(1_000_000), StopReason::Trap(0x0201));
    }

    #[test]
    fn stalled_fetch_is_no_trap() {
        let mut m = bare(&[0xEA, 0xEA], 0x0200);
        m.cpu.rdy = false;
        assert_eq!(m.run(100_000), StopReason::CycleLimit);
    }
}
