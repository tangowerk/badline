//! Debug API (#134): breakpoints on execution, memory reads/writes and raster lines,
//! with optional conditions; step into / over / out; an execution history. Shared by
//! the GUI debugger, the MCP server and scripting.
//!
//! The debugger drives the machine from outside, one instruction at a time: memory
//! accesses are decoded from the opcode table at each instruction boundary (like the
//! asset ripper), so the emulation's per-cycle path stays exactly as it is. Running
//! under the debugger is slower than a plain run, which is why frontends only use it
//! while breakpoints exist or the history is wanted.
//!
//! Watchpoints stop *after* the instruction that made the access (the value written
//! is in memory then). Accesses the decoder leaves out: stack pushes/pulls, vector
//! fetches and dummy cycles. An instruction cut short by an interrupt counts as not
//! executed.

use super::C64;
use crate::machine::{Machine, TRAP_CONFIRM_CYCLES};
use std::collections::VecDeque;

/// What a breakpoint watches.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// The CPU is about to execute an instruction in the range.
    Exec,
    /// An instruction read from the range.
    Read,
    /// An instruction wrote to the range.
    Write,
    /// Read or write.
    Access,
    /// The raster beam reached a line in the range (stops at the next instruction
    /// boundary).
    Raster,
}

impl Kind {
    pub fn name(self) -> &'static str {
        match self {
            Kind::Exec => "exec",
            Kind::Read => "read",
            Kind::Write => "write",
            Kind::Access => "access",
            Kind::Raster => "raster",
        }
    }

    pub fn from_name(s: &str) -> Option<Kind> {
        Some(match s.to_ascii_lowercase().as_str() {
            "exec" | "x" | "pc" => Kind::Exec,
            "read" | "r" | "load" => Kind::Read,
            "write" | "w" | "store" => Kind::Write,
            "access" | "rw" | "watch" => Kind::Access,
            "raster" | "line" => Kind::Raster,
            _ => return None,
        })
    }
}

/// One breakpoint.
#[derive(Clone, Debug)]
pub struct Break {
    pub id: u32,
    pub kind: Kind,
    /// Address range (inclusive); for [`Kind::Raster`] raster lines.
    pub from: u16,
    pub to: u16,
    /// Condition that must hold as well (checked when the breakpoint matches).
    pub cond: Option<Cond>,
    pub enabled: bool,
    /// Removed after it stopped once.
    pub temporary: bool,
    /// Matches to let pass before stopping.
    pub ignore: u32,
    /// Times it matched (condition true).
    pub hits: u64,
}

impl Break {
    fn covers(&self, v: u16) -> bool {
        (self.from..=self.to).contains(&v)
    }

    /// Short description, e.g. `#3 write $D020-$D021 if A == $00`.
    pub fn describe(&self) -> String {
        let range = if self.kind == Kind::Raster {
            if self.from == self.to {
                format!("line {}", self.from)
            } else {
                format!("lines {}-{}", self.from, self.to)
            }
        } else if self.from == self.to {
            format!("${:04X}", self.from)
        } else {
            format!("${:04X}-${:04X}", self.from, self.to)
        };
        let mut s = format!("#{} {} {range}", self.id, self.kind.name());
        if let Some(c) = &self.cond {
            s += &format!(" if {}", c.text);
        }
        if !self.enabled {
            s += " (off)";
        }
        if self.ignore > 0 {
            s += &format!(" (skip {})", self.ignore);
        }
        if self.temporary {
            s += " (once)";
        }
        s + &format!(" – {} hits", self.hits)
    }
}

/// Why a debugger run stopped.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Stop {
    /// Execution breakpoint `id` at `pc` (not executed yet).
    Exec {
        id: u32,
        pc: u16,
    },
    /// Watchpoint `id`: the instruction at `pc` accessed `addr` (value now in memory).
    Mem {
        id: u32,
        pc: u16,
        addr: u16,
        write: bool,
        value: u8,
    },
    /// Raster breakpoint `id`: the beam reached `line`.
    Raster {
        id: u32,
        line: u16,
    },
    /// A step finished.
    Step,
    /// Jump or branch to itself (see [`Machine::run`]).
    Trap(u16),
    Jammed,
    /// The cycle budget is used up.
    Limit,
}

impl Stop {
    pub fn describe(&self) -> String {
        match self {
            Stop::Exec { id, pc } => format!("breakpoint #{id} at ${pc:04X}"),
            Stop::Mem {
                id,
                pc,
                addr,
                write,
                value,
            } => format!(
                "watchpoint #{id}: ${pc:04X} {} ${addr:04X} (now ${value:02X})",
                if *write { "wrote" } else { "read" }
            ),
            Stop::Raster { id, line } => format!("raster breakpoint #{id}: line {line}"),
            Stop::Step => "step done".into(),
            Stop::Trap(pc) => format!("trap at ${pc:04X}"),
            Stop::Jammed => "CPU jammed".into(),
            Stop::Limit => "cycle limit".into(),
        }
    }
}

/// One executed instruction in the history (registers before it ran).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TraceEntry {
    pub cycle: u64,
    pub pc: u16,
    pub bytes: [u8; 3],
    pub a: u8,
    pub x: u8,
    pub y: u8,
    pub s: u8,
    pub p: u8,
    pub line: u16,
    pub raster_cycle: u8,
}

impl TraceEntry {
    /// One line like a monitor's trace: cycle, raster position, disassembly, registers.
    pub fn line(&self) -> String {
        let b = self.bytes;
        let (text, _) =
            crate::cpu::disasm::disassemble(self.pc, |a| b[a.wrapping_sub(self.pc) as usize % 3]);
        format!(
            "{:>10} {:3}/{:2}  {:<24} A={:02X} X={:02X} Y={:02X} S={:02X} P={:02X}",
            self.cycle, self.line, self.raster_cycle, text, self.a, self.x, self.y, self.s, self.p
        )
    }
}

/// Breakpoints, step state and execution history for one machine.
#[derive(Clone, Debug)]
pub struct Debugger {
    breaks: Vec<Break>,
    next_id: u32,
    history: VecDeque<TraceEntry>,
    /// History length (0 = off).
    pub history_len: usize,
    /// Stop at traps (jump/branch to itself); a remote monitor keeps running.
    pub stop_on_trap: bool,
    until: Until,
    /// Cycle count at the last stop: an exec breakpoint at the PC the machine
    /// stopped at does not stop again when the run continues from there.
    stopped_at: Option<u64>,
    /// Profile per instruction address: [executions, cycles incl. RDY stalls].
    profile: Option<Box<[[u64; 2]]>>,
}

impl Default for Debugger {
    fn default() -> Self {
        Debugger {
            breaks: Vec::new(),
            next_id: 1,
            history: VecDeque::new(),
            history_len: 10_000,
            stop_on_trap: true,
            until: Until::Free,
            stopped_at: None,
            profile: None,
        }
    }
}

