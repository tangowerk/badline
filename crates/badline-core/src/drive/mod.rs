//! Commodore 1541 / 1541-II disk drive: 6502, 2 KiB RAM, 16 KiB DOS ROM, two 6522 VIAs.
//!
//! The drive runs at exactly 1.000 MHz (16 MHz crystal / 16); the PAL C64 at
//! 17.734475 MHz / 18. [`Iec`] owns the drives and catches them up lazily: the drive
//! only sees the C64 through its IEC outputs (CIA2 port A writes) and the C64 only sees
//! the drive through `$DD00` reads, so syncing before those accesses is exact.
//!
//! Sub-cycle rule: port pins change and are sampled at the end of a cycle (φ2 falling
//! edge). The drive ticks that end inside C64 cycle `k` (fraction accumulator, see
//! [`Iec::catch_up`]) therefore run *before* the C64's CPU access of cycle `k`: they
//! don't see a C64 write of cycle `k`, and a C64 read in `k` sees their writes.
//!
//! Address decoding (VICE `drive/openbus`): A15 selects the ROM (16 KiB, mirrored at
//! $8000), A13/A14 are ignored; below that A11/A12 = 00 is RAM ($0000-$07FF), A11/A12 =
//! 11 the VIAs (A10: $1800 VIA1, $1C00 VIA2, each mirrored every 16 bytes), the rest is
//! open bus (the last value on the data bus).

pub mod disk;
pub mod via;

use crate::cpu::{Bus, Cpu, SoState};
use crate::media::Disk;
use crate::vdrive::VDrive;
pub use disk::MechConfig;
use disk::Mechanics;
use via::Via;

/// Drive CPU clock in Hz.
pub const DRIVE_CLOCK_HZ: u32 = 1_000_000;
/// Common time base: one C64 cycle (17.734475 MHz / 18) and one drive cycle (1 MHz)
/// in units of 1 / (18 * 10^6 * 17 734 475 / 25) s – both integers, so the ratio is exact.
pub const C64_CYCLE_UNITS: u64 = 18_000_000;
pub const DRIVE_CYCLE_UNITS: u64 = 17_734_475;

pub const DOS_ROM_SIZE: usize = 0x4000;

/// IEC bus lines as a bit mask of *pulled low* lines.
pub const IEC_ATN: u8 = 0x01;
pub const IEC_CLK: u8 = 0x02;
pub const IEC_DATA: u8 = 0x04;

/// DOS ROM image ($C000-$FFFF).
#[derive(Clone)]
pub struct DosRom(pub Box<[u8; DOS_ROM_SIZE]>);

impl std::fmt::Debug for DosRom {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("DosRom(16 KiB)")
    }
}

impl DosRom {
    /// A 16 KiB image (1541-II 251968-03) or the two 8 KiB halves of the original
    /// 1541 (325302-01 at $C000 + 901229-0x at $E000) concatenated.
    pub fn new(data: &[u8]) -> Result<Self, String> {
        let v: Box<[u8]> = data.into();
        v.try_into()
            .map(DosRom)
            .map_err(|_| format!("drive ROM must be {DOS_ROM_SIZE} bytes, got {}", data.len()))
    }

    /// Synthetic ROM for tests: filled with `fill`, reset vector at `reset`.
    pub fn synthetic(fill: u8, reset: u16) -> Self {
        let mut r = Box::new([fill; DOS_ROM_SIZE]);
        r[0x3FFC] = reset as u8;
        r[0x3FFD] = (reset >> 8) as u8;
        DosRom(r)
    }
}

/// Everything on the drive CPU's side of the bus.
#[derive(Clone)]
pub struct DriveBus {
    pub ram: Box<[u8; 0x800]>,
    pub rom: DosRom,
    /// VIA1 ($1800): serial bus. PB0 DATA IN, PB1 DATA OUT, PB2 CLK IN, PB3 CLK OUT,
    /// PB4 ATN acknowledge, PB5/PB6 device number jumpers, PB7 + CA1 ATN IN.
    pub via1: Via,
    /// VIA2 ($1C00): disk controller. PA GCR data, PB0/1 stepper, PB2 motor, PB3 LED,
    /// PB4 write protect, PB5/6 density, PB7 SYNC, CA1 byte ready, CA2 SO enable,
    /// CB2 read/write mode.
    pub via2: Via,
    /// Last value on the data bus (open bus reads).
    pub data: u8,
    /// Idle-loop probe bookkeeping (see [`Drive`]): while `logging`, the first write
    /// to each RAM address since the snapshot records its old value; `impure` = a timer
    /// counter was read (the loop's behaviour may depend on the time).
    logging: bool,
    impure: bool,
    /// VIA2 was accessed since the snapshot (a loop with a spinning disk must not see
    /// the disk controller).
    via2_used: bool,
    log_len: u8,
    log: [(u16, u8); LOG_SIZE],
    /// Disk, head and read electronics.
    pub mech: Mechanics,
    /// Drive cycles with the LED lit since power-on (VIA2 PB3 high) – a frontend
    /// gets the LED brightness from the difference over a frame (PWM dimming).
    pub led_cycles: u64,
    /// Lazy disk (backlog #139 a): drive cycles whose mechanics step has not run yet.
    /// The mechanics may lag while `lazy` (decided per instruction by [`Drive::tick`]);
    /// every VIA2 access catches them up first ([`DriveBus::catch_up`]).
    lag: u64,
    lazy: bool,
    /// SO input level the CPU saw at the start of the lagging stretch, the stretch's
    /// length once caught up, and the SO level changes in it (for [`Cpu::so_replay`]).
    so_level: bool,
    so_base: u64,
    so_ev: Vec<(u64, bool)>,
    /// Drive cycles whose mechanics step ran lagging (statistics only).
    pub lagged: u64,
}

