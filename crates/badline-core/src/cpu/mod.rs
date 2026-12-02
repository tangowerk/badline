//! Cycle-exact MOS 6510 (NMOS 6502 core) as a per-cycle state machine.
//!
//! Every call to [`Cpu::tick`] performs exactly one bus access (read or write), matching
//! the real chip's bus activity cycle by cycle, including dummy reads/writes and all
//! undocumented opcodes. The 6510's on-chip I/O port ($00/$01) is *not* part of this
//! type; it belongs to the machine's memory map.
//!
//! Sources (clean-room): 64doc, Bruce Clark's decimal mode notes, SingleStepTests bus traces.

pub mod disasm;
pub mod table;

use table::{Access, Mode, OPCODES, Op};

/// Status flag bits.
pub mod flags {
    pub const C: u8 = 0x01;
    pub const Z: u8 = 0x02;
    pub const I: u8 = 0x04;
    pub const D: u8 = 0x08;
    pub const B: u8 = 0x10;
    pub const U: u8 = 0x20;
    pub const V: u8 = 0x40;
    pub const N: u8 = 0x80;
}
use flags::*;

/// The CPU's view of the system bus. One call per cycle.
pub trait Bus {
    fn read(&mut self, addr: u16) -> u8;
    fn write(&mut self, addr: u16, value: u8);
    /// A read cycle with RDY low: the address is on the bus, but the CPU waits.
    #[inline]
    fn stalled_read(&mut self, _addr: u16) {}
}

/// Pending interrupt sequence kind.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Seq {
    /// Normal instruction (or BRK).
    None,
    /// Hardware interrupt (IRQ or NMI; vector chosen in cycle 4).
    Interrupt,
    Reset,
}

/// Default magic constant for the unstable ANE/LXA opcodes (chip-dependent; 0xEE matches
/// SingleStepTests).
pub const ANE_LXA_MAGIC: u8 = 0xEE;

/// ANE magic constant of the C64's 6510 as expected by the VICE testprogs (`CPU/ane`;
/// `CPU/lax` expects LXA to keep 0xEE). Lorenz ane/lxa accept both.
pub const ANE_MAGIC_C64: u8 = 0xEF;

/// SO pin pipeline state and V flag, see [`Cpu::so_state`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SoState {
    so: bool,
    so_d: bool,
    so_prev: bool,
    v: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Cpu {
    pub a: u8,
    pub x: u8,
    pub y: u8,
    pub s: u8,
    pub p: u8,
    pub pc: u16,

    /// IRQ input line, `true` = asserted (low on the real pin). Level triggered.
    pub irq: bool,
    /// NMI input line, `true` = asserted. Edge triggered.
    pub nmi: bool,
    /// RDY input, `true` = ready. When low, read cycles are stalled (repeated next tick).
    pub rdy: bool,
    /// SO (set overflow) input, `true` = asserted (low). A falling edge sets V.
    pub so: bool,
    /// Magic constant ORed into A by ANE.
    pub ane_magic: u8,
    /// Magic constant ORed into A by LXA.
    pub lxa_magic: u8,

    /// Total cycles ticked (including stalled cycles).
    pub cycles: u64,

    op: u8,
    step: u8,
    seq: Seq,
    addr: u16,
    base: u16,
    data: u8,
    ptr: u8,
    crossed: bool,
    jammed: bool,

    nmi_prev: bool,
    so_prev: bool,
    /// SO as sampled in the previous cycle: an edge sets V one cycle late.
    so_d: bool,
    nmi_pending: bool,
    /// Interrupt poll result of the previous cycle.
    int_sample: bool,
    /// Take an interrupt instead of fetching the next opcode.
    int_take: bool,

    /// The current step has been stalled by RDY at least once.
    step_stalled: bool,
    /// Address of the stalled read (repeated as-is while RDY stays low).
    stall_addr: u16,
    /// The previous (completed) step had been stalled by RDY (SHA/SHX/SHY/TAS drop `& (H+1)`).
    prev_step_stalled: bool,

    // Per-tick scratch flags.
    stalled: bool,
    done: bool,
    skip_poll: bool,
}

impl Default for Cpu {
    fn default() -> Self {
        Self::new()
    }
}

