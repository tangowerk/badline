//! MOS 6526 CIA (old 6526 and new 6526A/8521 behaviour selectable).
//!
//! Clean-room model derived from the datasheet and the expected values of Wolfgang
//! Lorenz's public-domain test suite. Per φ2 cycle the bus first performs the CPU's
//! register access, then [`Cia::tick`] advances the chip. A register read therefore
//! sees the state after all previous ticks.
//!
//! Timer pipeline (per timer, `pipe` bit n = count input n ticks ago):
//! - a count input in tick T decrements the counter in tick T+2;
//! - in every tick whose input will decrement in the next tick, a counter of 0
//!   underflows: it is reloaded from the latch and the next decrement is swallowed;
//! - a force load (CR bit 4, or a latch-high write while stopped) written in cycle T
//!   reloads the counter in tick T+1 and swallows the decrement of tick T+2.
//! - every load (force or underflow) also loads in the following tick instead of
//!   decrementing, so a latch write in that cycle reaches the counter.

/// Chip revision.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CiaModel {
    /// 6526 as in the PAL breadbin: IRQ output one cycle after the ICR flag.
    #[default]
    Old,
    /// 6526A / 8521 (C64C): IRQ output in the same cycle as the ICR flag.
    New,
}

/// ICR bits.
pub const ICR_TA: u8 = 0x01;
pub const ICR_TB: u8 = 0x02;
pub const ICR_ALARM: u8 = 0x04;
pub const ICR_SP: u8 = 0x08;
pub const ICR_FLAG: u8 = 0x10;

const CR_START: u8 = 0x01;
const CR_PBON: u8 = 0x02;
const CR_TOGGLE: u8 = 0x04;
const CR_ONESHOT: u8 = 0x08;
const CR_LOAD: u8 = 0x10;

/// Ticks from the 8th rising CNT edge (15th TA underflow) to the SP flag.
const SP_FLAG_DELAY: u8 = 4;
/// Residual arm: cleared again 4 ticks after a rising edge (normal 6526; the "4485"
/// batch has no bounce).
const ARM_BOUNCE: u8 = 1 << 4;
/// Ticks after leaving output mode at which the arm state is latched (calibrated).
const RESID_CAPTURE: u8 = 2;
/// Ticks from re-entering output mode to the residual SP flag (calibrated).
const RESID_FLAG_DELAY: u8 = 1;

/// One 16-bit interval timer.
#[derive(Clone, Copy, Debug, Default)]
pub struct Timer {
    pub counter: u16,
    pub latch: u16,
    /// Control register (bit 4, the load strobe, is never stored).
    pub cr: u8,
    pipe: u8,
    load_next: bool,
    load_now: bool,
    swallow: bool,
    /// One-shot bit of the previous cycle: a stop at underflow uses current OR previous
    /// (Lorenz flipos: setting or clearing one-shot in the underflow cycle still stops).
    oneshot_prev: bool,
    /// PB6/PB7 toggle flip-flop.
    toggle: bool,
    /// Underflowed in the last tick (PB pulse output, cascade input).
    pub underflow: bool,
}

impl Timer {
    fn write_cr(&mut self, v: u8) {
        if v & CR_LOAD != 0 {
            self.load_next = true;
        }
        if v & CR_START != 0 && self.cr & CR_START == 0 {
            self.toggle = true;
        }
        self.cr = v & !CR_LOAD;
    }

    fn write_hi(&mut self, v: u8) {
        self.latch = (self.latch & 0x00FF) | ((v as u16) << 8);
        if self.cr & CR_START == 0 {
            self.load_next = true;
        }
    }

    /// Advance one cycle with the given count input; returns true on underflow.
    #[inline]
    fn tick(&mut self, input: bool) -> bool {
        if !input && self.pipe == 0 && !self.swallow && !self.load_now && !self.load_next {
            // Idle: nothing in flight.
            self.underflow = false;
            self.oneshot_prev = self.cr & CR_ONESHOT != 0;
            return false;
        }
        self.pipe = ((self.pipe << 1) | input as u8) & 0x07;
        if self.swallow {
            // The cycle after a load keeps loading: a latch write here still lands
            // in the counter, and no decrement happens (Lorenz cia1ta x100).
            self.counter = self.latch;
        } else if self.pipe & 0x04 != 0 {
            self.counter = self.counter.wrapping_sub(1);
        }
        self.swallow = false;
        let mut uf = false;
        if self.pipe & 0x02 != 0 && self.counter == 0 {
            uf = true;
            self.counter = self.latch;
            self.swallow = true;
            self.toggle = !self.toggle;
            if self.cr & CR_ONESHOT != 0 || self.oneshot_prev {
                self.cr &= !CR_START;
                self.pipe = 0;
            }
        }
        self.oneshot_prev = self.cr & CR_ONESHOT != 0;
        if self.load_now {
            self.counter = self.latch;
            self.swallow = true;
        }
        self.load_now = self.load_next;
        self.load_next = false;
        self.underflow = uf;
        uf
    }

    /// Steady counting: every tick only decrements (no load or start in flight).
    #[inline]
    fn counting(&self, input: bool) -> bool {
        input && self.pipe == 7 && !self.load_next && !self.load_now && !self.swallow
    }

    /// Number of upcoming ticks with a constant `input` that change nothing but the
    /// counter (decrement without underflow) – the lazy path in `Cia::clock`.
    #[inline]
    fn quiet(&self, input: bool) -> u64 {
        if self.load_next || self.load_now || self.swallow || self.underflow {
            return 0;
        }
        if !input {
            return if self.pipe == 0 { u64::MAX } else { 0 };
        }
        if self.pipe == 7 {
            self.counter.saturating_sub(1) as u64
        } else {
            0
        }
    }