/// What ends a step (kept across [`Debugger::run`] calls, so a frontend can run a
/// step in slices).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Until {
    /// Run free (only breakpoints stop).
    Free,
    /// Count down `n` instructions; with `over` a JSR counts as one (the call runs
    /// until it is back at `ret` = (JSR + 3, stack at the JSR)).
    Count {
        n: u64,
        over: bool,
        ret: Option<(u16, u8)>,
    },
    /// The stack rose above `s` through an RTS/RTI (step out).
    Out { s: u8 },
}
impl Debugger {
    pub fn new() -> Debugger {
        Debugger::default()
    }

    /// Add a breakpoint; `cond` is parsed ([`Cond::parse`]). Returns its id.
    pub fn add(
        &mut self,
        kind: Kind,
        from: u16,
        to: u16,
        cond: Option<&str>,
    ) -> Result<u32, String> {
        let cond = cond
            .map(str::trim)
            .filter(|c| !c.is_empty())
            .map(Cond::parse)
            .transpose()?;
        let id = self.next_id;
        self.next_id += 1;
        self.breaks.push(Break {
            id,
            kind,
            from: from.min(to),
            to: from.max(to),
            cond,
            enabled: true,
            temporary: false,
            ignore: 0,
            hits: 0,
        });
        Ok(id)
    }

    pub fn get_mut(&mut self, id: u32) -> Option<&mut Break> {
        self.breaks.iter_mut().find(|b| b.id == id)
    }

    pub fn remove(&mut self, id: u32) -> bool {
        let n = self.breaks.len();
        self.breaks.retain(|b| b.id != id);
        n != self.breaks.len()
    }

    pub fn clear(&mut self) {
        self.breaks.clear();
    }

    pub fn breaks(&self) -> &[Break] {
        &self.breaks
    }

    /// Any enabled breakpoint at all (frontends run plainly without).
    pub fn active(&self) -> bool {
        self.breaks.iter().any(|b| b.enabled)
    }

    /// Executed instructions, oldest first.
    pub fn history(&self) -> impl DoubleEndedIterator<Item = &TraceEntry> + ExactSizeIterator {
        self.history.iter()
    }

    pub fn clear_history(&mut self) {
        self.history.clear();
    }

    /// Run until a breakpoint, trap, JAM or `max_cycles`. A step begun with
    /// `begin_*` continues and ends with [`Stop::Step`].
    pub fn run(&mut self, c64: &mut C64, max_cycles: u64) -> Stop {
        let stop = self.go(c64, max_cycles);
        if stop != Stop::Limit {
            self.until = Until::Free;
            self.stopped_at = Some(c64.cpu.cycles);
        }
        stop
    }

    /// Profiling on/off (counts restart when switched on).
    pub fn set_profiling(&mut self, on: bool) {
        self.profile = on.then(|| vec![[0; 2]; 0x10000].into_boxed_slice());
    }

    /// Profile counts, indexed by address: [executions, cycles].
    pub fn profile(&self) -> Option<&[[u64; 2]]> {
        self.profile.as_deref()
    }

    /// The `n` addresses with the most cycles: (address, executions, cycles).
    pub fn profile_top(&self, n: usize) -> Vec<(u16, u64, u64)> {
        let Some(p) = &self.profile else {
            return Vec::new();
        };
        let mut v: Vec<(u16, u64, u64)> = p
            .iter()
            .enumerate()
            .filter(|(_, c)| c[0] > 0)
            .map(|(a, c)| (a as u16, c[0], c[1]))
            .collect();
        v.sort_by(|a, b| b.2.cmp(&a.2).then(a.0.cmp(&b.0)));
        v.truncate(n);
        v
    }

    /// A step is under way (begun, not finished yet).
    pub fn stepping(&self) -> bool {
        self.until != Until::Free
    }

    /// Cancel a step begun with `begin_*`.
    pub fn cancel_step(&mut self) {
        self.until = Until::Free;
    }

    /// Begin executing `n` instructions; with `over` a JSR counts as one.
    pub fn begin_advance(&mut self, n: u64, over: bool) {
        self.until = Until::Count {
            n: n.max(1),
            over,
            ret: None,
        };
    }

    /// Begin running until the current subroutine or interrupt handler returns.
    pub fn begin_step_out(&mut self, c64: &C64) {
        self.until = Until::Out { s: c64.cpu.s };
    }

    /// Execute `n` instructions (breakpoints still stop earlier).
    pub fn step_into(&mut self, c64: &mut C64, n: u64) -> Stop {
        self.begin_advance(n, false);
        self.run(c64, u64::MAX)
    }

    /// One instruction; a JSR runs until it returns.
    pub fn step_over(&mut self, c64: &mut C64, max_cycles: u64) -> Stop {
        self.begin_advance(1, true);
        self.run(c64, max_cycles)
    }

    /// Run until the current subroutine (or interrupt handler) returns.
    pub fn step_out(&mut self, c64: &mut C64, max_cycles: u64) -> Stop {
        self.begin_step_out(c64);
        self.run(c64, max_cycles)
    }