impl Cpu {
    /// A CPU in power-on state: the next 7 ticks perform the reset sequence.
    pub fn new() -> Self {
        Cpu {
            a: 0,
            x: 0,
            y: 0,
            s: 0,
            p: U | I,
            pc: 0,
            irq: false,
            nmi: false,
            rdy: true,
            so: false,
            ane_magic: ANE_LXA_MAGIC,
            lxa_magic: ANE_LXA_MAGIC,
            cycles: 0,
            op: 0,
            step: 0,
            seq: Seq::Reset,
            addr: 0,
            base: 0,
            data: 0,
            ptr: 0,
            crossed: false,
            jammed: false,
            nmi_prev: false,
            so_prev: false,
            so_d: false,
            nmi_pending: false,
            int_sample: false,
            int_take: false,
            step_stalled: false,
            stall_addr: 0,
            prev_step_stalled: false,
            stalled: false,
            done: false,
            skip_poll: false,
        }
    }

    /// Start the 7-cycle reset sequence with the next tick (aborts the current instruction).
    pub fn reset(&mut self) {
        self.step = 0;
        self.seq = Seq::Reset;
        self.jammed = false;
        self.int_take = false;
    }

    /// Put the CPU at an instruction boundary with the given PC (no reset sequence).
    pub fn set_pc(&mut self, pc: u16) {
        self.pc = pc;
        self.step = 0;
        self.seq = Seq::None;
        self.jammed = false;
        self.int_take = false;
    }

    /// True when the next tick fetches an opcode (instruction boundary).
    pub fn at_instruction_boundary(&self) -> bool {
        self.step == 0 && !self.jammed
    }

    /// Same state as `other` apart from the cycle counter (idle-loop detection).
    #[inline]
    pub fn same_state(&self, other: &Cpu) -> bool {
        let mut o = *other;
        o.cycles = self.cycles;
        *self == o
    }

    /// [`Self::same_state`] ignoring V and the SO pin pipeline (idle loops that never
    /// touch V while SO keeps setting it).
    #[inline]
    pub fn same_state_except_so(&self, other: &Cpu) -> bool {
        let mut o = *other;
        o.cycles = self.cycles;
        o.p = (o.p & !V) | (self.p & V);
        o.so = self.so;
        o.so_d = self.so_d;
        o.so_prev = self.so_prev;
        *self == o
    }

    /// A cycle of a skipped idle-loop iteration: only the SO edge detector runs (the
    /// loop's instructions are known not to touch V), see [`Self::tick`].
    #[inline]
    pub fn skip_cycle_so(&mut self) {
        let so = self.so_d;
        self.so_d = self.so;
        if so != self.so_prev {
            self.so_prev = so;
            if so {
                self.p |= V;
            }
        }
        self.cycles += 1;
    }

    /// `n` × [`Self::skip_cycle_so`] with a constant SO input (settles after two).
    #[inline]
    pub fn skip_cycles_so(&mut self, n: u64) {
        let k = n.min(2);
        for _ in 0..k {
            self.skip_cycle_so();
        }
        self.cycles += n - k;
    }

    /// SO pin pipeline and V (lazy drive mechanics, backlog #139 a): taken where the
    /// mechanics start to lag, see [`Self::so_replay`].
    #[inline]
    pub fn so_state(&self) -> SoState {
        SoState {
            so: self.so,
            so_d: self.so_d,
            so_prev: self.so_prev,
            v: self.p & V != 0,
        }
    }

    /// Redo the SO pipeline of the last `n` cycles from `s` with the SO input levels the
    /// lagging mechanics produced (`ev` = (cycle index, level), ascending; cycle k's tick
    /// sees the level). Only exact while no instruction of those cycles touched V.
    pub fn so_replay(&mut self, s: SoState, ev: &[(u64, bool)], n: u64) {
        self.so = s.so;
        self.so_d = s.so_d;
        self.so_prev = s.so_prev;
        self.p = (self.p & !V) | if s.v { V } else { 0 };
        let mut done = 0;
        for &(k, level) in ev {
            self.so_pipe(k - done);
            self.so = level;
            done = k;
        }
        self.so_pipe(n - done);
    }

    /// `n` steps of the SO edge detector with a constant input (settles after two).
    #[inline]
    fn so_pipe(&mut self, n: u64) {
        for _ in 0..n.min(2) {
            let so = self.so_d;
            self.so_d = self.so;
            if so != self.so_prev {
                self.so_prev = so;
                if so {
                    self.p |= V;
                }
            }
        }
    }

    /// The next tick starts an interrupt or reset sequence instead of an opcode fetch
    /// (only meaningful at an instruction boundary).
    #[inline]
    pub fn sequence_next(&self) -> bool {
        self.int_take || self.seq == Seq::Reset
    }

    /// True if the CPU executed a JAM opcode and is halted until reset.
    pub fn is_jammed(&self) -> bool {
        self.jammed
    }

    /// Opcode of the instruction currently executing.
    pub fn current_opcode(&self) -> u8 {
        self.op
    }