    /// Level the timer drives on PB6/PB7 when CR bit 1 is set.
    fn pb_out(&self) -> bool {
        if self.cr & CR_TOGGLE != 0 {
            self.toggle
        } else {
            self.underflow
        }
    }
}

/// Time-of-day clock (BCD tenths, seconds, minutes, hours with PM in bit 7).
#[derive(Clone, Copy, Debug)]
pub struct Tod {
    /// [tenths, seconds, minutes, hours].
    pub time: [u8; 4],
    pub alarm: [u8; 4],
    /// Read latch (set by reading hours, released by reading tenths).
    latch: Option<[u8; 4]>,
    /// Stopped by a write to hours until tenths are written.
    stopped: bool,
    /// Comparator output (time == alarm) after the last change.
    alarm_eq: bool,
    /// Power-line pulse divider (0..=5, see `tod_pulse`).
    div: u8,
}

impl Default for Tod {
    fn default() -> Self {
        Tod {
            // Power-on state (VICE `powerup`): 1:00:00.0 AM (real chips mostly, the
            // hour may also come up as $11/PM), stopped until tenths are written.
            time: [0, 0, 0, 0x01],
            alarm: [0; 4],
            latch: None,
            stopped: true,
            alarm_eq: false,
            div: 0,
        }
    }
}

/// Next value of a seconds/minutes register: the digits are binary counters with
/// carry by value comparison (VICE `fix-sec`/`fix-min`): the low digit (4 bits)
/// carries only from 9, the high digit (3 bits) wraps on its own, and the register
/// carries out only from exactly $59. Returns (value, carry).
fn sexagesimal_inc(v: u8) -> (u8, bool) {
    if v == 0x59 {
        return (0, true);
    }
    let lo = v & 0x0F;
    if lo == 9 {
        ((((v >> 4) + 1) & 0x07) << 4, false)
    } else {
        ((v & 0x70) | ((lo + 1) & 0x0F), false)
    }
}

impl Tod {
    fn advance(&mut self) {
        let t = &mut self.time;
        if t[0] != 9 {
            t[0] = (t[0] + 1) & 0x0F;
            return;
        }
        t[0] = 0;
        let (sec, c) = sexagesimal_inc(t[1]);
        t[1] = sec;
        if !c {
            return;
        }
        let (min, c) = sexagesimal_inc(t[2]);
        t[2] = min;
        if !c {
            return;
        }
        // Hours (`fix-hour`, `hour-test`): 11 -> 12 flips AM/PM, 12 -> 1; the low
        // digit carries into the 1-bit high digit only from 09.
        let pm = t[3] & 0x80;
        let h = t[3] & 0x1F;
        t[3] = match h {
            0x11 => 0x12 | (pm ^ 0x80),
            0x12 => 0x01 | pm,
            0x09 => 0x10 | pm,
            _ => (h & 0x10) | ((h + 1) & 0x0F) | pm,
        };
    }
}

/// Serial shift register (output mode only; nothing drives CNT/SP externally).
///
/// Output mode, fitted to the real-HW models embedded in VICE `cia-sdr-icr` and the
/// `cia-sdr-init/load/delay` dumps: an SDR write while idle loads the shift register
/// at once (CNT falls, first half-bit); every TA underflow after the write cycle
/// toggles CNT; the 15th one is the 8th rising edge and raises the SP flag 4 ticks
/// later. A byte waiting in SDR starts at the 16th underflow (next falling edge).
#[derive(Clone, Copy, Debug, Default)]
struct Serial {
    sdr: u8,
    shift: u8,
    busy: bool,
    /// Counted underflows (CNT edges) of the current byte.
    edges: u8,
    pending: bool,
    /// Underflows in this tick do not count (the SDR write that started the byte).
    started_now: bool,
    /// SP flag delay line (bit 0 = raise this tick).
    flag_pipe: u8,
    /// Residual-arm model (`cia-sdr-icr` check2): set/clear delay lines (bit 0 = due).
    arm_set: u8,
    arm_clr: u8,
    armed: bool,
    /// Something is in flight (busy or a delay line non-empty): tick needed.
    active: bool,
    /// Ticks until `armed` is latched into `resid` after leaving output mode.
    capture_in: u8,
    /// Captured arm state: the next start of output mode raises the SP flag.
    resid: bool,
}