    fn go(&mut self, c64: &mut C64, max_cycles: u64) -> Stop {
        // Complete an instruction a plain run left half done.
        while !c64.cpu.at_instruction_boundary() && !c64.cpu.is_jammed() {
            c64.tick();
        }
        let start = c64.cpu.cycles;
        let mut first = self.stopped_at.take() == Some(start);
        let watches = self
            .breaks
            .iter()
            .any(|b| b.enabled && matches!(b.kind, Kind::Read | Kind::Write | Kind::Access));
        let raster = self
            .breaks
            .iter()
            .any(|b| b.enabled && b.kind == Kind::Raster);
        let mut trap: Option<(u16, [u8; 3], u64)> = None;
        loop {
            if c64.cpu.is_jammed() {
                return Stop::Jammed;
            }
            let pc = c64.cpu.pc;
            if !first && let Some(id) = self.check_exec(c64, pc) {
                return Stop::Exec { id, pc };
            }
            first = false;
            if c64.cpu.cycles - start >= max_cycles {
                return Stop::Limit;
            }
            let (s0, op) = (c64.cpu.s, c64.bus.peek(pc));
            let accesses = if watches {
                super::rip::decode(c64)
            } else {
                Vec::new()
            };
            if self.history_len > 0 {
                self.record(c64);
            }
            // Execute one instruction (cycle by cycle when the raster is watched).
            // A fetch stalled by RDY leaves the CPU at the boundary: the instruction
            // has only run once the CPU left it.
            let t0 = c64.cpu.cycles;
            let mut line_hit = None;
            let mut started = false;
            let mut n = 0;
            loop {
                let before = c64.bus.vic.line;
                c64.tick();
                n += 1;
                if raster && c64.bus.vic.line != before && line_hit.is_none() {
                    line_hit = self.check_raster(c64, c64.bus.vic.line);
                }
                let boundary = c64.cpu.at_instruction_boundary();
                started |= !boundary;
                if (started && boundary) || c64.cpu.is_jammed() || n > 10_000 {
                    break;
                }
            }
            let now = c64.cpu.pc;
            let interrupted = {
                let vec = |a: u16| u16::from_le_bytes([c64.bus.peek(a), c64.bus.peek(a + 1)]);
                c64.cpu.s == s0.wrapping_sub(3)
                    && op != 0x00
                    && (now == vec(0xFFFE) || now == vec(0xFFFA))
            };
            if !interrupted && let Some(p) = &mut self.profile {
                let e = &mut p[pc as usize];
                e[0] += 1;
                e[1] += c64.cpu.cycles - t0;
            }
            if interrupted && self.history_len > 0 {
                // The instruction did not run: the interrupt sequence took its place.
                self.history.pop_back();
            }
            if !interrupted && let Some(stop) = self.check_mem(c64, pc, &accesses) {
                return stop;
            }
            if let Some((id, line)) = line_hit {
                return Stop::Raster { id, line };
            }
            if !interrupted {
                let s = c64.cpu.s;
                match &mut self.until {
                    Until::Count { n, over, ret } => {
                        match *ret {
                            Some((rpc, rs)) => {
                                if now == rpc && above(s, rs) >= 0 {
                                    *ret = None;
                                    *n -= 1;
                                }
                            }
                            None if *over && op == 0x20 => {
                                *ret = Some((pc.wrapping_add(3), s0));
                            }
                            None => *n -= 1,
                        }
                        if *n == 0 {
                            return Stop::Step;
                        }
                    }
                    Until::Out { s: base } if above(s, *base) > 0 && matches!(op, 0x60 | 0x40) => {
                        return Stop::Step;
                    }
                    _ => {}
                }
            }
            // Trap: a jump/branch to itself that stays unmodified.
            if self.stop_on_trap {
                let cycles = c64.cpu.cycles;
                match trap {
                    Some((tpc, code, since)) => {
                        if c64.code_at(tpc) != code {
                            trap = None;
                        } else if cycles - since >= TRAP_CONFIRM_CYCLES && now == tpc {
                            return Stop::Trap(tpc);
                        }
                    }
                    None if now == pc && c64.self_jump(pc) => {
                        trap = Some((pc, c64.code_at(pc), cycles))
                    }
                    None => {}
                }
            }
        }
    }

    fn record(&mut self, c64: &C64) {
        let cpu = &c64.cpu;
        let pc = cpu.pc;
        if self.history.len() >= self.history_len {
            self.history.pop_front();
        }
        self.history.push_back(TraceEntry {
            cycle: cpu.cycles,
            pc,
            bytes: c64.code_at(pc),
            a: cpu.a,
            x: cpu.x,
            y: cpu.y,
            s: cpu.s,
            p: cpu.p,
            line: c64.bus.vic.line,
            raster_cycle: c64.bus.vic.cycle,
        });
    }

    /// First matching breakpoint of `kind`s for value `v` whose condition holds and
    /// whose ignore count is used up.
    fn hit(&mut self, c64: &C64, v: u16, pred: impl Fn(Kind) -> bool) -> Option<u32> {
        let mut stop = None;
        for b in self.breaks.iter_mut() {
            if !b.enabled || !pred(b.kind) || !b.covers(v) {
                continue;
            }
            if let Some(c) = &b.cond
                && !c.eval(c64)
            {
                continue;
            }
            b.hits += 1;
            if b.ignore > 0 {
                b.ignore -= 1;
                continue;
            }
            stop.get_or_insert(b.id);
        }
        if let Some(id) = stop {
            self.breaks.retain(|b| !(b.id == id && b.temporary));
        }
        stop
    }

    fn check_exec(&mut self, c64: &C64, pc: u16) -> Option<u32> {
        self.hit(c64, pc, |k| k == Kind::Exec)
    }

    fn check_raster(&mut self, c64: &C64, line: u16) -> Option<(u32, u16)> {
        self.hit(c64, line, |k| k == Kind::Raster)
            .map(|id| (id, line))
    }

    fn check_mem(&mut self, c64: &C64, pc: u16, accesses: &[(u16, bool)]) -> Option<Stop> {
        // Operand/opcode fetches are part of the decoded list; only data accesses
        // count for watchpoints.
        let len = crate::cpu::disasm::length(c64.bus.peek(pc)).max(1);
        for &(addr, write) in accesses {
            if addr.wrapping_sub(pc) < len && !write {
                continue;
            }
            let pred = |k: Kind| match k {
                Kind::Read => !write,
                Kind::Write => write,
                Kind::Access => true,
                _ => false,
            };
            if let Some(id) = self.hit(c64, addr, pred) {
                return Some(Stop::Mem {
                    id,
                    pc,
                    addr,
                    write,
                    value: c64.bus.peek(addr),
                });
            }
        }
        None
    }
}

/// How far stack pointer `s` is above `base` (wraps around the page: a stack that
/// grew from $00 to $FE is two deeper, not 254 higher).
fn above(s: u8, base: u8) -> i8 {
    s.wrapping_sub(base) as i8
}

/// Breakpoint condition: comparisons of registers, raster position and memory.
///
/// Values: `A X Y S P PC`, `LINE` (raster line), `CYC` (raster cycle), `[addr]`
/// (byte through the CPU view, side-effect free), numbers (`$hex`, `%bin`, decimal),
/// flags `N V B D I Z C` (0/1). Operators: `== != < > <= >=`, `&` (bit and), `| + - *`,
/// `/` (integer division, by 0 gives 0), `>> <<` (shifts), `&& ||`, `!`, parentheses. Example: `A == $20 && [$D012] > 100`.
/// `[addr]@n` = the byte n frames ago (n = 1..=[`MAX_PAST`]; the address from
/// numbers and loop variables only): only agent rules keep that history
/// ([`value_past`](Cond::value_past)); everywhere else it reads the byte as it is now.
/// Functions: `abs(x)`, `min(a, b)`, `max(a, b)`; loops over a variable with constant
/// bounds (at most 256 values): `any(i, 0, 11, cond)`, `all(…)`, `count(…)` (how many),
/// `best(i, 0, 11, cond, key)` = the `i` with the smallest `key` among those where
/// `cond` holds (-1 if none) – e.g. the nearest enemy slot, read with `[$34 + best(…)]`;
/// `let(t, value, body)` names a value for `body`
/// (`let(t, best(…), t >= 0 && [$34 + t] > [$46])`).
#[derive(Clone, Debug)]
pub struct Cond {
    pub text: String,
    expr: Expr,
}