/// RAM writes an idle-loop iteration may make (more: no fast-forward).
const LOG_SIZE: usize = 24;

impl DriveBus {
    #[inline]
    fn log_write(&mut self, addr: u16) {
        let n = self.log_len as usize;
        if n > LOG_SIZE || self.log[..n].iter().any(|&(a, _)| a == addr) {
            return;
        }
        if n == LOG_SIZE {
            self.log_len += 1; // overflow marker
            return;
        }
        self.log[n] = (addr, self.ram[addr as usize]);
        self.log_len += 1;
    }

    /// Start a new probe iteration.
    fn log_start(&mut self) {
        self.logging = true;
        self.impure = false;
        self.via2_used = false;
        self.log_len = 0;
    }

    /// RAM is back at the snapshot values, no timer reads, no log overflow.
    fn log_clean(&self) -> bool {
        let n = self.log_len as usize;
        !self.impure
            && n <= LOG_SIZE
            && self.log[..n]
                .iter()
                .all(|&(a, v)| self.ram[a as usize] == v)
    }
}

/// VIA registers whose value changes with time (timer counters).
#[inline]
fn timer_reg(addr: u16) -> bool {
    matches!(addr & 0x0F, 4 | 5 | 8 | 9)
}

impl DriveBus {
    /// Run the mechanics steps of the lagging stretch with the (constant) VIA2 outputs,
    /// feed VIA2's disk inputs and CA1 at the cycles they change and record the SO
    /// level changes – the same as [`Drive::update_disk`] per cycle.
    #[inline(never)]
    fn catch_up(&mut self) {
        let n = std::mem::take(&mut self.lag);
        self.lagged += n;
        let via2 = &mut self.via2;
        let (pb, read_mode, pa) = (via2.pb_out(), via2.cb2_out(), via2.pa_out());
        debug_assert!(self.mech.batch_ok(pb, read_mode));
        self.led_cycles += (pb >> 3 & 1) as u64 * n;
        let soe = via2.ca2_out();
        let wps = disk_pb(&self.mech) | 0x80;
        // The stretch's first step without a BYTE READY/SYNC change still drives the
        // inputs (they may differ after a reset or a host change).
        via2.pa_in = self.mech.byte();
        via2.pb_in = disk_pb(&self.mech);
        via2.set_ca1(!self.mech.byte_ready);
        let ev = &mut self.so_ev;
        let mut so = self.so_level;
        self.mech
            .run_read(n, pb, read_mode, pa, |k, ready, sync, byte| {
                via2.pa_in = byte;
                via2.pb_in = if sync { wps & 0x7F } else { wps };
                via2.set_ca1(!ready);
                let s = ready && soe;
                if s != so {
                    so = s;
                    ev.push((k, s));
                }
            });
        via2.pa_in = self.mech.byte();
        via2.pb_in = disk_pb(&self.mech);
        self.so_level = so;
        self.so_base = n;
    }

    /// Side-effect-free read (debugger).
    pub fn peek(&self, addr: u16) -> u8 {
        if addr & 0x8000 != 0 {
            return self.rom.0[(addr & 0x3FFF) as usize];
        }
        match addr & 0x1C00 {
            0x0000 | 0x0400 => self.ram[(addr & 0x7FF) as usize],
            0x1800 => self.via1.peek(addr as u8),
            0x1C00 => self.via2.peek(addr as u8),
            _ => self.data,
        }
    }
}

impl Bus for DriveBus {
    #[inline]
    fn read(&mut self, addr: u16) -> u8 {
        let v = if addr & 0x8000 != 0 {
            self.rom.0[(addr & 0x3FFF) as usize]
        } else {
            match addr & 0x1C00 {
                0x0000 | 0x0400 => self.ram[(addr & 0x7FF) as usize],
                0x1800 => {
                    self.impure |= timer_reg(addr);
                    self.via1.read(addr as u8)
                }
                0x1C00 => {
                    self.impure |= timer_reg(addr);
                    self.via2_used = true;
                    if self.lag != 0 {
                        self.catch_up();
                    }
                    self.via2.read(addr as u8)
                }
                _ => self.data,
            }
        };
        self.data = v;
        v
    }

    #[inline]
    fn write(&mut self, addr: u16, value: u8) {
        self.data = value;
        if addr & 0x8000 != 0 {
            return;
        }
        match addr & 0x1C00 {
            0x0000 | 0x0400 => {
                let a = addr & 0x7FF;
                if self.logging {
                    self.log_write(a);
                }
                self.ram[a as usize] = value;
            }
            0x1800 => self.via1.write(addr as u8, value),
            0x1C00 => {
                self.via2_used = true;
                if self.lag != 0 {
                    self.catch_up();
                }
                // New outputs: per cycle until the next instruction decides again.
                self.lazy = false;
                self.via2.write(addr as u8, value)
            }
            _ => {}
        }
    }
}