    /// Execute exactly one clock cycle.
    pub fn tick<B: Bus>(&mut self, bus: &mut B) {
        if self.nmi && !self.nmi_prev {
            self.nmi_pending = true;
        }
        self.nmi_prev = self.nmi;
        // SO edge (sampled at the end of φ1, the edge detector needs the previous
        // sample): a fall during cycle n sets V before cycle n+1's work, so an
        // instruction finishing then (CLV, PLP, ADC…) overrides it. One cycle of
        // latency is what the HLS protection check (drive/hls-protection, all tracks)
        // needs: without it every track ≥ 18 fails; 1-3 cycles pass, 1 keeps all
        // other drive tests and fast loaders bit-identical.
        let so = self.so_d;
        self.so_d = self.so;
        if so != self.so_prev {
            self.so_prev = so;
            if so {
                self.p |= V;
            }
        }
        self.cycles += 1;

        // Still stalled on the same read: the step is a pure function of the restored
        // state up to its read, so repeating it would stall at the same address again.
        if !self.rdy && self.step_stalled && !self.jammed {
            bus.stalled_read(self.stall_addr);
            self.stall_poll();
            return;
        }

        // Only a stalled read (RDY low) rolls the cycle back.
        let snapshot = if self.rdy { None } else { Some(*self) };
        self.stalled = false;
        self.done = false;
        self.skip_poll = false;

        if self.jammed {
            self.jam_cycle(bus);
        } else if self.step == 0 {
            self.fetch(bus);
        } else {
            self.execute(bus);
        }

        if let Some(snapshot) = snapshot
            && self.stalled
        {
            // RDY low during a read: the cycle did not happen; retry next tick.
            let p = self.p;
            let addr = self.stall_addr;
            *self = snapshot;
            self.step_stalled = true;
            self.stall_addr = addr;
            // The interrupt lines are still sampled while the CPU is halted (irqdma
            // tests, all calibrated against their recorded tables):
            // - CLI/SEI change I in their dummy-read last cycle independent of the
            //   bus, so the stalled polls already see the new flag;
            // - a stalled poll can only raise the pending interrupt, not drop it (an
            //   IRQ pending before a stalled SEI is still taken after it);
            // - the last cycle of a taken branch keeps its earlier decision.
            if matches!(self.op, 0x58 | 0x78) && self.step == 1 && self.seq == Seq::None {
                self.p = p;
            }
            self.stall_poll();
            return;
        }
        self.prev_step_stalled = self.step_stalled;
        self.step_stalled = false;

        if self.done {
            self.step = 0;
            self.int_take = self.int_sample;
        } else if !self.jammed {
            self.step += 1;
        }
        if !self.skip_poll {
            self.int_sample = self.nmi_pending || (self.irq && self.p & I == 0);
        }
    }

    /// Interrupt poll of a stalled tick (see the stall branch of [`Self::tick`]).
    #[inline]
    fn stall_poll(&mut self) {
        let branch_end = self.op & 0x1F == 0x10 && self.step == 2 && self.seq == Seq::None;
        if !branch_end {
            self.int_sample |= self.nmi_pending || (self.irq && self.p & I == 0);
        }
    }

    /// Run ticks until the current instruction completes (returns cycles used).
    pub fn step_instruction<B: Bus>(&mut self, bus: &mut B) -> u32 {
        let mut n = 0;
        loop {
            self.tick(bus);
            n += 1;
            if self.at_instruction_boundary() || self.jammed || n > 10_000 {
                return n;
            }
        }
    }

    #[inline]
    fn rd<B: Bus>(&mut self, bus: &mut B, addr: u16) -> u8 {
        if !self.rdy {
            self.stalled = true;
            self.stall_addr = addr;
            bus.stalled_read(addr);
            return 0xFF;
        }
        bus.read(addr)
    }

    #[inline]
    fn wr<B: Bus>(&mut self, bus: &mut B, addr: u16, value: u8) {
        bus.write(addr, value);
    }

    fn fetch<B: Bus>(&mut self, bus: &mut B) {
        if self.seq == Seq::Reset {
            self.rd(bus, self.pc);
            self.op = 0x00;
        } else if self.int_take {
            self.rd(bus, self.pc);
            self.op = 0x00;
            self.seq = Seq::Interrupt;
        } else {
            self.op = self.rd(bus, self.pc);
            self.pc = self.pc.wrapping_add(1);
            self.seq = Seq::None;
        }
        self.int_take = false;
    }