#[derive(Clone, Debug)]
pub struct Cia {
    pub model: CiaModel,
    pub pra: u8,
    pub prb: u8,
    pub ddra: u8,
    pub ddrb: u8,
    pub ta: Timer,
    pub tb: Timer,
    pub tod: Tod,
    /// Interrupt flags (bits 0-4).
    pub icr: u8,
    /// Interrupt mask.
    pub imr: u8,
    /// IRQ output, `true` = asserted (pin low).
    pub irq: bool,
    /// IRQ assertion due in the next tick.
    irq_next: bool,
    /// ICR bit 7 as read. Mostly follows the pin, but an ICR read releases the pin
    /// at once while bit 7 is only cleared a cycle later, and the new CIA sets it
    /// before the pin when a flag is raised in a read cycle.
    ir: bool,
    /// Delayed read-clear: what a read in this / the previous cycle clears in the
    /// tick after the next cycle's access (bit 7 = `ir`). New CIA: flags and bit 7
    /// (dd0dtest 18: both back-to-back reads of `inc $dd0d,x` return $81); old CIA:
    /// bit 7 only, flags clear at once (dd0dtest 0D/19: the second read sees $80).
    clr_read: u8,
    clr_due: u8,
    /// Old CIA: an ICR read in the cycle the pin would go low cancels the pin, but
    /// bit 7 is still set in that tick (dd0dtest 0C: the second read of
    /// `inc $dd0d,x` returns $81 without an NMI).
    ir_next: bool,
    imr_trigger: bool,
    /// ICR was read in this cycle (old 6526 timer B flag loss, see `tick`).
    icr_read: bool,
    /// IMR written in clear mode (bit 7 = 0) in this cycle: on the old CIA, flags
    /// raised in this tick set no IRQ, even if their mask bit stays set (dd0dtest
    /// 11: `inc $dd0d,x` writes $00 in the underflow cycle – no NMI, no bit 7; a
    /// set-mode $81 write there does trigger, cia-icr-test2-oneshot).
    imr_clear_write: bool,
    /// Any of the ICR pipeline fields above is set: `tick` has work beyond the
    /// timers (keeps the common idle tick to one check).
    pend: bool,
    /// CNT pin level (pulled high; driven by the shift register in output mode).
    pub cnt: bool,
    serial: Serial,
    /// Lazy ticking (`clock`): ticks applied so far (cycle index of the next tick),
    /// and the cycle of the next tick that must really run – the ticks before it only
    /// decrement counting timers and are applied in one step by `sync`.
    time: u64,
    quiet_end: u64,
}

impl Cia {
    pub fn new(model: CiaModel) -> Self {
        Cia {
            model,
            pra: 0,
            prb: 0,
            ddra: 0,
            ddrb: 0,
            ta: Timer {
                latch: 0xFFFF,
                counter: 0xFFFF,
                ..Timer::default()
            },
            tb: Timer {
                latch: 0xFFFF,
                counter: 0xFFFF,
                ..Timer::default()
            },
            tod: Tod::default(),
            icr: 0,
            imr: 0,
            irq: false,
            irq_next: false,
            ir: false,
            clr_read: 0,
            clr_due: 0,
            ir_next: false,
            imr_trigger: false,
            icr_read: false,
            imr_clear_write: false,
            pend: false,
            cnt: true,
            serial: Serial::default(),
            time: 0,
            quiet_end: 0,
        }
    }

    /// Timer A input this tick (φ2 counting; CNT mode counts nothing – no CNT source).
    #[inline]
    fn ta_input(&self) -> bool {
        self.ta.cr & CR_START != 0 && self.ta.cr & 0x20 == 0
    }

    /// Timer B input while no timer A underflow is in sight (quiet ticks only).
    #[inline]
    fn tb_input_quiet(&self) -> bool {
        self.tb.cr & CR_START != 0 && self.tb.cr & 0x60 == 0
    }

    /// Lazy φ2 tick for cycle `now`: runs `tick` only when something can happen, else
    /// leaves the cycle to `sync`. Bit-identical to calling `tick` every cycle as long
    /// as every access goes through `sync` first (`C64Bus`) and every state change
    /// from outside invalidates the quiet window (`read`, `write`, `flag`, TOD).
    #[inline]
    pub fn clock(&mut self, now: u64) {
        if now < self.quiet_end {
            return;
        }
        self.clock_slow(now);
    }

    #[inline(never)]
    fn clock_slow(&mut self, now: u64) {
        self.sync(now);
        self.tick();
        self.time = now + 1;
        self.quiet_end = self.time.saturating_add(self.quiet_ticks());
    }

    /// Upcoming ticks that only decrement counting timers.
    fn quiet_ticks(&self) -> u64 {
        if self.pend || self.serial.active || self.imr_trigger {
            return 0;
        }
        self.ta
            .quiet(self.ta_input())
            .min(self.tb.quiet(self.tb_input_quiet()))
    }

    /// Apply the quiet ticks before cycle `now` (call before any register access).
    #[inline]
    pub fn sync(&mut self, now: u64) {
        if now <= self.time {
            return;
        }
        let d = now - self.time;
        self.time = now;
        if self.ta.counting(self.ta_input()) {
            self.ta.counter = self.ta.counter.wrapping_sub(d as u16);
        }
        if self.tb.counting(self.tb_input_quiet()) {
            self.tb.counter = self.tb.counter.wrapping_sub(d as u16);
        }
    }

    /// `peek` at cycle `now` without applying pending quiet ticks.
    pub fn peek_at(&self, reg: u8, now: u64) -> u8 {
        let d = now.saturating_sub(self.time) as u16;
        let at = |t: &Timer, input: bool| {
            if d != 0 && t.counting(input) {
                t.counter.wrapping_sub(d)
            } else {
                t.counter
            }
        };
        match reg & 0x0F {
            0x4 => at(&self.ta, self.ta_input()) as u8,
            0x5 => (at(&self.ta, self.ta_input()) >> 8) as u8,
            0x6 => at(&self.tb, self.tb_input_quiet()) as u8,
            0x7 => (at(&self.tb, self.tb_input_quiet()) >> 8) as u8,
            _ => self.peek(reg),
        }
    }

    /// Levels the chip drives on port A (input bits float high).
    pub fn pa_out(&self) -> u8 {
        self.pra | !self.ddra
    }