/// Exact idle-loop fast-forward.
///
/// At an instruction boundary reached by a backward jump the drive takes a snapshot
/// (CPU, both VIAs, open bus; RAM writes are logged from then on). When the CPU comes
/// back to the same PC and everything equals the snapshot except the two timer
/// counters per VIA – no timer counter read, no VIA event (underflow, edge, shift),
/// disk and head standing still – the iteration of `period` cycles is a pure function
/// of that state and repeats exactly while the inputs stay constant. [`Iec`] then jumps
/// over whole iterations up to the next VIA event (counters advance linearly) –
/// bit-identical to ticking. Host changes to a drive must call
/// [`Drive::invalidate_idle`].
///
/// With the disk spinning (backlog #139: the loader's waits for the C64 and for the
/// job loop) the read logic keeps changing VIA2's inputs, CA1 and SO. An iteration
/// that never touches VIA2, never reads or writes V and takes no interrupt, with the
/// CA1 interrupt disabled and CA2 not in a handshake mode, is still a pure function of
/// the rest of the state: the skip then runs only the mechanics and the SO → V
/// pipeline cycle by cycle, everything else jumps.
#[derive(Clone, Default)]
struct IdleProbe {
    active: bool,
    pc: u16,
    cpu: Cpu,
    via1: Via,
    via2: Via,
    data: u8,
    mech: (u8, u8, u8, u32, u16, u8, u8, u8, bool, bool),
    /// The disk was spinning at the snapshot: the mechanics are not compared but run
    /// on through a skip (see [`Drive::idle_skip`]).
    spin: bool,
    /// An instruction of the iteration read or wrote V (or an interrupt was taken):
    /// no skip while the disk spins, as SO sets V at times the snapshot can't see.
    v_used: bool,
    /// Drive cycle of the snapshot.
    since: u64,
    /// Verified iteration length at this instant (0 = none); consumed by `Iec::run`.
    period: u64,
    /// PC whose last comparison failed: no new snapshot there until another one.
    failed_pc: Option<u16>,
    /// Last loop head that verified: after a failed comparison there (an interrupt or
    /// a state change) it is probed again at once.
    good_pc: Option<u16>,
    /// PC of the previous instruction boundary.
    prev_pc: u16,
}

/// VIA2 port B inputs from the mechanics: PB7 SYNC, PB4 write protect (low = active).
#[inline]
fn disk_pb(m: &Mechanics) -> u8 {
    let mut pb = 0xFF;
    if m.sync {
        pb &= !0x80;
    }
    if m.wps_low() {
        pb &= !0x10;
    }
    pb
}

/// Instructions that read or write V, and interrupt sequences (op 0: BRK, IRQ, NMI,
/// reset) – they push P.
#[inline]
fn touches_v(op: u8) -> bool {
    // ADC/RRA/ARR ($6x/$7x) and SBC/ISC ($Ex/$Fx, incl. $EB) by column.
    matches!(
        op,
        0x00 | 0x08 | 0x28 | 0x40 | 0x50 | 0x70 | 0xB8 | 0x24 | 0x2C
    ) || matches!(op & 0xE3, 0x61 | 0x63 | 0xE1 | 0xE3)
}

/// Longest idle-loop iteration that is probed (drive cycles).
const MAX_PERIOD: u64 = 8192;

/// One 1541.
#[derive(Clone)]
pub struct Drive {
    pub cpu: Cpu,
    pub bus: DriveBus,
    /// Device number (8-11), wired to VIA1 PB5/PB6.
    pub device: u8,
    /// Let the mechanics lag behind the CPU where that is exact (backlog #139 a);
    /// off = the reference path with a mechanics step every cycle (equivalence tests).
    pub lazy_disk: bool,
    /// IEC line state last fed into VIA1.
    lines_in: u8,
    /// CPU SO pipeline at the start of the lagging stretch.
    so_snap: SoState,
    idle: IdleProbe,
}

impl Drive {
    pub fn new(rom: DosRom, device: u8) -> Self {
        let mut d = Drive {
            cpu: Cpu::new(),
            bus: DriveBus {
                ram: Box::new([0; 0x800]),
                rom,
                via1: Via::new(),
                via2: Via::new(),
                data: 0xFF,
                logging: false,
                impure: false,
                via2_used: false,
                log_len: 0,
                log: [(0, 0); LOG_SIZE],
                mech: Mechanics::new(),
                led_cycles: 0,
                lag: 0,
                lazy: false,
                so_level: false,
                so_base: 0,
                so_ev: Vec::new(),
                lagged: 0,
            },
            device,
            lazy_disk: true,
            lines_in: 0,
            so_snap: SoState::default(),
            idle: IdleProbe::default(),
        };
        d.update_inputs(0);
        d
    }

    /// Reset line (IEC RESET, pulled by the C64's reset).
    pub fn reset(&mut self) {
        self.invalidate_idle();
        self.cpu.reset();
        self.bus.via1.reset();
        self.bus.via2.reset();
    }

    /// IEC lines this drive pulls low, given the ATN line state (the ATN acknowledge
    /// XOR pulls DATA while ATN IN and ATNA differ).
    #[inline]
    pub fn pulls(&self, atn_low: bool) -> u8 {
        let pb = self.bus.via1.pb_out();
        let mut p = 0;
        if pb & 0x08 != 0 {
            p |= IEC_CLK;
        }
        if pb & 0x02 != 0 || atn_low != (pb & 0x10 != 0) {
            p |= IEC_DATA;
        }
        p
    }