/// Deepest `[addr]@n` in frames.
pub const MAX_PAST: u8 = 50;

#[derive(Clone, Debug)]
enum Expr {
    Num(i64),
    Reg(Reg),
    Mem(Box<Expr>),
    /// `[addr]@n`: the byte `n` frames ago.
    Past(u16, u8),
    /// `[addr]@n` with an address from loop variables.
    PastAt(Box<Expr>, u8),
    /// Loop variable (index into the variables in scope).
    Var(u8),
    Call(Func, Vec<Expr>),
    /// `let(t, value, body)`: `body` with variable `var` = `value`; the values it can
    /// take when `value` is a `best(…)` (for `@` addresses).
    Let(u8, Box<Expr>, Box<Expr>, Option<(i64, i64)>),
    Loop {
        kind: LoopKind,
        var: u8,
        from: i64,
        to: i64,
        cond: Box<Expr>,
        key: Option<Box<Expr>>,
    },
    Not(Box<Expr>),
    Bin(Box<Expr>, BinOp, Box<Expr>),
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Func {
    Abs,
    Min,
    Max,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum LoopKind {
    Any,
    All,
    Count,
    Best,
}

/// Nested loops at most.
const MAX_VARS: usize = 4;
type Vars = [i64; MAX_VARS];

/// What an evaluation reads.
struct Ctx<'a> {
    mem: &'a dyn Fn(u16) -> u8,
    reg: &'a dyn Fn(Reg) -> i64,
    past: &'a dyn Fn(u16, u8) -> u8,
}

#[derive(Clone, Copy, Debug)]
enum Reg {
    A,
    X,
    Y,
    S,
    P,
    Pc,
    Line,
    Cyc,
    Flag(u8),
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum BinOp {
    Or,
    And,
    Eq,
    Ne,
    Lt,
    Gt,
    Le,
    Ge,
    BitAnd,
    BitOr,
    Add,
    Sub,
    Mul,
    Div,
    Shr,
    Shl,
}

impl Cond {
    pub fn parse(text: &str) -> Result<Cond, String> {
        Self::parse_radix(text, false)
    }

    /// Like [`parse`](Self::parse), but plain numbers are hex (VICE monitor
    /// conditions: `A == ff`); `#` marks decimal there.
    pub fn parse_vice(text: &str) -> Result<Cond, String> {
        Self::parse_radix(text, true)
    }

    fn parse_radix(text: &str, hex: bool) -> Result<Cond, String> {
        let toks = tokenize(text)?;
        let mut p = Parser {
            toks,
            at: 0,
            vars: Vec::new(),
            lets: Vec::new(),
            hex,
        };
        let expr = p.or()?;
        if p.at != p.toks.len() {
            return Err(format!("unexpected '{}' in condition", p.toks[p.at]));
        }
        Ok(Cond {
            text: text.trim().to_string(),
            expr,
        })
    }

    pub fn eval(&self, c64: &C64) -> bool {
        self.value(c64) != 0
    }

    /// The expression's value (conditions are 0/1; `[$FB] + [$FC] * 256` is a number).
    pub fn value(&self, c64: &C64) -> i64 {
        let mem = |a| c64.bus.peek(a);
        let ctx = Ctx {
            mem: &mem,
            reg: &|r| reg_value(r, c64),
            past: &|a, _| mem(a),
        };
        eval(&self.expr, &ctx, [0; MAX_VARS])
    }

    /// Value with `[addr]@n` read through `past(addr, n)` (the caller keeps the
    /// history, see [`past_reads`](Self::past_reads)).
    pub fn value_past(&self, c64: &C64, past: &dyn Fn(u16, u8) -> u8) -> i64 {
        let ctx = Ctx {
            mem: &|a| c64.bus.peek(a),
            reg: &|r| reg_value(r, c64),
            past,
        };
        eval(&self.expr, &ctx, [0; MAX_VARS])
    }

    /// Value over a plain 64 KiB RAM image (`[addr]` = RAM byte; registers, raster
    /// position and flags read 0) – for recorded sessions that keep RAM only.
    pub fn value_ram(&self, ram: &[u8]) -> i64 {
        let ctx = Ctx {
            mem: &|a| ram[a as usize],
            reg: &|_| 0,
            past: &|a, _| ram[a as usize],
        };
        eval(&self.expr, &ctx, [0; MAX_VARS])
    }

    /// Every `[addr]@n` in the expression: `(addr, n)` (loops expanded).
    pub fn past_reads(&self) -> Vec<(u16, u8)> {
        fn walk(e: &Expr, vars: Vars, out: &mut Vec<(u16, u8)>) {
            match e {
                Expr::Past(a, n) => out.push((*a, *n)),
                Expr::PastAt(a, n) => {
                    if let Some(a) = pure_value(a, vars) {
                        out.push((a as u16, *n));
                    }
                }
                Expr::Mem(a) | Expr::Not(a) => walk(a, vars, out),
                Expr::Bin(a, _, b) => {
                    walk(a, vars, out);
                    walk(b, vars, out);
                }
                Expr::Call(_, args) => args.iter().for_each(|a| walk(a, vars, out)),
                Expr::Let(var, v, b, range) => {
                    walk(v, vars, out);
                    match range {
                        Some((from, to)) => {
                            for x in *from..=*to {
                                let mut vs = vars;
                                vs[*var as usize] = x;
                                walk(b, vs, out);
                            }
                        }
                        None => walk(b, vars, out),
                    }
                }
                Expr::Loop {
                    var,
                    from,
                    to,
                    cond,
                    key,
                    ..
                } => {
                    for v in *from..=*to {
                        let mut vs = vars;
                        vs[*var as usize] = v;
                        walk(cond, vs, out);
                        if let Some(k) = key {
                            walk(k, vs, out);
                        }
                    }
                }
                Expr::Num(_) | Expr::Reg(_) | Expr::Var(_) => {}
            }
        }
        let mut out = Vec::new();
        walk(&self.expr, [0; MAX_VARS], &mut out);
        out.sort_unstable();
        out.dedup();
        out
    }