    /// Levels the chip drives on port B, including the PB6/PB7 timer outputs.
    pub fn pb_out(&self) -> u8 {
        let mut v = self.prb | !self.ddrb;
        if self.ta.cr & CR_PBON != 0 {
            v = (v & !0x40) | ((self.ta.pb_out() as u8) << 6);
        }
        if self.tb.cr & CR_PBON != 0 {
            v = (v & !0x80) | ((self.tb.pb_out() as u8) << 7);
        }
        v
    }

    fn raise(&mut self, flags: u8) {
        self.raise_late(flags, false);
    }

    /// `late`: delay the IRQ output by one tick on the new CIA as well.
    fn raise_late(&mut self, flags: u8, late: bool) {
        self.icr |= flags;
        // Only the newly raised flags trigger (an IMR write passes 0 and re-checks
        // all): flags seen by a read stay in the ICR for one more cycle.
        let hit = if flags == 0 { self.icr } else { flags };
        if hit & self.imr != 0 && !self.irq {
            if self.model == CiaModel::Old {
                self.irq_next = true;
                self.pend = true;
            } else if late {
                self.irq_next = true;
                self.pend = true;
                self.ir = true;
            } else {
                self.irq = true;
                self.ir = true;
            }
        }
    }

    /// Negative edge on the FLAG pin.
    pub fn flag(&mut self) {
        self.quiet_end = 0;
        self.raise(ICR_FLAG);
    }

    /// One power-line pulse on the TOD pin (50 Hz on PAL machines).
    pub fn tod_pulse(&mut self) {
        if self.tod.stopped {
            return;
        }
        // An alarm may raise a flag (timers untouched, so pending quiet ticks stay valid).
        self.quiet_end = 0;
        // Ring counter 0..=5, compared with the 50/60 Hz limit only when it ticks:
        // switching to 50 Hz at 5 misses the match and wraps (VICE `hzsync6`).
        let last = if self.ta.cr & 0x80 != 0 { 4 } else { 5 };
        if self.tod.div == last {
            self.tod.div = 0;
            self.tod.advance();
            self.check_alarm();
        } else {
            self.tod.div = if self.tod.div >= 5 {
                0
            } else {
                self.tod.div + 1
            };
        }
    }

    /// The alarm flag is raised when the comparator output *becomes* true: rewriting
    /// a time that already equals the alarm does nothing (VICE `4tod`/`5tod`: no
    /// alarm on the 2nd run, the clock was left stopped at the alarm time).
    fn check_alarm(&mut self) {
        let eq = self.tod.time == self.tod.alarm;
        if eq && !self.tod.alarm_eq {
            self.raise(ICR_ALARM);
        }
        self.tod.alarm_eq = eq;
    }

    /// Advance one φ2 cycle.
    pub fn tick(&mut self) {
        if self.pend {
            self.icr_pipeline();
        }

        let ta_in = self.ta.cr & CR_START != 0 && self.ta.cr & 0x20 == 0;
        let ta_uf = self.ta.tick(ta_in);

        let tb_in = self.tb.cr & CR_START != 0
            && match (self.tb.cr >> 5) & 3 {
                0 => true,
                1 => false, // CNT edges: nothing drives CNT externally
                2 => ta_uf,
                _ => ta_uf && self.cnt,
            };
        let tb_uf = self.tb.tick(tb_in);

        let mut flags = 0;
        if ta_uf {
            flags |= ICR_TA;
        }
        if self.serial_tick(ta_uf) {
            flags |= ICR_SP;
        }
        if tb_uf {
            if self.icr_read && self.model == CiaModel::Old {
                // Old 6526: an ICR read in the cycle timer B underflows loses the TB
                // flag, but the interrupt itself still fires (ciavarious cia3/3a/4/8
                // old-CIA references vs interrupts/cia-int, whose handler fires there).
                if self.imr & ICR_TB != 0 && !self.irq {
                    self.irq_next = true;
                    self.pend = true;
                }
            } else {
                flags |= ICR_TB;
            }
        }
        // New 6526A: a flag raised in the cycle of an ICR read (the read returned 0)
        // sets ICR bit 7 at once but drives the IRQ pin one tick late, so a read in
        // the next cycle sees $8x and the pin never goes low (interrupts/cia-int-*-new
        // tests 4/5: CPU polls in the cycle after the read; dd0dtest 17: the
        // `inc $dd0d,x` dummy read).
        if flags != 0 {
            if self.imr_clear_write && self.model == CiaModel::Old {
                self.icr |= flags;
            } else {
                self.raise_late(flags, self.icr_read);
            }
        }
        if self.imr_trigger {
            self.imr_trigger = false;
            self.raise(0);
        }
        if self.pend {
            // End of the cycle: the access flags expire.
            self.icr_read = false;
            self.imr_clear_write = false;
            self.pend = self.irq_next || self.ir_next || self.clr_due | self.clr_read != 0;
        }
    }

    /// Start of a tick with ICR work pending: delayed read-clear, delayed bit 7 and
    /// IRQ assertion.
    #[inline(never)]
    fn icr_pipeline(&mut self) {
        if self.clr_due != 0 {
            let c = self.clr_due;
            self.icr &= !c & 0x1F;
            if c & 0x80 != 0 && !self.irq && !self.irq_next {
                self.ir = false;
            }
        }
        self.clr_due = self.clr_read;
        self.clr_read = 0;
        if self.ir_next {
            self.ir_next = false;
            self.ir = true;
        }
        if self.irq_next {
            self.irq_next = false;
            self.irq = true;
            self.ir = true;
        }
    }

    /// One tick of the shift register; true when the SP flag is raised.
    #[inline]
    fn serial_tick(&mut self, ta_uf: bool) -> bool {
        if !(self.serial.active || ta_uf && self.ta.cr & 0x40 != 0) {
            return false;
        }
        self.serial_tick_slow(ta_uf)
    }