    /// Feed the bus line state (mask of lines low) into VIA1.
    #[inline]
    fn update_inputs(&mut self, lines: u8) {
        self.lines_in = lines;
        let jumpers = ((self.device.wrapping_sub(8)) & 3) << 5;
        let mut pb = 0x1A | jumpers;
        if lines & IEC_DATA != 0 {
            pb |= 0x01;
        }
        if lines & IEC_CLK != 0 {
            pb |= 0x04;
        }
        let atn = lines & IEC_ATN != 0;
        if atn {
            pb |= 0x80;
        }
        self.bus.via1.pb_in = pb;
        self.bus.via1.set_ca1(atn);
    }

    /// Advance the disk by one drive cycle and feed VIA2 (PA = read shift register,
    /// PB7 = SYNC, PB4 = write protect, CA1 = BYTE READY) and the SO pin.
    #[inline]
    fn update_disk(&mut self) {
        let b = &mut self.bus;
        let via2 = &mut b.via2;
        let pbo = via2.pb_out();
        b.led_cycles += (pbo >> 3 & 1) as u64;
        let pa = b.mech.tick(pbo, via2.cb2_out(), via2.pa_out());
        via2.pa_in = pa;
        via2.pb_in = disk_pb(&b.mech);
        let ready = b.mech.byte_ready;
        via2.set_ca1(!ready);
        self.cpu.so = ready && via2.ca2_out();
    }

    /// Insert (or eject with `None`) a disk with the timed light-barrier sequence;
    /// returns the previous one with all writes.
    pub fn insert(&mut self, disk: Option<Disk>) -> Option<Disk> {
        self.invalidate_idle();
        self.bus.mech.insert(disk)
    }

    /// Put a disk in at once (as if inserted before power-on); returns the previous one.
    pub fn attach(&mut self, disk: Option<Disk>) -> Option<Disk> {
        self.invalidate_idle();
        self.bus.mech.attach(disk)
    }

    /// Set the mechanical parameters (RPM, inertia, wobble, noise, seed).
    pub fn set_config(&mut self, cfg: crate::drive::MechConfig) {
        self.invalidate_idle();
        self.bus.mech.set_config(cfg);
    }

    /// Drop the idle-loop probe; required after any change to the drive's state from
    /// outside (memory, registers, disk, mechanics, IEC inputs).
    pub fn invalidate_idle(&mut self) {
        self.idle.active = false;
        self.idle.period = 0;
        self.idle.failed_pc = None;
        self.idle.good_pc = None;
        self.bus.logging = false;
        // The mechanics may have changed (disk, config): per cycle until the next
        // instruction decides again.
        self.bus.lazy = false;
    }

    /// One drive cycle with the given IEC line state.
    #[inline]
    pub fn tick(&mut self, lines: u8) {
        if lines != self.lines_in {
            self.update_inputs(lines);
        }
        if self.cpu.at_instruction_boundary() {
            self.lazy_decide();
        }
        if self.bus.lazy {
            if self.bus.lag == 0 {
                self.lag_start();
            }
            self.bus.lag += 1;
        } else {
            self.update_disk();
        }
        self.cpu.irq = self.bus.via1.irq() || self.bus.via2.irq();
        self.cpu.tick(&mut self.bus);
        if self.bus.so_base != 0 {
            self.so_replay();
        }
        self.bus.via1.tick_lazy();
        self.bus.via2.tick_lazy();
        if self.cpu.at_instruction_boundary() {
            if self.bus.logging {
                self.idle.v_used |= touches_v(self.cpu.current_opcode());
            }
            let pc = self.cpu.pc;
            let back = pc < self.idle.prev_pc;
            self.idle.prev_pc = pc;
            if back {
                self.idle_probe(pc);
            }
        }
    }

    /// Whether the mechanics may lag during the instruction that starts now: the disk
    /// only reads under constant VIA2 outputs ([`Mechanics::batch_ok`]), CA1 can't
    /// interrupt, CA2/CB2 are no handshake outputs (they would change SO or the mode
    /// on their own), and V doesn't matter – SO is disabled, or the instruction (or
    /// interrupt sequence) neither reads nor writes V. Otherwise catch up and step the
    /// mechanics every cycle of this instruction.
    #[inline]
    fn lazy_decide(&mut self) {
        let b = &self.bus;
        let via2 = &b.via2;
        let ok = self.lazy_disk
            && via2.ier & via::IRQ_CA1 == 0
            && !matches!((via2.pcr >> 1) & 7, 4 | 5)
            && !matches!((via2.pcr >> 5) & 7, 4 | 5)
            && b.mech.batch_ok(via2.pb_out(), via2.cb2_out())
            && !(via2.ca2_out()
                && (self.cpu.sequence_next()
                    || (self.cpu.pc & 0x9C00 == 0x1C00 // fetching from VIA2: unknown
                        || touches_v(b.peek(self.cpu.pc)))));
        if !ok && b.lag != 0 {
            self.catch_up_disk();
        }
        self.bus.lazy = ok;
    }

    /// The first lagging cycle: remember the CPU's SO pipeline and set the SO input a
    /// mechanics step would set without a BYTE READY change.
    #[inline]
    fn lag_start(&mut self) {
        let level = self.bus.mech.byte_ready && self.bus.via2.ca2_out();
        self.cpu.so = level;
        self.so_snap = self.cpu.so_state();
        self.bus.so_level = level;
    }