    fn jam_cycle<B: Bus>(&mut self, bus: &mut B) {
        // After the JAM pattern ($FFFF,$FFFE,$FFFE) the bus stays at $FFFF.
        self.rd(bus, 0xFFFF);
    }

    fn execute<B: Bus>(&mut self, bus: &mut B) {
        let (op, mode) = OPCODES[self.op as usize];
        if self.seq != Seq::None {
            return self.interrupt_seq(bus);
        }
        match mode {
            Mode::Imp => {
                self.rd(bus, self.pc);
                self.implied(op);
                self.done = true;
            }
            Mode::Imm => {
                let v = self.rd(bus, self.pc);
                self.pc = self.pc.wrapping_add(1);
                self.read_op(op, v);
                self.done = true;
            }
            Mode::Zp => match self.step {
                1 => self.fetch_zp_addr(bus),
                s => self.ea_phase(bus, op, s - 2),
            },
            Mode::ZpX | Mode::ZpY => match self.step {
                1 => self.fetch_zp_addr(bus),
                2 => {
                    self.rd(bus, self.addr);
                    let i = if mode == Mode::ZpX { self.x } else { self.y };
                    self.addr = (self.addr as u8).wrapping_add(i) as u16;
                }
                s => self.ea_phase(bus, op, s - 3),
            },
            Mode::Abs => match self.step {
                1 => self.fetch_lo(bus),
                2 => self.fetch_hi(bus),
                s => self.ea_phase(bus, op, s - 3),
            },
            Mode::AbsX | Mode::AbsY => match self.step {
                1 => self.fetch_lo(bus),
                2 => {
                    self.fetch_hi(bus);
                    let i = if mode == Mode::AbsX { self.x } else { self.y };
                    self.index(i);
                }
                3 => self.indexed_read(bus, op),
                s => self.ea_phase(bus, op, s - 4),
            },
            Mode::IndX => match self.step {
                1 => {
                    self.ptr = self.rd(bus, self.pc);
                    self.pc = self.pc.wrapping_add(1);
                }
                2 => {
                    self.rd(bus, self.ptr as u16);
                    self.ptr = self.ptr.wrapping_add(self.x);
                }
                3 => self.addr = self.rd(bus, self.ptr as u16) as u16,
                4 => {
                    let hi = self.rd(bus, self.ptr.wrapping_add(1) as u16);
                    self.addr |= (hi as u16) << 8;
                }
                s => self.ea_phase(bus, op, s - 5),
            },
            Mode::IndY => match self.step {
                1 => {
                    self.ptr = self.rd(bus, self.pc);
                    self.pc = self.pc.wrapping_add(1);
                }
                2 => self.addr = self.rd(bus, self.ptr as u16) as u16,
                3 => {
                    let hi = self.rd(bus, self.ptr.wrapping_add(1) as u16);
                    self.addr |= (hi as u16) << 8;
                    self.index(self.y);
                }
                4 => self.indexed_read(bus, op),
                s => self.ea_phase(bus, op, s - 5),
            },
            Mode::Rel => self.branch(bus),
            Mode::Special => self.special(bus, op),
        }
    }

    // --- addressing helpers -------------------------------------------------------

    fn fetch_zp_addr<B: Bus>(&mut self, bus: &mut B) {
        self.addr = self.rd(bus, self.pc) as u16;
        self.pc = self.pc.wrapping_add(1);
    }

    fn fetch_lo<B: Bus>(&mut self, bus: &mut B) {
        self.addr = self.rd(bus, self.pc) as u16;
        self.pc = self.pc.wrapping_add(1);
    }

    fn fetch_hi<B: Bus>(&mut self, bus: &mut B) {
        let hi = self.rd(bus, self.pc);
        self.addr |= (hi as u16) << 8;
        self.pc = self.pc.wrapping_add(1);
    }

    /// Apply an index register: `addr` becomes the un-fixed address (low byte wrapped),
    /// `base` keeps the original base address.
    fn index(&mut self, i: u8) {
        self.base = self.addr;
        let lo = (self.addr as u8).wrapping_add(i);
        self.crossed = (self.addr & 0xFF) + i as u16 > 0xFF;
        self.addr = (self.addr & 0xFF00) | lo as u16;
    }

    /// First access after indexing: real read if no page crossing (read ops),
    /// otherwise a dummy read at the un-fixed address.
    fn indexed_read<B: Bus>(&mut self, bus: &mut B, op: Op) {
        let v = self.rd(bus, self.addr);
        if op.access() == Access::Read && !self.crossed {
            self.read_op(op, v);
            self.done = true;
        } else if self.crossed {
            self.addr = self.addr.wrapping_add(0x100);
        }
    }