    #[inline(never)]
    fn serial_tick_slow(&mut self, ta_uf: bool) -> bool {
        let output = self.ta.cr & 0x40 != 0;
        let latch_zero = self.ta.latch == 0;
        let s = &mut self.serial;
        if ta_uf && output && !s.started_now {
            if latch_zero {
                // CNT toggling every cycle never shifts (cia-sdr-icr-*-0: no SP flag),
                // but the residual arm stays set.
                s.armed = true;
            } else if s.busy {
                s.edges += 1;
                if s.edges & 1 == 1 {
                    // Rising CNT edge: a bit is out.
                    self.cnt = true;
                    s.shift <<= 1;
                    if s.edges == 15 {
                        s.flag_pipe |= 1 << SP_FLAG_DELAY;
                        s.arm_set |= 1 << 5;
                        s.busy = false;
                    } else {
                        s.arm_set |= (1 << 3) | (1 << 5);
                    }
                    s.arm_clr |= ARM_BOUNCE;
                } else {
                    self.cnt = false;
                    s.arm_clr |= 1 << 6;
                }
            } else {
                if s.pending && s.edges == 15 {
                    // Next byte starts with this falling edge.
                    s.pending = false;
                    s.shift = s.sdr;
                    s.busy = true;
                    s.edges = 0;
                    self.cnt = false;
                }
                s.arm_clr |= 1 << 6;
            }
        }
        s.started_now = false;
        // Clear before set: a set due in the same tick wins.
        if s.arm_clr & 1 != 0 {
            s.armed = false;
        }
        if s.arm_set & 1 != 0 {
            s.armed = true;
        }
        s.arm_clr >>= 1;
        s.arm_set >>= 1;
        if s.capture_in != 0 {
            // Leaving output mode latches the arm state (a few ticks later).
            s.capture_in -= 1;
            if s.capture_in == 0 {
                s.resid = s.armed;
                s.armed = false;
                s.arm_set = 0;
                s.arm_clr = 0;
            }
        }
        let fire = s.flag_pipe & 1 != 0;
        s.flag_pipe >>= 1;
        s.active = s.busy || s.flag_pipe | s.arm_set | s.arm_clr | s.capture_in != 0;
        fire
    }

    /// Side-effect-free register view. Ports read back the chip's own output levels;
    /// the bus combines them with external drivers (see `C64Bus`).
    pub fn peek(&self, reg: u8) -> u8 {
        match reg & 0x0F {
            0x0 => self.pa_out(),
            0x1 => self.pb_out(),
            0x2 => self.ddra,
            0x3 => self.ddrb,
            0x4 => self.ta.counter as u8,
            0x5 => (self.ta.counter >> 8) as u8,
            0x6 => self.tb.counter as u8,
            0x7 => (self.tb.counter >> 8) as u8,
            r @ 0x8..=0xB => self.tod.latch.unwrap_or(self.tod.time)[(r - 8) as usize],
            0xC => self.serial.sdr,
            0xD => self.icr | if self.ir { 0x80 } else { 0 },
            0xE => self.ta.cr,
            _ => self.tb.cr,
        }
    }

    /// CPU read with side effects (ICR clear, TOD latch).
    pub fn read(&mut self, reg: u8) -> u8 {
        self.quiet_end = 0;
        let v = self.peek(reg);
        match reg & 0x0F {
            0x8 => self.tod.latch = None,
            // Further hour reads neither relatch nor release (VICE `read-latch`).
            0xB => {
                if self.tod.latch.is_none() {
                    self.tod.latch = Some(self.tod.time);
                }
            }
            0xD => {
                self.irq = false;
                self.icr_read = true;
                self.pend = true;
                match self.model {
                    // New CIA: flags and bit 7 are cleared a cycle late.
                    CiaModel::New => self.clr_read |= v,
                    // Old CIA: flags at once, bit 7 a cycle late; a pin due in this
                    // tick is cancelled but bit 7 still comes up (dd0dtest 0C/0D).
                    CiaModel::Old => {
                        self.icr = 0;
                        self.ir_next = self.irq_next;
                        self.clr_read = 0x80;
                    }
                }
                self.irq_next = false;
            }
            _ => {}
        }
        v
    }