    /// Redo the CPU's SO pipeline over a caught-up stretch.
    #[inline(never)]
    fn so_replay(&mut self) {
        let b = &mut self.bus;
        if !b.so_ev.is_empty() {
            self.cpu.so_replay(self.so_snap, &b.so_ev, b.so_base);
            b.so_ev.clear();
        }
        b.so_base = 0;
    }

    /// Bring the lagging mechanics up to the current cycle (outside the CPU's tick).
    #[inline]
    pub fn catch_up_disk(&mut self) {
        if self.bus.lag != 0 {
            self.bus.catch_up();
            self.so_replay();
        }
    }

    /// A backward jump landed on `pc` (instruction boundary): compare with or take the
    /// idle snapshot.
    #[inline(never)]
    fn idle_probe(&mut self, pc: u16) {
        if self.bus.lag != 0 && !self.bus.mech.steady(self.bus.via2.pb_out()) {
            // `frozen`/`spinning` below must see the speed of this cycle.
            self.catch_up_disk();
        }
        let now = self.cpu.cycles;
        self.bus.via1.sync();
        self.bus.via2.sync();
        if self.idle.active {
            if pc == self.idle.pc {
                let i = &self.idle;
                let same = if i.spin {
                    self.bus.log_clean()
                        && !self.bus.via2_used
                        && !i.v_used
                        && self.bus.mech.spinning()
                        && self.bus.data == i.data
                        && self.bus.mech.head_key() == (i.mech.0, i.mech.1, i.mech.2)
                        && self.cpu.same_state_except_so(&i.cpu)
                        && self.bus.via1.same_except_counters(&i.via1)
                        && self.bus.via2.same_except_disk(&i.via2)
                } else {
                    self.bus.log_clean()
                        && self.bus.mech.frozen()
                        && self.bus.data == i.data
                        && self.bus.mech.idle_key() == i.mech
                        && self.cpu.same_state(&i.cpu)
                        && self.bus.via1.same_except_counters(&i.via1)
                        && self.bus.via2.same_except_counters(&i.via2)
                };
                if same {
                    self.idle.period = now - self.idle.since;
                    self.idle.good_pc = Some(pc);
                    self.idle_snapshot(pc);
                } else if self.idle.good_pc == Some(pc) && self.bus.mech.probe_ok() {
                    self.idle_snapshot(pc);
                } else {
                    self.idle.active = false;
                    self.bus.logging = false;
                    self.idle.failed_pc = Some(pc);
                }
                return;
            }
            if now - self.idle.since <= MAX_PERIOD {
                return;
            }
        }
        if self.idle.failed_pc != Some(pc) && self.bus.mech.probe_ok() {
            self.idle.failed_pc = None;
            self.idle_snapshot(pc);
        }
    }

    fn idle_snapshot(&mut self, pc: u16) {
        let i = &mut self.idle;
        i.active = true;
        i.pc = pc;
        i.cpu = self.cpu;
        i.via1 = self.bus.via1;
        i.via2 = self.bus.via2;
        i.data = self.bus.data;
        i.spin = !self.bus.mech.frozen();
        i.mech = if i.spin {
            let (h, p, t) = self.bus.mech.head_key();
            (h, p, t, 0, 0, 0, 0, 0, false, false)
        } else {
            self.bus.mech.idle_key()
        };
        i.v_used = false;
        i.since = self.cpu.cycles;
        self.bus.log_start();
    }

    /// Jump over whole verified idle iterations, at most `budget` cycles and never
    /// past the next VIA event. Returns the cycles skipped.
    #[inline]
    fn idle_skip(&mut self, budget: u64) -> u64 {
        let l = std::mem::take(&mut self.idle.period);
        if l == 0 {
            return 0;
        }
        self.catch_up_disk();
        self.bus.via1.sync();
        self.bus.via2.sync();
        let quiet = self.bus.via1.quiet_ticks().min(self.bus.via2.quiet_ticks());
        let n = budget.min(quiet) / l * l;
        if n == 0 {
            return 0;
        }
        if self.idle.spin {
            self.skip_spinning(n);
        } else {
            self.cpu.cycles += n;
            if self.led() {
                self.bus.led_cycles += n;
            }
        }
        self.bus.via1.advance(n);
        self.bus.via2.advance(n);
        // The snapshot stays valid (same state), only its time moves.
        self.idle.since += n;
        self.idle.cpu.cycles += n;
        n
    }

    /// `n` cycles of a verified idle loop with the disk spinning: only the mechanics,
    /// VIA2's disk inputs (CA1 edges with their latch) and the SO → V pipeline move.
    fn skip_spinning(&mut self, n: u64) {
        let (pb, read_mode, pa) = {
            let via2 = &self.bus.via2;
            (via2.pb_out(), via2.cb2_out(), via2.pa_out())
        };
        if !self.bus.mech.batch_ok(pb, read_mode) {
            for _ in 0..n {
                self.update_disk();
                self.cpu.skip_cycle_so();
            }
            return;
        }
        let b = &mut self.bus;
        let via2 = &mut b.via2;
        b.led_cycles += (pb >> 3 & 1) as u64 * n;
        let soe = via2.ca2_out();
        let wps = disk_pb(&b.mech) | 0x80;
        let cpu = &mut self.cpu;
        let mut done = 0;
        b.mech
            .run_read(n, pb, read_mode, pa, |k, ready, sync, byte| {
                // Cycles before `k` saw the old SO level; cycle k's CPU tick the new one.
                cpu.skip_cycles_so(k - done);
                done = k;
                via2.pa_in = byte;
                via2.pb_in = if sync { wps & 0x7F } else { wps };
                via2.set_ca1(!ready);
                cpu.so = ready && soe;
            });
        cpu.skip_cycles_so(n - done);
        via2.pa_in = b.mech.byte();
        via2.pb_in = disk_pb(&b.mech);
    }