    /// Effective-address phase: k = 0 the access, k = 1/2 the RMW write-back cycles.
    fn ea_phase<B: Bus>(&mut self, bus: &mut B, op: Op, k: u8) {
        match (op.access(), k) {
            (Access::Read, _) => {
                let v = self.rd(bus, self.addr);
                self.read_op(op, v);
                self.done = true;
            }
            (Access::Write, _) => {
                let (addr, v) = self.store_value(op);
                self.wr(bus, addr, v);
                self.done = true;
            }
            (Access::Rmw, 0) => self.data = self.rd(bus, self.addr),
            (Access::Rmw, 1) => {
                self.wr(bus, self.addr, self.data);
                self.data = self.rmw_op(op, self.data);
            }
            (Access::Rmw, _) => {
                self.wr(bus, self.addr, self.data);
                self.done = true;
            }
        }
    }

    fn store_value(&mut self, op: Op) -> (u16, u8) {
        let unstable = |cpu: &Cpu, r: u8| -> (u16, u8) {
            let masked = r & ((cpu.base >> 8) as u8).wrapping_add(1);
            let addr = if cpu.crossed {
                ((masked as u16) << 8) | (cpu.addr & 0xFF)
            } else {
                cpu.addr
            };
            // RDY low during the cycle before the write: the `& (H+1)` drops off the value.
            let v = if cpu.prev_step_stalled { r } else { masked };
            (addr, v)
        };
        match op {
            Op::Sta => (self.addr, self.a),
            Op::Stx => (self.addr, self.x),
            Op::Sty => (self.addr, self.y),
            Op::Sax => (self.addr, self.a & self.x),
            Op::Sha => unstable(self, self.a & self.x),
            Op::Shx => unstable(self, self.x),
            Op::Shy => unstable(self, self.y),
            Op::Tas => {
                self.s = self.a & self.x;
                unstable(self, self.s)
            }
            _ => unreachable!("not a store: {op:?}"),
        }
    }

    // --- control flow -------------------------------------------------------------

    fn branch<B: Bus>(&mut self, bus: &mut B) {
        match self.step {
            1 => {
                self.data = self.rd(bus, self.pc);
                self.pc = self.pc.wrapping_add(1);
                let flag = match self.op >> 6 {
                    0 => N,
                    1 => V,
                    2 => C,
                    _ => Z,
                };
                let want = self.op & 0x20 != 0;
                if (self.p & flag != 0) != want {
                    self.done = true;
                } else {
                    // Taken branch: interrupts are not polled in this cycle.
                    self.skip_poll = true;
                }
            }
            2 => {
                self.rd(bus, self.pc);
                let target = self.pc.wrapping_add(self.data as i8 as u16);
                self.addr = target;
                self.pc = (self.pc & 0xFF00) | (target & 0x00FF);
                if self.pc == target {
                    self.done = true;
                }
            }
            _ => {
                self.rd(bus, self.pc);
                self.pc = self.addr;
                self.done = true;
            }
        }
    }