    /// Whether the expression reads only memory (no registers or raster position).
    pub fn memory_only(&self) -> bool {
        fn walk(e: &Expr) -> bool {
            match e {
                Expr::Num(_) | Expr::Past(..) | Expr::Var(_) => true,
                Expr::Reg(_) => false,
                Expr::Mem(a) | Expr::Not(a) | Expr::PastAt(a, _) => walk(a),
                Expr::Bin(a, _, b) => walk(a) && walk(b),
                Expr::Call(_, args) => args.iter().all(walk),
                Expr::Let(_, v, b, _) => walk(v) && walk(b),
                Expr::Loop { cond, key, .. } => walk(cond) && key.as_deref().is_none_or(walk),
            }
        }
        walk(&self.expr)
    }
}

fn reg_value(r: Reg, c64: &C64) -> i64 {
    let cpu = &c64.cpu;
    match r {
        Reg::A => cpu.a as i64,
        Reg::X => cpu.x as i64,
        Reg::Y => cpu.y as i64,
        Reg::S => cpu.s as i64,
        Reg::P => cpu.p as i64,
        Reg::Pc => cpu.pc as i64,
        Reg::Line => c64.bus.vic.line as i64,
        Reg::Cyc => c64.bus.vic.cycle as i64,
        Reg::Flag(bit) => ((cpu.p >> bit) & 1) as i64,
    }
}

fn eval(e: &Expr, ctx: &Ctx, vars: Vars) -> i64 {
    match e {
        Expr::Num(n) => *n,
        Expr::Reg(r) => (ctx.reg)(*r),
        Expr::Var(v) => vars[*v as usize],
        Expr::Let(v, val, body, _) => {
            let mut vs = vars;
            vs[*v as usize] = eval(val, ctx, vars);
            eval(body, ctx, vs)
        }
        Expr::Mem(a) => (ctx.mem)(eval(a, ctx, vars) as u16) as i64,
        Expr::Past(a, n) => (ctx.past)(*a, *n) as i64,
        Expr::PastAt(a, n) => (ctx.past)(eval(a, ctx, vars) as u16, *n) as i64,
        Expr::Not(a) => (eval(a, ctx, vars) == 0) as i64,
        Expr::Call(f, args) => {
            let x = eval(&args[0], ctx, vars);
            match f {
                Func::Abs => x.wrapping_abs(),
                Func::Min => x.min(eval(&args[1], ctx, vars)),
                Func::Max => x.max(eval(&args[1], ctx, vars)),
            }
        }
        Expr::Loop {
            kind,
            var,
            from,
            to,
            cond,
            key,
        } => {
            let mut count = 0;
            let mut best: Option<(i64, i64)> = None;
            for v in *from..=*to {
                let mut vs = vars;
                vs[*var as usize] = v;
                let hit = eval(cond, ctx, vs) != 0;
                match kind {
                    LoopKind::Any if hit => return 1,
                    LoopKind::All if !hit => return 0,
                    LoopKind::Count if hit => count += 1,
                    LoopKind::Best if hit => {
                        let k = key.as_ref().map_or(0, |k| eval(k, ctx, vs));
                        if best.is_none_or(|(_, bk)| k < bk) {
                            best = Some((v, k));
                        }
                    }
                    _ => {}
                }
            }
            match kind {
                LoopKind::Any => 0,
                LoopKind::All => 1,
                LoopKind::Count => count,
                LoopKind::Best => best.map_or(-1, |b| b.0),
            }
        }
        Expr::Bin(a, op, b) => {
            let (x, y) = (eval(a, ctx, vars), eval(b, ctx, vars));
            match op {
                BinOp::Or => (x != 0 || y != 0) as i64,
                BinOp::And => (x != 0 && y != 0) as i64,
                BinOp::Eq => (x == y) as i64,
                BinOp::Ne => (x != y) as i64,
                BinOp::Lt => (x < y) as i64,
                BinOp::Gt => (x > y) as i64,
                BinOp::Le => (x <= y) as i64,
                BinOp::Ge => (x >= y) as i64,
                BinOp::BitAnd => x & y,
                BinOp::BitOr => x | y,
                BinOp::Add => x.wrapping_add(y),
                BinOp::Sub => x.wrapping_sub(y),
                BinOp::Mul => x.wrapping_mul(y),
                BinOp::Div => x.checked_div(y).unwrap_or(0),
                BinOp::Shr => x.wrapping_shr(y.clamp(0, 63) as u32),
                BinOp::Shl => x.wrapping_shl(y.clamp(0, 63) as u32),
            }
        }
    }
}

/// The value of an expression of numbers, loop variables and functions only
/// (`None` when it reads memory, registers or loops).
fn pure_value(e: &Expr, vars: Vars) -> Option<i64> {
    fn pure(e: &Expr) -> bool {
        match e {
            Expr::Num(_) | Expr::Var(_) => true,
            Expr::Not(a) => pure(a),
            Expr::Bin(a, _, b) => pure(a) && pure(b),
            Expr::Call(_, args) => args.iter().all(pure),
            _ => false,
        }
    }
    let ctx = Ctx {
        mem: &|_| 0,
        reg: &|_| 0,
        past: &|_, _| 0,
    };
    pure(e).then(|| eval(e, &ctx, vars))
}

fn tokenize(s: &str) -> Result<Vec<String>, String> {
    let mut out = Vec::new();
    let c: Vec<char> = s.chars().collect();
    let mut i = 0;
    while i < c.len() {
        let ch = c[i];
        if ch.is_whitespace() || ch == '.' {
            i += 1;
            continue;
        }
        let two: String = c[i..(i + 2).min(c.len())].iter().collect();
        if ["==", "!=", "<=", ">=", "&&", "||", ">>", "<<"].contains(&two.as_str()) {
            out.push(two);
            i += 2;
        } else if "<>()[]!&|+-*/=@,".contains(ch) {
            out.push(if ch == '=' {
                "==".into()
            } else {
                ch.to_string()
            });
            i += 1;
        } else if ch.is_ascii_alphanumeric() || ch == '$' || ch == '%' || ch == '_' || ch == '#' {
            let start = i;
            i += 1;
            while i < c.len() && (c[i].is_ascii_alphanumeric() || c[i] == '_') {
                i += 1;
            }
            out.push(c[start..i].iter().collect());
        } else {
            return Err(format!("unexpected '{ch}' in condition"));
        }
    }
    Ok(out)
}

struct Parser {
    toks: Vec<String>,
    at: usize,
    /// Variables in scope (innermost last); `lets[i]` = bound by `let` (its value is
    /// not known before the run, so `@` addresses may not use it).
    vars: Vec<String>,
    lets: Vec<bool>,
    /// Plain numbers are hex.
    hex: bool,
}

impl Parser {
    fn peek(&self) -> Option<&str> {
        self.toks.get(self.at).map(String::as_str)
    }

    fn eat(&mut self, t: &str) -> bool {
        if self.peek() == Some(t) {
            self.at += 1;
            true
        } else {
            false
        }
    }

    fn binary(
        &mut self,
        ops: &[(&str, BinOp)],
        next: fn(&mut Parser) -> Result<Expr, String>,
    ) -> Result<Expr, String> {
        let mut e = next(self)?;
        'outer: loop {
            for (t, op) in ops {
                if self.eat(t) {
                    e = Expr::Bin(Box::new(e), *op, Box::new(next(self)?));
                    continue 'outer;
                }
            }
            return Ok(e);
        }
    }