    /// Drive LED (VIA2 PB3).
    pub fn led(&self) -> bool {
        self.bus.via2.pb_out() & 0x08 != 0
    }

    /// Spindle motor (VIA2 PB2).
    pub fn motor(&self) -> bool {
        self.bus.via2.pb_out() & 0x04 != 0
    }
}

/// The serial bus with the drives attached to it, clocked lazily against the C64.
///
/// Drive cycle `j` occupies `[j, j + 1) * DRIVE_CYCLE_UNITS` on the common time base,
/// C64 cycle `k` `[k, k + 1) * C64_CYCLE_UNITS`. Port outputs change at the end of a
/// cycle; [`Iec::catch_up`] runs every drive cycle that ends by a given time.
#[derive(Clone, Default)]
pub struct Iec {
    /// Drives #8 and #9.
    pub drives: [Option<Box<Drive>>; 2],
    /// Virtual drives #8 and #9 (a slot holds either a drive or a vdrive).
    pub vdrives: [Option<Box<VDrive>>; 2],
    /// Drive cycles run so far (all drives tick in lockstep).
    ticks: u64,
    /// C64 line state of the last catch-up (idle probes need constant inputs).
    lines: u8,
    /// Drive cycles jumped over by the idle fast-forward (statistics only).
    pub idle_skipped: u64,
    /// Of those, cycles skipped with the disk spinning (statistics only).
    pub idle_skipped_spin: u64,
    /// Switch the idle fast-forward off (equivalence tests).
    pub no_idle_skip: bool,
}

impl Iec {
    pub fn has_drives(&self) -> bool {
        self.drives.iter().any(Option::is_some) || self.vdrives.iter().any(Option::is_some)
    }

    /// Attach (or with `None` remove) a virtual drive as device 8 or 9 at time `t`; a
    /// true drive in that slot is removed.
    pub fn set_vdrive(&mut self, device: u8, vdrive: Option<VDrive>, t: u64, c64: u8) {
        self.catch_up(t, c64);
        self.ticks = self.ticks.max(t / DRIVE_CYCLE_UNITS);
        let slot = (device.clamp(8, 9) - 8) as usize;
        self.drives[slot] = None;
        self.vdrives[slot] = vdrive.map(Box::new);
        for d in self.drives.iter_mut().flatten() {
            d.invalidate_idle();
        }
    }

    /// Any virtual drive with KERNAL traps enabled.
    pub fn traps(&self) -> bool {
        self.vdrives.iter().flatten().any(|v| v.traps)
    }

    /// Attach (or with `None` remove) the drive with device number 8 or 9 at time `t`
    /// (the other drives are caught up first; `c64` = lines the C64 pulls low).
    pub fn set_drive(&mut self, device: u8, drive: Option<Drive>, t: u64, c64: u8) {
        self.catch_up(t, c64);
        self.ticks = self.ticks.max(t / DRIVE_CYCLE_UNITS);
        let slot = (device.clamp(8, 9) - 8) as usize;
        self.drives[slot] = drive.map(Box::new);
        if self.drives[slot].is_some() {
            self.vdrives[slot] = None;
        }
        for d in self.drives.iter_mut().flatten() {
            d.invalidate_idle();
        }
    }

    /// Lines the drives pull low with the given ATN state (the ATN acknowledge logic is
    /// combinational, so a C64 ATN change acts at once).
    #[inline]
    pub fn pulls(&self, atn_low: bool) -> u8 {
        let p = self
            .drives
            .iter()
            .flatten()
            .fold(0, |p, d| p | d.pulls(atn_low));
        self.vdrives
            .iter()
            .flatten()
            .fold(p, |p, v| p | v.pulls(atn_low))
    }

    /// Run every drive cycle that ends by time `t` (common time base). `c64` = lines
    /// the C64 pulls low during that time.
    #[inline]
    pub fn catch_up(&mut self, t: u64, c64: u8) {
        let target = t / DRIVE_CYCLE_UNITS;
        if target <= self.ticks {
            return;
        }
        if !self.has_drives() {
            self.ticks = target;
            return;
        }
        self.run(target, c64);
    }

    #[inline(never)]
    fn run(&mut self, target: u64, c64: u8) {
        self.run_drives(target, c64);
        // Outside a run the mechanics are always caught up (host access, idle probes).
        for d in self.drives.iter_mut().flatten() {
            d.catch_up_disk();
        }
    }