    pub fn write(&mut self, reg: u8, v: u8) {
        self.quiet_end = 0;
        match reg & 0x0F {
            0x0 => self.pra = v,
            0x1 => self.prb = v,
            0x2 => self.ddra = v,
            0x3 => self.ddrb = v,
            0x4 => self.ta.latch = (self.ta.latch & 0xFF00) | v as u16,
            0x5 => self.ta.write_hi(v),
            0x6 => self.tb.latch = (self.tb.latch & 0xFF00) | v as u16,
            0x7 => self.tb.write_hi(v),
            r @ 0x8..=0xB => {
                let i = (r - 8) as usize;
                let mut v = match i {
                    0 => v & 0x0F,
                    1 | 2 => v & 0x7F,
                    _ => v & 0x9F,
                };
                if self.tb.cr & 0x80 != 0 {
                    self.tod.alarm[i] = v;
                } else {
                    match i {
                        0 => {
                            // Restart: the divider starts over (VICE `hzsync0/3/5`).
                            if self.tod.stopped {
                                self.tod.div = 0;
                            }
                            self.tod.stopped = false;
                        }
                        // Writing hour 12 flips AM/PM (VICE `hour-test`).
                        3 => {
                            self.tod.stopped = true;
                            if v & 0x1F == 0x12 {
                                v ^= 0x80;
                            }
                        }
                        _ => {}
                    }
                    self.tod.time[i] = v;
                }
                self.check_alarm();
            }
            0xC => {
                let s = &mut self.serial;
                s.sdr = v;
                if self.ta.cr & 0x40 != 0 {
                    if s.busy || s.pending {
                        s.pending = true;
                    } else {
                        // Idle: load at once, CNT falls (first half-bit).
                        s.shift = v;
                        s.busy = true;
                        s.edges = 0;
                        s.started_now = true;
                        s.active = true;
                        self.cnt = false;
                    }
                }
            }
            0xD => {
                self.imr_clear_write = v & 0x80 == 0;
                self.pend = true;
                if v & 0x80 != 0 {
                    self.imr |= v & 0x1F;
                } else {
                    self.imr &= !v & 0x1F;
                }
                // A pending flag that becomes unmasked acts like a flag raised in
                // this cycle's tick (Lorenz imr).
                self.imr_trigger = self.icr & self.imr != 0;
            }
            0xE => {
                if (v ^ self.ta.cr) & 0x40 != 0 {
                    // Serial direction change aborts a transfer.
                    let s = &mut self.serial;
                    s.busy = false;
                    s.pending = false;
                    s.edges = 0;
                    self.cnt = true;
                    if v & 0x40 == 0 {
                        s.capture_in = RESID_CAPTURE;
                        s.active = true;
                    } else if s.resid {
                        s.resid = false;
                        s.flag_pipe |= 1 << RESID_FLAG_DELAY;
                        s.active = true;
                    }
                }
                self.ta.write_cr(v);
            }
            _ => self.tb.write_cr(v),
        }
    }
}

crate::unit_enum!(CiaModel { Old, New });

crate::fields!(Timer {
    counter,
    latch,
    cr,
    pipe,
    load_next,
    load_now,
    swallow,
    oneshot_prev,
    toggle,
    underflow,
});

crate::fields!(Tod {
    time,
    alarm,
    latch,
    stopped,
    alarm_eq,
    div
});

crate::fields!(Serial {
    sdr,
    shift,
    busy,
    edges,
    pending,
    started_now,
    flag_pipe,
    arm_set,
    arm_clr,
    armed,
    active,
    capture_in,
    resid,
});

crate::fields!(Cia {
    model,
    pra,
    prb,
    ddra,
    ddrb,
    ta,
    tb,
    tod,
    icr,
    imr,
    irq,
    irq_next,
    ir,
    clr_read,
    clr_due,
    ir_next,
    imr_trigger,
    icr_read,
    imr_clear_write,
    pend,
    cnt,
    serial,
    time,
    quiet_end,
});

#[cfg(test)]
mod tests {
    use super::*;

    fn cia() -> Cia {
        Cia::new(CiaModel::Old)
    }

    /// Write in "cycle T" then tick T.
    fn write_tick(c: &mut Cia, reg: u8, v: u8) {
        c.write(reg, v);
        c.tick();
    }

    /// Lazy `clock` + `sync` behaves exactly like `tick` every cycle: random timer,
    /// control, ICR/IMR, SDR and TOD accesses and FLAG edges (seeded; FLAG edges
    /// also after long quiet stretches – VICE bug #2267 lost the first FLAG
    /// interrupt after 5000 quiet cycles in its lazy CIA), all registers and the IRQ
    /// pin compared after every cycle.
    #[test]
    fn lazy_clock_matches_tick_every_cycle() {
        for model in [CiaModel::Old, CiaModel::New] {
            let mut seed = 0x2545_F491_4F6C_DD1Du64;
            let mut rnd = move || {
                seed ^= seed << 13;
                seed ^= seed >> 7;
                seed ^= seed << 17;
                seed
            };
            let mut a = Cia::new(model);
            let mut b = Cia::new(model);
            let mut skipped = 0;
            for t in 0..400_000u64 {
                let r = rnd();
                if r % 97 == 0 {
                    let reg = [4, 5, 6, 7, 0xC, 0xD, 0xE, 0xF, 0x8, 0xB][(r >> 8) as usize % 10];
                    let v = match reg {
                        // Short timers so that underflows, cascades and reloads happen.
                        5 | 7 => (r >> 16) as u8 & 0x03,
                        // Mostly φ2 counting, sometimes one-shot/cascade/serial out.
                        0xE => (r >> 16) as u8 & 0x5B,
                        0xF => (r >> 16) as u8 & 0x7B,
                        _ => (r >> 16) as u8,
                    };
                    b.sync(t);
                    if (r >> 24) & 3 == 0 {
                        assert_eq!(a.read(reg), b.read(reg), "read {reg:X} at {t}");
                    } else {
                        a.write(reg, v);
                        b.write(reg, v);
                    }
                }
                a.tick();
                skipped += (t < b.quiet_end) as u32;
                b.clock(t);
                if r % 20_000 == 1 {
                    a.tod_pulse();
                    b.tod_pulse();
                }
                // FLAG edges between cycles, as `C64Bus` delivers them.
                if r % 7_919 == 5 || r % 104_729 == 7 {
                    a.flag();
                    b.flag();
                }
                for reg in 0..16 {
                    assert_eq!(a.peek(reg), b.peek_at(reg, t + 1), "reg {reg:X} at {t}");
                }
                assert_eq!(a.irq, b.irq, "irq at {t}");
                assert_eq!(a.pb_out(), b.pb_out(), "pb at {t}");
            }
            // Quiet windows were actually used.
            assert!(skipped > 100_000, "{skipped}");
        }
    }