    fn special<B: Bus>(&mut self, bus: &mut B, op: Op) {
        let sp = |s: u8| 0x0100 | s as u16;
        match (op, self.step) {
            (Op::Jmp, 1) => self.fetch_lo(bus),
            (Op::Jmp, _) => {
                let hi = self.rd(bus, self.pc);
                self.pc = ((hi as u16) << 8) | self.addr;
                self.done = true;
            }
            (Op::JmpInd, 1) => self.fetch_lo(bus),
            (Op::JmpInd, 2) => self.fetch_hi(bus),
            (Op::JmpInd, 3) => self.data = self.rd(bus, self.addr),
            (Op::JmpInd, _) => {
                let hi_addr = (self.addr & 0xFF00) | (self.addr.wrapping_add(1) & 0x00FF);
                let hi = self.rd(bus, hi_addr);
                self.pc = ((hi as u16) << 8) | self.data as u16;
                self.done = true;
            }
            (Op::Jsr, 1) => {
                self.data = self.rd(bus, self.pc);
                self.pc = self.pc.wrapping_add(1);
            }
            (Op::Jsr, 2) => {
                self.rd(bus, sp(self.s));
            }
            (Op::Jsr, 3) => {
                self.wr(bus, sp(self.s), (self.pc >> 8) as u8);
                self.s = self.s.wrapping_sub(1);
            }
            (Op::Jsr, 4) => {
                self.wr(bus, sp(self.s), self.pc as u8);
                self.s = self.s.wrapping_sub(1);
            }
            (Op::Jsr, _) => {
                let hi = self.rd(bus, self.pc);
                self.pc = ((hi as u16) << 8) | self.data as u16;
                self.done = true;
            }
            (Op::Rts, 1) => {
                self.rd(bus, self.pc);
            }
            (Op::Rts, 2) => {
                self.rd(bus, sp(self.s));
                self.s = self.s.wrapping_add(1);
            }
            (Op::Rts, 3) => {
                self.data = self.rd(bus, sp(self.s));
                self.s = self.s.wrapping_add(1);
            }
            (Op::Rts, 4) => {
                let hi = self.rd(bus, sp(self.s));
                self.pc = ((hi as u16) << 8) | self.data as u16;
            }
            (Op::Rts, _) => {
                self.rd(bus, self.pc);
                self.pc = self.pc.wrapping_add(1);
                self.done = true;
            }
            (Op::Rti, 1) => {
                self.rd(bus, self.pc);
            }
            (Op::Rti, 2) => {
                self.rd(bus, sp(self.s));
                self.s = self.s.wrapping_add(1);
            }
            (Op::Rti, 3) => {
                let v = self.rd(bus, sp(self.s));
                self.p = (v & !B) | U;
                self.s = self.s.wrapping_add(1);
            }
            (Op::Rti, 4) => {
                self.data = self.rd(bus, sp(self.s));
                self.s = self.s.wrapping_add(1);
            }
            (Op::Rti, _) => {
                let hi = self.rd(bus, sp(self.s));
                self.pc = ((hi as u16) << 8) | self.data as u16;
                self.done = true;
            }
            (Op::Brk, _) => self.interrupt_seq(bus),
            (Op::Pha | Op::Php, 1) => {
                self.rd(bus, self.pc);
            }
            (Op::Pha | Op::Php, _) => {
                let v = if op == Op::Pha {
                    self.a
                } else {
                    self.p | B | U
                };
                self.wr(bus, sp(self.s), v);
                self.s = self.s.wrapping_sub(1);
                self.done = true;
            }
            (Op::Pla | Op::Plp, 1) => {
                self.rd(bus, self.pc);
            }
            (Op::Pla | Op::Plp, 2) => {
                self.rd(bus, sp(self.s));
                self.s = self.s.wrapping_add(1);
            }
            (Op::Pla | Op::Plp, _) => {
                let v = self.rd(bus, sp(self.s));
                if op == Op::Pla {
                    self.a = v;
                    self.set_nz(v);
                } else {
                    self.p = (v & !B) | U;
                }
                self.done = true;
            }
            (Op::Jam, 1) => {
                self.rd(bus, self.pc);
            }
            (Op::Jam, 2) => {
                self.rd(bus, 0xFFFF);
            }
            (Op::Jam, 3) => {
                self.rd(bus, 0xFFFE);
            }
            (Op::Jam, _) => {
                self.rd(bus, 0xFFFE);
                self.jammed = true;
            }
            _ => unreachable!("not a special op: {op:?}"),
        }
    }

    /// BRK, IRQ/NMI and RESET share one 7-cycle sequence (cycle 1 = opcode fetch).
    fn interrupt_seq<B: Bus>(&mut self, bus: &mut B) {
        let sp = 0x0100 | self.s as u16;
        let is_brk = self.seq == Seq::None;
        let is_reset = self.seq == Seq::Reset;
        match self.step {
            1 => {
                self.rd(bus, self.pc);
                if is_brk {
                    self.pc = self.pc.wrapping_add(1);
                }
            }
            2..=4 => {
                let v = match self.step {
                    2 => (self.pc >> 8) as u8,
                    3 => self.pc as u8,
                    _ if is_brk => self.p | B | U,
                    _ => (self.p & !B) | U,
                };
                if is_reset {
                    self.rd(bus, sp);
                } else {
                    self.wr(bus, sp, v);
                }
                self.s = self.s.wrapping_sub(1);
                if self.step == 3 {
                    // The vector is chosen in cycle 4: an NMI pending by then hijacks
                    // BRK/IRQ; a later one is taken after the sequence (Lorenz nmi).
                    self.addr = if is_reset {
                        0xFFFC
                    } else if self.nmi_pending {
                        self.nmi_pending = false;
                        0xFFFA
                    } else {
                        0xFFFE
                    };
                }
            }
            5 => {
                self.data = self.rd(bus, self.addr);
                self.p |= I;
            }
            _ => {
                let hi = self.rd(bus, self.addr.wrapping_add(1));
                self.pc = ((hi as u16) << 8) | self.data as u16;
                self.seq = Seq::None;
                self.done = true;
                // The sequence does not poll: the handler's first instruction always
                // runs before a further (late) NMI is taken (Lorenz nmi).
                self.int_sample = false;
                self.skip_poll = true;
            }
        }
    }