    #[inline]
    fn run_drives(&mut self, target: u64, c64: u8) {
        let atn = c64 & IEC_ATN != 0;
        if c64 != self.lines {
            // The inputs changed: an iteration in flight saw the old ones.
            self.lines = c64;
            for d in self.drives.iter_mut().flatten() {
                d.invalidate_idle();
            }
        }
        if self.vdrives.iter().any(Option::is_some) {
            self.run_mixed(target, c64);
            return;
        }
        // Idle fast-forward only with one drive (two drives would see each other's
        // outputs change inside a skipped stretch).
        if let [Some(d), None] | [None, Some(d)] = &mut self.drives {
            while self.ticks < target {
                self.ticks += 1;
                let lines = c64 | d.pulls(atn);
                d.tick(lines);
                if self.no_idle_skip {
                    continue;
                }
                let n = d.idle_skip(target - self.ticks);
                self.ticks += n;
                self.idle_skipped += n;
                if d.idle.spin {
                    self.idle_skipped_spin += n;
                }
            }
            return;
        }
        while self.ticks < target {
            self.ticks += 1;
            let lines = c64 | self.pulls(atn);
            for d in self.drives.iter_mut().flatten() {
                d.tick(lines);
            }
        }
    }

    /// Drives and virtual drives together, one drive cycle at a time; stretches where
    /// only quiet virtual drives are on the bus are skipped.
    fn run_mixed(&mut self, target: u64, c64: u8) {
        let atn = c64 & IEC_ATN != 0;
        let real = self.drives.iter().any(Option::is_some);
        while self.ticks < target {
            let lines = c64 | self.pulls(atn);
            if !real && self.vdrives.iter().flatten().all(|v| v.quiet(lines)) {
                self.ticks = target;
                return;
            }
            self.ticks += 1;
            for d in self.drives.iter_mut().flatten() {
                d.tick(lines);
            }
            let now = self.ticks;
            for v in self.vdrives.iter_mut().flatten() {
                v.tick(now, lines);
            }
        }
    }