    #[test]
    fn continuous_period_is_latch_plus_one() {
        let mut c = cia();
        c.write(4, 9);
        c.write(5, 0);
        write_tick(&mut c, 0xE, 0x11);
        let mut ufs = vec![];
        for t in 1..100 {
            c.tick();
            if c.ta.underflow {
                ufs.push(t);
            }
        }
        let periods: Vec<_> = ufs.windows(2).map(|w| w[1] - w[0]).collect();
        assert!(periods.iter().all(|&p| p == 10), "{ufs:?}");
    }

    #[test]
    fn start_decrements_two_ticks_later() {
        let mut c = cia();
        c.write(4, 30);
        write_tick(&mut c, 5, 0); // stopped: loads counter at T+1
        c.tick();
        assert_eq!(c.ta.counter, 30);
        write_tick(&mut c, 0xE, 0x01); // T
        c.tick(); // T+1
        assert_eq!(c.ta.counter, 30);
        c.tick(); // T+2
        assert_eq!(c.ta.counter, 29);
        c.tick(); // T+3
        // A read in cycle T+4 sees 28 = i4 - 2 (Lorenz cia1ta x001).
        assert_eq!(c.read(4), 28);
    }

    #[test]
    fn one_shot_stops_and_flags() {
        let mut c = cia();
        c.write(4, 3);
        c.write(5, 0);
        c.tick();
        c.tick();
        c.write(0xD, 0x81);
        write_tick(&mut c, 0xE, 0x09);
        for _ in 0..10 {
            c.tick();
        }
        assert_eq!(c.ta.cr & 1, 0);
        assert_eq!(c.ta.counter, 3);
        assert_eq!(c.read(0xD), 0x81);
        assert!(!c.irq);
        c.tick();
        c.tick();
        assert_eq!(c.read(0xD), 0x00);
    }

    #[test]
    fn new_cia_irq_same_cycle() {
        for (model, delay) in [(CiaModel::Old, 1), (CiaModel::New, 0)] {
            let mut c = Cia::new(model);
            c.write(4, 2);
            c.write(5, 0);
            c.tick();
            c.tick();
            c.write(0xD, 0x81);
            write_tick(&mut c, 0xE, 0x09);
            let mut flag_at = None;
            let mut irq_at = None;
            for t in 1..10 {
                c.tick();
                if flag_at.is_none() && c.icr & 1 != 0 {
                    flag_at = Some(t);
                }
                if irq_at.is_none() && c.irq {
                    irq_at = Some(t);
                }
            }
            assert_eq!(irq_at.unwrap() - flag_at.unwrap(), delay, "{model:?}");
        }
    }

    #[test]
    fn cascade_counts_ta_underflows() {
        let mut c = cia();
        c.write(4, 1);
        c.write(5, 0);
        c.write(6, 2);
        c.write(7, 0);
        c.tick();
        c.tick();
        c.write(0xF, 0x51); // TB: load, count TA underflows, start
        write_tick(&mut c, 0xE, 0x11);
        let mut ta = 0;
        let mut tb = 0;
        for _ in 0..200 {
            c.tick();
            ta += c.ta.underflow as u32;
            tb += c.tb.underflow as u32;
        }
        // TB with latch 2 underflows every 3 TA underflows.
        assert!((ta / 3).abs_diff(tb) <= 1, "ta={ta} tb={tb}");
    }

    #[test]
    fn tod_counts_and_latches() {
        let mut c = cia();
        c.write(0xE, 0x80); // 50 Hz
        c.write(0xB, 0x11 | 0x80);
        c.write(0xA, 0x59);
        c.write(0x9, 0x59);
        c.write(0x8, 0x09);
        for _ in 0..5 {
            c.tod_pulse();
        }
        assert_eq!(c.tod.time, [0, 0, 0, 0x12]); // 11:59:59.9 PM -> 12:00:00.0 AM
        assert_eq!(c.read(0xB), 0x12);
        for _ in 0..5 {
            c.tod_pulse();
        }
        assert_eq!(c.read(0x9), 0x00, "latched");
        assert_eq!(c.read(0x8), 0x00, "latched tenths, releases");
        assert_eq!(c.read(0x8), 0x01);
    }

    #[test]
    fn tod_alarm() {
        let mut c = cia();
        c.write(0xD, 0x84);
        c.write(0xF, 0x80);
        c.write(0xB, 0x01);
        c.write(0xA, 0);
        c.write(0x9, 0);
        c.write(0x8, 2);
        c.write(0xF, 0x00);
        c.write(0xB, 0x01);
        c.write(0xA, 0);
        c.write(0x9, 0);
        c.write(0x8, 0);
        for _ in 0..12 {
            c.tod_pulse();
        }
        c.tick();
        assert_eq!(c.read(0xD), 0x84);
    }

    #[test]
    fn sdr_output_flag_four_ticks_after_eighth_rising_edge() {
        let mut c = cia();
        c.write(0x4, 9);
        c.write(0x5, 0);
        write_tick(&mut c, 0xE, 0x51); // start, force load, SP output
        write_tick(&mut c, 0xC, 0x55); // idle: loads at once, CNT falls
        assert!(!c.cnt);
        let mut ufs = 0;
        let mut uf15 = None;
        for t in 0..400u32 {
            c.tick();
            if c.ta.underflow {
                ufs += 1;
                if ufs == 15 {
                    uf15 = Some(t);
                    assert!(c.cnt, "15th underflow is the 8th rising edge");
                }
            }
            if c.icr & ICR_SP != 0 {
                assert_eq!(Some(t - 4), uf15);
                return;
            }
        }
        panic!("no SP flag");
    }