    fn or(&mut self) -> Result<Expr, String> {
        self.binary(&[("||", BinOp::Or)], Parser::and)
    }

    fn and(&mut self) -> Result<Expr, String> {
        self.binary(&[("&&", BinOp::And)], Parser::cmp)
    }

    fn cmp(&mut self) -> Result<Expr, String> {
        self.binary(
            &[
                ("==", BinOp::Eq),
                ("!=", BinOp::Ne),
                ("<=", BinOp::Le),
                (">=", BinOp::Ge),
                ("<", BinOp::Lt),
                (">", BinOp::Gt),
            ],
            Parser::bits,
        )
    }

    fn bits(&mut self) -> Result<Expr, String> {
        self.binary(&[("&", BinOp::BitAnd), ("|", BinOp::BitOr)], Parser::shift)
    }

    fn shift(&mut self) -> Result<Expr, String> {
        self.binary(&[(">>", BinOp::Shr), ("<<", BinOp::Shl)], Parser::sum)
    }

    fn sum(&mut self) -> Result<Expr, String> {
        self.binary(&[("+", BinOp::Add), ("-", BinOp::Sub)], Parser::product)
    }

    fn product(&mut self) -> Result<Expr, String> {
        self.binary(&[("*", BinOp::Mul), ("/", BinOp::Div)], Parser::unary)
    }