    /// Reset line (C64 reset button / power cycle of the bus).
    pub fn reset(&mut self) {
        for d in self.drives.iter_mut().flatten() {
            d.reset();
        }
        for v in self.vdrives.iter_mut().flatten() {
            v.reset();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Idle loop that never touches V while SO (enabled via CA2) keeps setting it from
    /// a spinning disk with wobble and flux noise; a VIA1 timer IRQ clears V in the
    /// stacked P every 1000 cycles (and keeps the pushed P in X). Skipping and lagging
    /// mechanics must match ticking cycle for cycle.
    #[test]
    fn spinning_skip_matches_ticking() {
        use crate::cpu::Bus;
        let mut d = Drive::new(DosRom::synthetic(0x04, 0x0300), 8);
        let prog: &[(u16, &[u8])] = &[
            (0x0300, &[0xEA, 0x4C, 0x00, 0x03]), // NOP; JMP $0300
            // PLA; TAX; AND #$BF; PHA; LDA $1804; RTI (X keeps the stacked V)
            (
                0x0404,
                &[0x68, 0xAA, 0x29, 0xBF, 0x48, 0xAD, 0x04, 0x18, 0x40],
            ),
        ];
        for &(at, code) in prog {
            for (i, &b) in code.iter().enumerate() {
                d.bus.write(at + i as u16, b);
            }
        }
        // VIA2: motor on, zone 2, read mode, SOE high; VIA1: free-running T1 IRQ.
        for (addr, v) in [
            (0x1C02, 0x6F),
            (0x1C00, 0x44),
            (0x1C0C, 0xEE),
            (0x1804, 0xE8),
            (0x1805, 0x03),
            (0x180B, 0x40),
            (0x180E, 0xC0),
        ] {
            d.bus.write(addr, v);
        }
        d.cpu.set_pc(0x0300);
        d.cpu.p &= !crate::cpu::flags::I;
        let img = crate::media::d64::build("SPIN", b"SP", &[]).unwrap();
        d.attach(Some(Disk::from_image(&img).unwrap()));
        let run = |skip: bool, lazy: bool| {
            let mut iec = Iec {
                no_idle_skip: !skip,
                ..Iec::default()
            };
            let mut d = d.clone();
            d.lazy_disk = lazy;
            iec.set_drive(8, Some(d), 0, 0);
            let mut trace = Vec::new();
            let mut v_set = 0;
            for k in 1..=40_000u64 {
                iec.catch_up(k * 37 * C64_CYCLE_UNITS, 0);
                let d = iec.drives[0].as_ref().unwrap();
                let c = &d.cpu;
                v_set += (c.p & crate::cpu::flags::V != 0) as u32;
                let regs = (0..16u8).map(|r| d.bus.via2.peek(r));
                trace.extend(
                    [c.a, c.x, c.y, c.s, c.p, d.bus.mech.byte()]
                        .into_iter()
                        .chain(regs),
                );
                trace.extend(c.cycles.to_le_bytes());
            }
            let lagged = iec.drives[0].as_ref().unwrap().bus.lagged;
            (trace, v_set, iec.idle_skipped_spin, lagged)
        };
        let (ticked, v_set, _, _) = run(false, false);
        let (lazy, _, _, lagged) = run(false, true);
        assert!(
            lagged > 1_000_000,
            "lagging mechanics hardly used: {lagged}"
        );
        assert!(ticked == lazy, "lazy mechanics changed the result");
        let (skipped, _, spin, _) = run(true, true);
        assert!(
            v_set > 1000 && v_set < 39_900,
            "V set at {v_set} of 40000 checkpoints"
        );
        assert!(spin > 500_000, "spinning skip hardly used: {spin}");
        assert!(ticked == skipped, "spinning skip changed the result");
    }

    /// Lagging mechanics with SO enabled and a main loop that clears V (CLV, so the
    /// mechanics catch up before every CLV) while a VIA1 timer IRQ pushes P – the
    /// stacked V must be the one SO set during the lagging stretch. Compared with a
    /// mechanics step every cycle at every 37th C64 cycle.
    #[test]
    fn lagging_mechanics_match_ticking() {
        use crate::cpu::Bus;
        let mut d = Drive::new(DosRom::synthetic(0x04, 0x0300), 8);
        let prog: &[(u16, &[u8])] = &[
            // CLV; 11 × NOP; JMP $0300
            (0x0300, &[0xB8, 0xEA, 0xEA, 0xEA, 0xEA, 0xEA, 0xEA]),
            (0x0307, &[0xEA, 0xEA, 0xEA, 0xEA, 0xEA, 0x4C, 0x00, 0x03]),
            // PLA; TAX; PHA; INC $0500,X; LDA $1804; RTI (counts stacked P values, mod 256)
            (
                0x0404,
                &[0x68, 0xAA, 0x48, 0xFE, 0x00, 0x05, 0xAD, 0x04, 0x18, 0x40],
            ),
        ];
        for &(at, code) in prog {
            for (i, &b) in code.iter().enumerate() {
                d.bus.write(at + i as u16, b);
            }
        }
        for (addr, v) in [
            (0x1C02, 0x6F),
            (0x1C00, 0x44),
            (0x1C0C, 0xEE),
            (0x1804, 0x1D),
            (0x1805, 0x01),
            (0x180B, 0x40),
            (0x180E, 0xC0),
        ] {
            d.bus.write(addr, v);
        }
        d.cpu.set_pc(0x0300);
        d.cpu.p &= !crate::cpu::flags::I;
        let img = crate::media::d64::build("LAG", b"LG", &[]).unwrap();
        d.attach(Some(Disk::from_image(&img).unwrap()));
        let run = |lazy: bool| {
            let mut iec = Iec::default();
            let mut d = d.clone();
            d.lazy_disk = lazy;
            iec.set_drive(8, Some(d), 0, 0);
            let mut trace = Vec::new();
            for k in 1..=20_000u64 {
                iec.catch_up(k * 37 * C64_CYCLE_UNITS, 0);
                let d = iec.drives[0].as_ref().unwrap();
                let c = &d.cpu;
                trace.extend([c.a, c.x, c.y, c.s, c.p, d.bus.mech.byte()]);
                trace.extend((0..16u8).map(|r| d.bus.via2.peek(r)));
            }
            let d = iec.drives[0].as_ref().unwrap();
            let counts: Vec<u8> = (0..256u16).map(|a| d.bus.peek(0x0500 + a)).collect();
            (trace, counts, d.bus.lagged)
        };
        let (ticked, counts, _) = run(false);
        let (lazy, lazy_counts, lagged) = run(true);
        let v = crate::cpu::flags::V as usize;
        let with_v: u32 = (0..256)
            .filter(|p| p & v != 0)
            .map(|p| counts[p] as u32)
            .sum();
        let without: u32 = (0..256)
            .filter(|p| p & v == 0)
            .map(|p| counts[p] as u32)
            .sum();
        assert!(
            with_v > 0 && without > 0,
            "stacked V {with_v} set / {without} clear"
        );
        assert!(lagged > 300_000, "lagging mechanics hardly used: {lagged}");
        assert!(counts == lazy_counts, "stacked P values differ");
        assert!(ticked == lazy, "lagging mechanics changed the result");
    }

    #[test]
    fn clock_ratio_is_exact() {
        let mut iec = Iec::default();
        iec.set_drive(
            8,
            Some(Drive::new(DosRom::synthetic(0xEA, 0xC000), 8)),
            0,
            0,
        );
        // 17 734 475 / 25 C64 cycles are exactly 18 * 10^6 / 25 drive cycles.
        iec.catch_up(709_378 * C64_CYCLE_UNITS, 0);
        assert_eq!(iec.drives[0].as_ref().unwrap().cpu.cycles, 719_998);
        iec.catch_up(709_379 * C64_CYCLE_UNITS, 0);
        assert_eq!(iec.drives[0].as_ref().unwrap().cpu.cycles, 720_000);
    }

    #[test]
    fn memory_map_and_open_bus() {
        let mut b = Drive::new(DosRom::synthetic(0x60, 0xC000), 8).bus;
        b.write(0x0123, 0x42);
        assert_eq!(b.read(0x2123), 0x42, "A13 ignored");
        b.write(0x0923, 0x17);
        assert_eq!(b.read(0x0123), 0x42, "no RAM at $0800");
        b.write(0x07FF, 0x99);
        b.read(0x07FF);
        assert_eq!(b.read(0x1000), 0x99, "open bus = last bus value");
        assert_eq!(b.read(0x8000), 0x60);
        assert_eq!(b.read(0xBFFC), 0x00);
        b.write(0x1803, 0x5A);
        assert_eq!(b.read(0x1813), 0x5A, "VIA1 mirror");
    }

    #[test]
    fn atn_acknowledge_pulls_data() {
        let mut d = Drive::new(DosRom::synthetic(0xEA, 0xC000), 8);
        d.bus.via1.write(2, 0x1A);
        assert_eq!(d.pulls(false), 0);
        assert_eq!(d.pulls(true), IEC_DATA);
        d.bus.via1.write(0, 0x10); // ATNA
        assert_eq!(d.pulls(true), 0);
        assert_eq!(d.pulls(false), IEC_DATA);
        d.bus.via1.write(0, 0x08);
        assert_eq!(d.pulls(false), IEC_CLK);
    }
}