    /// State one cycle before the tick that raises the TA flag (TA one-shot,
    /// masked).
    fn before_ta_flag(model: CiaModel) -> Cia {
        let mut c = Cia::new(model);
        c.write(0x4, 5);
        c.write(0x5, 0);
        c.write(0xD, 0x81);
        write_tick(&mut c, 0xE, 0x19);
        loop {
            let mut d = c.clone();
            d.tick();
            if d.icr & ICR_TA != 0 {
                return c;
            }
            c.tick();
        }
    }

    /// One cycle: optional CPU access, then the tick. Returns the read value.
    fn cycle(c: &mut Cia, read: bool) -> u8 {
        let v = if read { c.read(0xD) } else { 0 };
        c.tick();
        v
    }

    #[test]
    fn icr_read_around_the_flag_new_cia() {
        // Read in the flag cycle: returns 0, bit 7 at once, pin one tick late; a
        // read in the next cycle sees $81 and the pin never goes low.
        let mut c = before_ta_flag(CiaModel::New);
        assert_eq!(cycle(&mut c, true), 0x00);
        assert!(!c.irq);
        assert_eq!(cycle(&mut c, true), 0x81);
        assert!(!c.irq);
        assert_eq!(cycle(&mut c, true), 0x81);
        assert_eq!(cycle(&mut c, true), 0x00);
        // Flag a cycle earlier: two back-to-back reads both see $81 (late clear).
        let mut c = before_ta_flag(CiaModel::New);
        cycle(&mut c, false);
        assert!(c.irq);
        assert_eq!(cycle(&mut c, true), 0x81);
        assert_eq!(cycle(&mut c, true), 0x81);
        assert_eq!(cycle(&mut c, true), 0x00);
    }

    #[test]
    fn icr_read_around_the_flag_old_cia() {
        // Read in the pin cycle: returns $01, no pin, but bit 7 shows for one cycle.
        let mut c = before_ta_flag(CiaModel::Old);
        cycle(&mut c, false);
        assert_eq!(cycle(&mut c, true), 0x01);
        assert!(!c.irq);
        assert_eq!(cycle(&mut c, true), 0x80);
        assert_eq!(cycle(&mut c, true), 0x00);
        // Pin already low: the flags clear at once, bit 7 a cycle later.
        let mut c = before_ta_flag(CiaModel::Old);
        cycle(&mut c, false);
        cycle(&mut c, false);
        assert!(c.irq);
        assert_eq!(cycle(&mut c, true), 0x81);
        assert_eq!(cycle(&mut c, true), 0x80);
        assert_eq!(cycle(&mut c, true), 0x00);
    }

    #[test]
    fn old_cia_clear_mode_imr_write_in_flag_cycle_blocks_irq() {
        for (v, irq) in [(0x00, false), (0x81, true)] {
            let mut c = before_ta_flag(CiaModel::Old);
            write_tick(&mut c, 0xD, v);
            c.tick();
            assert_eq!(c.irq, irq, "write {v:02X}");
            assert_eq!(c.read(0xD) & 0x7F, ICR_TA);
        }
    }

    #[test]
    fn old_cia_icr_read_in_tb_underflow_cycle_loses_flag_not_irq() {
        let mut c = Cia::new(CiaModel::Old);
        c.write(0x6, 5);
        c.write(0x7, 0);
        c.write(0xD, 0x82);
        write_tick(&mut c, 0xF, 0x19);
        while {
            let mut d = c.clone();
            d.tick();
            d.icr & ICR_TB == 0
        } {
            c.tick();
        }
        assert_eq!(cycle(&mut c, true), 0x00);
        assert_eq!(c.icr & ICR_TB, 0, "flag lost");
        c.tick();
        assert!(c.irq, "IRQ still fires");
    }

    #[test]
    fn tod_digits_ampm_divider_and_alarm_edge() {
        let mut c = cia();
        assert!(c.tod.stopped, "TOD is stopped at power-on");
        assert_eq!(sexagesimal_inc(0x0F), (0x00, false));
        assert_eq!(sexagesimal_inc(0x79), (0x00, false));
        assert_eq!(sexagesimal_inc(0x59), (0x00, true));
        c.write(0xB, 0x12);
        assert_eq!(c.tod.time[3], 0x92, "writing 12 flips AM/PM");
        c.tod.time = [9, 0x59, 0x59, 0x19];
        c.tod.advance();
        assert_eq!(c.tod.time[3], 0x1A, "high hour digit only carries from 09");
        // Divider: 60 Hz, switched to 50 Hz at 5 wraps instead of matching.
        c.write(0x8, 0);
        c.tod.time = [0; 4];
        for _ in 0..5 {
            c.tod_pulse();
        }
        c.write(0xE, 0x80);
        let mut n = 0;
        while c.tod.time[0] == 0 {
            c.tod_pulse();
            n += 1;
        }
        assert_eq!(n, 6);
        // Alarm only on the transition to equality.
        c.write(0xB, 0);
        c.write(0xA, 0);
        c.write(0x9, 0);
        c.write(0x8, 0);
        c.tick();
        assert_eq!(c.read(0xD) & ICR_ALARM, ICR_ALARM);
        c.write(0xB, 0);
        c.write(0x8, 0);
        c.tick();
        assert_eq!(c.read(0xD) & ICR_ALARM, 0, "already equal: no new alarm");
    }
}