    // --- ALU ----------------------------------------------------------------------

    #[inline]
    fn set_nz(&mut self, v: u8) {
        self.p = (self.p & !(N | Z)) | (v & N) | if v == 0 { Z } else { 0 };
    }

    #[inline]
    fn set_flag(&mut self, f: u8, on: bool) {
        if on {
            self.p |= f;
        } else {
            self.p &= !f;
        }
    }

    fn compare(&mut self, r: u8, v: u8) {
        let t = r.wrapping_sub(v);
        self.set_nz(t);
        self.set_flag(C, r >= v);
    }

    fn adc(&mut self, v: u8) {
        let a = self.a;
        let c = (self.p & C) as u16;
        let bin = a as u16 + v as u16 + c;
        if self.p & D == 0 {
            self.set_flag(C, bin > 0xFF);
            self.set_flag(V, (!(a ^ v) & (a ^ bin as u8) & 0x80) != 0);
            self.a = bin as u8;
            self.set_nz(self.a);
        } else {
            // NMOS decimal mode: Z from the binary sum, N/V from the intermediate result.
            let mut al = (a & 0x0F) as u16 + (v & 0x0F) as u16 + c;
            if al >= 0x0A {
                al = ((al + 0x06) & 0x0F) + 0x10;
            }
            let mut s = (a & 0xF0) as u16 + (v & 0xF0) as u16 + al;
            self.set_flag(Z, bin as u8 == 0);
            self.set_flag(N, s & 0x80 != 0);
            self.set_flag(V, (!(a ^ v) & (a ^ s as u8) & 0x80) != 0);
            if s >= 0xA0 {
                s += 0x60;
            }
            self.set_flag(C, s >= 0x100);
            self.a = s as u8;
        }
    }

    fn sbc(&mut self, v: u8) {
        let a = self.a;
        let borrow = 1 - (self.p & C) as i16;
        let bin = a as i16 - v as i16 - borrow;
        // NMOS: all flags come from the binary subtraction, also in decimal mode.
        self.set_flag(C, bin >= 0);
        self.set_flag(V, ((a ^ v) & (a ^ bin as u8) & 0x80) != 0);
        self.set_nz(bin as u8);
        if self.p & D == 0 {
            self.a = bin as u8;
        } else {
            let mut al = (a & 0x0F) as i16 - (v & 0x0F) as i16 - borrow;
            if al < 0 {
                al = ((al - 0x06) & 0x0F) - 0x10;
            }
            let mut r = (a & 0xF0) as i16 - (v & 0xF0) as i16 + al;
            if r < 0 {
                r -= 0x60;
            }
            self.a = r as u8;
        }
    }

    fn read_op(&mut self, op: Op, v: u8) {
        match op {
            Op::Lda => {
                self.a = v;
                self.set_nz(v);
            }
            Op::Ldx => {
                self.x = v;
                self.set_nz(v);
            }
            Op::Ldy => {
                self.y = v;
                self.set_nz(v);
            }
            Op::Lax => {
                self.a = v;
                self.x = v;
                self.set_nz(v);
            }
            Op::Adc => self.adc(v),
            Op::Sbc => self.sbc(v),
            Op::And => {
                self.a &= v;
                self.set_nz(self.a);
            }
            Op::Ora => {
                self.a |= v;
                self.set_nz(self.a);
            }
            Op::Eor => {
                self.a ^= v;
                self.set_nz(self.a);
            }
            Op::Cmp => self.compare(self.a, v),
            Op::Cpx => self.compare(self.x, v),
            Op::Cpy => self.compare(self.y, v),
            Op::Bit => {
                self.p =
                    (self.p & !(N | V | Z)) | (v & (N | V)) | if self.a & v == 0 { Z } else { 0 };
            }
            Op::Nop => {}
            Op::Anc => {
                self.a &= v;
                self.set_nz(self.a);
                self.set_flag(C, self.a & 0x80 != 0);
            }
            Op::Alr => {
                let t = self.a & v;
                self.set_flag(C, t & 1 != 0);
                self.a = t >> 1;
                self.set_nz(self.a);
            }
            Op::Arr => self.arr(v),
            Op::Ane => {
                self.a = (self.a | self.ane_magic) & self.x & v;
                self.set_nz(self.a);
            }
            Op::Lxa => {
                self.a = (self.a | self.lxa_magic) & v;
                self.x = self.a;
                self.set_nz(self.a);
            }
            Op::Sbx => {
                let t = self.a & self.x;
                self.set_flag(C, t >= v);
                self.x = t.wrapping_sub(v);
                self.set_nz(self.x);
            }
            Op::Las => {
                let t = v & self.s;
                self.a = t;
                self.x = t;
                self.s = t;
                self.set_nz(t);
            }
            _ => unreachable!("not a read op: {op:?}"),
        }
    }