    fn unary(&mut self) -> Result<Expr, String> {
        if self.eat("!") {
            return Ok(Expr::Not(Box::new(self.unary()?)));
        }
        if self.eat("(") {
            let e = self.or()?;
            if !self.eat(")") {
                return Err("missing ')' in condition".into());
            }
            return Ok(e);
        }
        if self.eat("[") {
            let e = self.or()?;
            if !self.eat("]") {
                return Err("missing ']' in condition".into());
            }
            if self.eat("@") {
                let n = self
                    .toks
                    .get(self.at)
                    .and_then(|t| t.parse::<u8>().ok())
                    .filter(|n| (1..=MAX_PAST).contains(n))
                    .ok_or(format!("'@' needs a frame count 1-{MAX_PAST}"))?;
                self.at += 1;
                if let Some(a) = pure_value(&e, [0; MAX_VARS])
                    && !uses_vars(&e)
                {
                    return Ok(Expr::Past(a as u16, n));
                }
                if pure_value(&e, [0; MAX_VARS]).is_none() || self.uses_lets(&e) {
                    return Err(
                        "[addr]@n: the address may use numbers and loop variables only".into(),
                    );
                }
                return Ok(Expr::PastAt(Box::new(e), n));
            }
            return Ok(Expr::Mem(Box::new(e)));
        }
        let Some(t) = self.toks.get(self.at).cloned() else {
            return Err("condition ends too early".into());
        };
        self.at += 1;
        if let Some(v) = self.vars.iter().rposition(|n| n.eq_ignore_ascii_case(&t)) {
            return Ok(Expr::Var(v as u8));
        }
        if self.peek() == Some("(") {
            let name = t.to_ascii_lowercase();
            if let Some(e) = self.call(&name)? {
                return Ok(e);
            }
        }
        let reg = match t.to_ascii_uppercase().as_str() {
            "A" => Some(Reg::A),
            "X" => Some(Reg::X),
            "Y" => Some(Reg::Y),
            "S" | "SP" => Some(Reg::S),
            "P" => Some(Reg::P),
            "PC" => Some(Reg::Pc),
            "LINE" | "RL" => Some(Reg::Line),
            "CYC" | "CY" => Some(Reg::Cyc),
            "N" => Some(Reg::Flag(7)),
            "V" => Some(Reg::Flag(6)),
            "B" => Some(Reg::Flag(4)),
            "D" => Some(Reg::Flag(3)),
            "I" => Some(Reg::Flag(2)),
            "Z" => Some(Reg::Flag(1)),
            "C" => Some(Reg::Flag(0)),
            _ => None,
        };
        if let Some(r) = reg {
            return Ok(Expr::Reg(r));
        }
        let num = if self.hex {
            match t.strip_prefix('#') {
                Some(d) => d.parse().ok(),
                None if t.starts_with(['$', '%']) || t.starts_with("0x") => parse_number(&t),
                None => i64::from_str_radix(&t, 16).ok(),
            }
        } else {
            parse_number(&t)
        };
        num.map(Expr::Num)
            .ok_or_else(|| format!("unknown value '{t}' in condition"))
    }
}

impl Parser {
    /// `name(` … `)`: a function or a loop; `None` if `name` is neither.
    fn call(&mut self, name: &str) -> Result<Option<Expr>, String> {
        let func = match name {
            "abs" => Some((Func::Abs, 1)),
            "min" => Some((Func::Min, 2)),
            "max" => Some((Func::Max, 2)),
            _ => None,
        };
        if name == "let" {
            self.at += 1; // (
            let var = self
                .toks
                .get(self.at)
                .filter(|t| t.chars().next().is_some_and(|c| c.is_ascii_alphabetic()))
                .cloned()
                .ok_or("let(name, value, expression): a name first")?;
            self.at += 1;
            if !self.eat(",") {
                return Err("let(name, value, expression)".into());
            }
            let val = self.or()?;
            if !self.eat(",") {
                return Err("let(name, value, expression)".into());
            }
            if self.vars.len() >= MAX_VARS {
                return Err(format!("variables nest {MAX_VARS} deep at most"));
            }
            // A best(…) can only give its loop's values (or -1): @ may use it.
            let range = match &val {
                Expr::Loop {
                    kind: LoopKind::Best,
                    from,
                    to,
                    ..
                } => Some((*from, *to)),
                _ => None,
            };
            self.vars.push(var);
            self.lets.push(range.is_none());
            let body = self.or();
            let v = (self.vars.len() - 1) as u8;
            self.vars.pop();
            self.lets.pop();
            let body = body?;
            if !self.eat(")") {
                return Err("missing ')' after let(".into());
            }
            return Ok(Some(Expr::Let(v, Box::new(val), Box::new(body), range)));
        }
        let kind = match name {
            "any" => Some(LoopKind::Any),
            "all" => Some(LoopKind::All),
            "count" => Some(LoopKind::Count),
            "best" => Some(LoopKind::Best),
            _ => None,
        };
        if func.is_none() && kind.is_none() {
            return Ok(None);
        }
        self.at += 1; // (
        if let Some((f, n)) = func {
            let mut args = vec![self.or()?];
            while args.len() < n {
                if !self.eat(",") {
                    return Err(format!("{name}() takes {n} values"));
                }
                args.push(self.or()?);
            }
            if !self.eat(")") {
                return Err(format!("missing ')' after {name}("));
            }
            return Ok(Some(Expr::Call(f, args)));
        }
        let kind = kind.expect("checked");
        let usage = if kind == LoopKind::Best {
            "best(var, from, to, cond, key)"
        } else {
            "any|all|count(var, from, to, cond)"
        };
        let var = self
            .toks
            .get(self.at)
            .filter(|t| t.chars().next().is_some_and(|c| c.is_ascii_alphabetic()))
            .cloned()
            .ok_or(format!("{usage}: a variable name first"))?;
        self.at += 1;
        let bound = |p: &mut Parser| -> Result<i64, String> {
            if !p.eat(",") {
                return Err(usage.to_string());
            }
            let e = p.sum()?;
            pure_value(&e, [0; MAX_VARS])
                .filter(|_| !uses_vars(&e))
                .ok_or(format!("{usage}: from and to must be numbers"))
        };
        let from = bound(self)?;
        let to = bound(self)?;
        if to < from || to - from > 255 {
            return Err(format!("{usage}: at most 256 values, from <= to"));
        }
        if self.vars.len() >= MAX_VARS {
            return Err(format!("loops nest {MAX_VARS} deep at most"));
        }
        if !self.eat(",") {
            return Err(usage.to_string());
        }
        self.vars.push(var);
        self.lets.push(false);
        let cond = self.or();
        let key = if kind == LoopKind::Best {
            if cond.is_ok() && !self.eat(",") {
                self.vars.pop();
                self.lets.pop();
                return Err(usage.to_string());
            }
            Some(self.or())
        } else {
            None
        };
        let v = (self.vars.len() - 1) as u8;
        self.vars.pop();
        self.lets.pop();
        let cond = cond?;
        let key = key.transpose()?;
        if !self.eat(")") {
            return Err(format!("missing ')' after {name}("));
        }
        Ok(Some(Expr::Loop {
            kind,
            var: v,
            from,
            to,
            cond: Box::new(cond),
            key: key.map(Box::new),
        }))
    }
}

impl Parser {
    /// Whether `e` reads a `let` variable.
    fn uses_lets(&self, e: &Expr) -> bool {
        match e {
            Expr::Var(v) => self.lets.get(*v as usize).copied().unwrap_or(false),
            Expr::Num(_) | Expr::Reg(_) | Expr::Past(..) => false,
            Expr::Mem(a) | Expr::Not(a) | Expr::PastAt(a, _) => self.uses_lets(a),
            Expr::Bin(a, _, b) | Expr::Let(_, a, b, _) => self.uses_lets(a) || self.uses_lets(b),
            Expr::Call(_, args) => args.iter().any(|a| self.uses_lets(a)),
            Expr::Loop { cond, key, .. } => {
                self.uses_lets(cond) || key.as_deref().is_some_and(|k| self.uses_lets(k))
            }
        }
    }
}

/// Whether an expression reads a loop variable.
fn uses_vars(e: &Expr) -> bool {
    match e {
        Expr::Var(_) => true,
        Expr::Num(_) | Expr::Reg(_) | Expr::Past(..) => false,
        Expr::Mem(a) | Expr::Not(a) | Expr::PastAt(a, _) => uses_vars(a),
        Expr::Bin(a, _, b) => uses_vars(a) || uses_vars(b),
        Expr::Call(_, args) => args.iter().any(uses_vars),
        Expr::Let(_, v, b, _) => uses_vars(v) || uses_vars(b),
        Expr::Loop { cond, key, .. } => uses_vars(cond) || key.as_deref().is_some_and(uses_vars),
    }
}

/// `$hex`, `0xhex`, `%bin` or decimal.
pub fn parse_number(t: &str) -> Option<i64> {
    let t = t.trim();
    if let Some(h) = t.strip_prefix('$').or_else(|| t.strip_prefix("0x")) {
        i64::from_str_radix(h, 16).ok()
    } else if let Some(b) = t.strip_prefix('%') {
        i64::from_str_radix(b, 2).ok()
    } else {
        t.parse().ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::c64::roms::Roms;

    /// LDX #0; loop: STX $D020; JSR sub; INX; JMP loop; sub: LDA $C000; RTS – at $1000,
    /// interrupts off.
    fn machine() -> C64 {
        let mut m = C64::new(Roms::synthetic(0xE000));
        let code = [
            0xA2, 0x00, 0x8E, 0x20, 0xD0, 0x20, 0x10, 0x10, 0xE8, 0x4C, 0x02, 0x10,
        ];
        for (i, b) in code.iter().enumerate() {
            m.poke(0x1000 + i as u16, *b);
        }
        for (i, b) in [0xAD, 0x00, 0xC0, 0x60].iter().enumerate() {
            m.poke(0x1010 + i as u16, *b);
        }
        m.cpu.set_pc(0x1000);
        m.cpu.p |= 0x04;
        m
    }

    #[test]
    fn exec_breakpoint_and_steps() {
        let mut m = machine();
        let mut d = Debugger::new();
        let id = d.add(Kind::Exec, 0x1005, 0x1005, None).unwrap();
        assert_eq!(d.run(&mut m, 1_000_000), Stop::Exec { id, pc: 0x1005 });
        // Step over the JSR: back after it, the subroutine ran.
        assert_eq!(d.step_over(&mut m, 1_000_000), Stop::Step);
        assert_eq!(m.cpu.pc, 0x1008);
        // Into the subroutine, then out again.
        d.clear();
        d.add(Kind::Exec, 0x1010, 0x1010, None).unwrap();
        assert!(matches!(
            d.run(&mut m, 1_000_000),
            Stop::Exec { pc: 0x1010, .. }
        ));
        assert_eq!(d.step_into(&mut m, 1), Stop::Step);
        assert_eq!(m.cpu.pc, 0x1013);
        assert_eq!(d.step_out(&mut m, 1_000_000), Stop::Step);
        assert_eq!(m.cpu.pc, 0x1008);
        // History: the last instruction was the RTS.
        assert_eq!(d.history().last().unwrap().pc, 0x1013);
        assert!(d.history().last().unwrap().line().contains("RTS"));
    }

    #[test]
    fn watchpoints_with_condition() {
        let mut m = machine();
        let mut d = Debugger::new();
        let id = d.add(Kind::Write, 0xD020, 0xD020, Some("X == 3")).unwrap();
        let stop = d.run(&mut m, 1_000_000);
        assert_eq!(
            stop,
            Stop::Mem {
                id,
                pc: 0x1002,
                addr: 0xD020,
                write: true,
                value: 0xF3
            }
        );
        assert_eq!(m.cpu.pc, 0x1005);
        assert_eq!(d.breaks()[0].hits, 1);
        // Reads: the LDA in the subroutine; the opcode fetches do not count.
        d.clear();
        let id = d.add(Kind::Read, 0xC000, 0xC000, None).unwrap();
        assert!(matches!(
            d.run(&mut m, 1_000_000),
            Stop::Mem { id: i, pc: 0x1010, addr: 0xC000, write: false, .. } if i == id
        ));
        d.clear();
        d.add(Kind::Read, 0x1003, 0x1003, None).unwrap();
        assert_eq!(d.run(&mut m, 100_000), Stop::Limit);
        // Ignore counts.
        d.clear();
        let id = d.add(Kind::Exec, 0x1008, 0x1008, None).unwrap();
        d.get_mut(id).unwrap().ignore = 2;
        let x = m.cpu.x;
        d.run(&mut m, 1_000_000);
        assert_eq!(m.cpu.x, x.wrapping_add(2));
    }

    #[test]
    fn stalled_fetches_are_not_instructions() {
        // Screen on: bad lines stall the CPU; every history entry is a real instruction.
        let mut m = machine();
        m.poke(0xD011, 0x1B);
        let mut d = Debugger::new();
        d.step_into(&mut m, 20_000);
        let h: Vec<_> = d.history().collect();
        for w in h.windows(2) {
            assert_ne!(w[0].pc, w[1].pc, "at cycle {}", w[1].cycle);
        }
    }

    #[test]
    fn raster_breakpoint() {
        let mut m = machine();
        let mut d = Debugger::new();
        let id = d.add(Kind::Raster, 100, 100, None).unwrap();
        assert_eq!(d.run(&mut m, 1_000_000), Stop::Raster { id, line: 100 });
        assert_eq!(m.bus.vic.line, 100);
        assert!(m.cpu.at_instruction_boundary());
    }

    #[test]
    fn slices_and_advance_over() {
        // Running in small slices must not skip an exec breakpoint at a slice edge.
        let mut m = machine();
        let mut d = Debugger::new();
        d.add(Kind::Exec, 0x1008, 0x1008, None).unwrap();
        let mut stops = 0;
        for _ in 0..2000 {
            if d.run(&mut m, 3) != Stop::Limit {
                stops += 1;
            }
        }
        let x = m.cpu.x;
        assert!(
            stops >= 1 && stops as u8 >= x.wrapping_sub(1),
            "{stops} stops, X={x}"
        );
        // Advance 3 with step over from the STX: STX, JSR (whole call), INX.
        d.clear();
        let mut m = machine();
        d.step_into(&mut m, 1);
        assert_eq!(m.cpu.pc, 0x1002);
        d.begin_advance(3, true);
        while d.run(&mut m, 2) == Stop::Limit {}
        assert_eq!(m.cpu.pc, 0x1009);
        assert!(!d.stepping());
    }

    #[test]
    fn profile_counts_cycles() {
        let mut m = machine();
        let mut d = Debugger::new();
        d.set_profiling(true);
        d.step_into(&mut m, 1 + 6 * 10);
        // Ten loop rounds: STX abs 4, JSR 6, LDA abs 4, RTS 6, INX 2, JMP 3 cycles.
        let p = d.profile().unwrap();
        assert_eq!(p[0x1002], [10, 40]);
        assert_eq!(p[0x1013][0], 10);
        assert_eq!(d.profile_top(1)[0].0, 0x1005);
    }

    #[test]
    fn conditions() {
        let m = machine();
        let t = |s: &str| Cond::parse(s).unwrap().eval(&m);
        assert!(t("PC == $1000"));
        assert!(t("I && !D"));
        assert!(t("[$1000] == $A2 && [$1001] = 0"));
        assert!(t("(A | 1) & 1"));
        assert!(t("%101 == 5 || 0"));
        assert!(t("PC + 2 > $1001"));
        let n = |s: &str| Cond::parse(s).unwrap().value(&m);
        assert_eq!(n("100 / 8"), 12);
        assert_eq!(n("7 / 0"), 0);
        assert_eq!(n("$A3 >> 3"), 20);
        assert_eq!(n("1 << 4 + 1"), 32, "shift binds looser than +");
        assert_eq!(n("[$1000 + 16 / 16 - 1]"), 0xA2);
        assert!(t("$1000 >> 8 == $10"));
        assert!(Cond::parse("A ==").is_err());
        assert!(Cond::parse("Q == 1").is_err());
        assert!(Cond::parse("([1)").is_err());
        // Functions and loops; bytes at $1000..: A2 00 8E 20 D0 20 10 10 E8 4C 02 10.
        assert_eq!(n("abs(3 - 10) + min(4, 9) + max(4, 9)"), 7 + 4 + 9);
        assert_eq!(n("count(i, 0, 11, [$1000 + i] == $10)"), 3);
        assert_eq!(n("any(i, 0, 11, [$1000 + i] == $E8)"), 1);
        assert_eq!(n("all(i, 0, 1, [$1000 + i] > 0)"), 0);
        // Nearest byte to $30 among the non-zero ones: $20 at index 3.
        assert_eq!(
            n("best(i, 0, 11, [$1000 + i] != 0, abs([$1000 + i] - $30))"),
            3
        );
        assert_eq!(n("best(i, 0, 11, 0, i)"), -1);
        assert_eq!(n("[$1000 + best(i, 0, 11, [$1000 + i] == $4C, 0)]"), 0x4C);
        // Nested loops see both variables; I is the variable here, not the flag.
        assert_eq!(n("count(i, 0, 3, count(j, 0, 3, i + j == 3))"), 4);
        assert_eq!(n("count(I, 0, 2, I == 2)"), 1);
        assert_eq!(
            Cond::parse("any(i, 0, 2, [$34 + i]@4 > [$34 + i])")
                .unwrap()
                .past_reads(),
            [(0x34, 4), (0x35, 4), (0x36, 4)]
        );
        assert!(Cond::parse("any(i, 0, 300, 1)").is_err());
        assert!(Cond::parse("any(i, 0, [$10], 1)").is_err());
        assert!(Cond::parse("[[$10]]@2").is_err());
        assert!(Cond::parse("best(i, 0, 3, 1)").is_err());
        assert!(Cond::parse("min(1)").is_err());
        assert_eq!(n("let(t, 3, t * t + 1)"), 10);
        assert_eq!(
            n("let(t, best(i, 0, 11, [$1000 + i] == $4C, 0), t * 100 + [$1000 + t])"),
            9 * 100 + 0x4C
        );
        assert!(
            Cond::parse("let(t, [$10], [$34 + t]@2)").is_err(),
            "@ needs an address known before the run"
        );
        assert_eq!(
            Cond::parse("let(t, best(i, 0, 2, 1, i), [$34 + t]@2)")
                .unwrap()
                .past_reads(),
            [(0x34, 2), (0x35, 2), (0x36, 2)]
        );
        let v = |s: &str| Cond::parse_vice(s).unwrap().eval(&m);
        assert!(v("pc == 1000 && .A < 100 && ff == #255"));
        assert!(v("[1000] == a2 && #16 == 10"));
    }
}