    fn arr(&mut self, v: u8) {
        let t = self.a & v;
        let c_in = self.p & C;
        let r = (t >> 1) | (c_in << 7);
        if self.p & D == 0 {
            self.a = r;
            self.set_nz(r);
            self.set_flag(C, r & 0x40 != 0);
            self.set_flag(V, ((r >> 6) ^ (r >> 5)) & 1 != 0);
        } else {
            let mut a = r;
            self.set_flag(N, c_in != 0);
            self.set_flag(Z, r == 0);
            self.set_flag(V, (t ^ r) & 0x40 != 0);
            if (t & 0x0F) + (t & 0x01) > 0x05 {
                a = (a & 0xF0) | (a.wrapping_add(0x06) & 0x0F);
            }
            if (t & 0xF0) as u16 + (t & 0x10) as u16 > 0x50 {
                self.p |= C;
                a = a.wrapping_add(0x60);
            } else {
                self.p &= !C;
            }
            self.a = a;
        }
    }

    fn rmw_op(&mut self, op: Op, v: u8) -> u8 {
        match op {
            Op::Asl | Op::Slo => {
                self.set_flag(C, v & 0x80 != 0);
                let r = v << 1;
                if op == Op::Slo {
                    self.a |= r;
                    self.set_nz(self.a);
                } else {
                    self.set_nz(r);
                }
                r
            }
            Op::Lsr | Op::Sre => {
                self.set_flag(C, v & 1 != 0);
                let r = v >> 1;
                if op == Op::Sre {
                    self.a ^= r;
                    self.set_nz(self.a);
                } else {
                    self.set_nz(r);
                }
                r
            }
            Op::Rol | Op::Rla => {
                let r = (v << 1) | (self.p & C);
                self.set_flag(C, v & 0x80 != 0);
                if op == Op::Rla {
                    self.a &= r;
                    self.set_nz(self.a);
                } else {
                    self.set_nz(r);
                }
                r
            }
            Op::Ror | Op::Rra => {
                let r = (v >> 1) | ((self.p & C) << 7);
                self.set_flag(C, v & 1 != 0);
                if op == Op::Rra {
                    self.adc(r);
                } else {
                    self.set_nz(r);
                }
                r
            }
            Op::Inc | Op::Isc => {
                let r = v.wrapping_add(1);
                if op == Op::Isc {
                    self.sbc(r);
                } else {
                    self.set_nz(r);
                }
                r
            }
            Op::Dec | Op::Dcp => {
                let r = v.wrapping_sub(1);
                if op == Op::Dcp {
                    self.compare(self.a, r);
                } else {
                    self.set_nz(r);
                }
                r
            }
            _ => unreachable!("not an RMW op: {op:?}"),
        }
    }

    fn implied(&mut self, op: Op) {
        match op {
            Op::Tax => {
                self.x = self.a;
                self.set_nz(self.x);
            }
            Op::Txa => {
                self.a = self.x;
                self.set_nz(self.a);
            }
            Op::Tay => {
                self.y = self.a;
                self.set_nz(self.y);
            }
            Op::Tya => {
                self.a = self.y;
                self.set_nz(self.a);
            }
            Op::Tsx => {
                self.x = self.s;
                self.set_nz(self.x);
            }
            Op::Txs => self.s = self.x,
            Op::Inx => {
                self.x = self.x.wrapping_add(1);
                self.set_nz(self.x);
            }
            Op::Iny => {
                self.y = self.y.wrapping_add(1);
                self.set_nz(self.y);
            }
            Op::Dex => {
                self.x = self.x.wrapping_sub(1);
                self.set_nz(self.x);
            }
            Op::Dey => {
                self.y = self.y.wrapping_sub(1);
                self.set_nz(self.y);
            }
            Op::Clc => self.p &= !C,
            Op::Sec => self.p |= C,
            Op::Cli => self.p &= !I,
            Op::Sei => self.p |= I,
            Op::Clv => self.p &= !V,
            Op::Cld => self.p &= !D,
            Op::Sed => self.p |= D,
            Op::Nop => {}
            Op::Asl | Op::Lsr | Op::Rol | Op::Ror => self.a = self.rmw_op(op, self.a),
            _ => unreachable!("not an implied op: {op:?}"),
        }
    }
}
