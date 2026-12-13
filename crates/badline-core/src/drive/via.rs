//! MOS 6522 VIA (versatile interface adapter), from the datasheet.
//!
//! Clocked like the CIAs: the CPU access of a cycle happens first, then [`Via::tick`].
//! Timer details (load cycle, N+2 free-running period, T1 reload in both modes, flag
//! timing) are calibrated against VICE `drive/viavarious` (verify where marked).

/// IFR/IER bits.
pub const IRQ_CA2: u8 = 0x01;
pub const IRQ_CA1: u8 = 0x02;
pub const IRQ_SR: u8 = 0x04;
pub const IRQ_CB2: u8 = 0x08;
pub const IRQ_CB1: u8 = 0x10;
pub const IRQ_T2: u8 = 0x20;
pub const IRQ_T1: u8 = 0x40;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Via {
    pub ora: u8,
    pub orb: u8,
    pub ddra: u8,
    pub ddrb: u8,
    /// Levels the outside world drives onto the port pins (`$FF` = nothing, pulled up).
    pub pa_in: u8,
    pub pb_in: u8,
    /// Input latches (ACR bits 0/1, latched on the CA1/CB1 active edge).
    ira_latch: u8,
    irb_latch: u8,

    pub t1_counter: u16,
    pub t1_latch: u16,
    pub t2_counter: u16,
    /// Timer 2 low latch (the high byte is written straight to the counter).
    pub t2_latch_lo: u8,
    pub sr: u8,
    pub acr: u8,
    pub pcr: u8,
    pub ifr: u8,
    pub ier: u8,

    /// T1 was written this cycle: the counter holds the latch and does not count yet.
    t1_load: bool,
    /// T1 underflowed last tick: it reloads from the latch instead of counting.
    t1_reload: bool,
    /// One-shot interrupt armed (T1C-H write).
    t1_armed: bool,
    /// PB7 timer output level.
    t1_pb7: bool,
    t2_load: bool,
    t2_armed: bool,
    /// PB6 level of the previous tick (T2 pulse counting).
    pb6_prev: bool,
    /// ACR bit 5 (T2 counts PB6) as of the previous tick: a mode switch acts one
    /// cycle late (viavarious via1 G).
    t2_pulse_mode: bool,

    /// Shift register: bits left to shift (0 = idle), clock divider phase.
    sr_count: u8,
    sr_phase: u8,

    ca1: bool,
    cb1: bool,
    /// CA2/CB2 output level in handshake/pulse mode (true = high).
    ca2_hs: bool,
    cb2_hs: bool,
    /// Pulse mode: return high after this tick.
    ca2_pulse: bool,
    cb2_pulse: bool,
    /// CA2 went low since the host last asked ([`Via::take_ca2_fell`]) – the
    /// parallel cable's FLAG2 line, a one-cycle pulse included.
    ca2_fell: Fell,

    /// Counts everything that is not a plain timer decrement (underflows, T2 flag, SR
    /// shifts, CA1/CB1 edges): an idle-loop iteration must not see any.
    events: u32,

    /// Lazy ticking (M7c perf, backlog #139): ticks deferred as plain counter
    /// decrements (`lazy`) and how many more may be deferred (`quiet`). Anything that
    /// reads or changes the timers goes through `sync` first; outside changes that can
    /// end a quiet stretch (writes, reads, CA1/CB1 edges) set `quiet` to 0.
    lazy: u32,
    quiet: u32,
}

impl Default for Via {
    fn default() -> Self {
        Self::new()
    }
}

impl Via {
    /// Power-on/reset state: registers cleared (timers and SR are not reset by /RES).
    pub fn new() -> Self {
        Via {
            ora: 0,
            orb: 0,
            ddra: 0,
            ddrb: 0,
            pa_in: 0xFF,
            pb_in: 0xFF,
            ira_latch: 0xFF,
            irb_latch: 0xFF,
            t1_counter: 0xFFFF,
            t1_latch: 0xFFFF,
            t2_counter: 0xFFFF,
            t2_latch_lo: 0xFF,
            sr: 0,
            acr: 0,
            pcr: 0,
            ifr: 0,
            ier: 0,
            t1_load: false,
            t1_reload: false,
            t1_armed: false,
            t1_pb7: true,
            t2_load: false,
            t2_armed: false,
            pb6_prev: true,
            t2_pulse_mode: false,
            sr_count: 0,
            sr_phase: 0,
            ca1: false,
            cb1: false,
            ca2_hs: true,
            cb2_hs: true,
            ca2_pulse: false,
            cb2_pulse: false,
            ca2_fell: Fell(false),
            events: 0,
            lazy: 0,
            quiet: 0,
        }
    }

    /// /RES: clears all registers except the timers, their latches and the SR.
    pub fn reset(&mut self) {
        self.sync();
        let keep = *self;
        *self = Via::new();
        self.t1_counter = keep.t1_counter;
        self.t1_latch = keep.t1_latch;
        self.t2_counter = keep.t2_counter;
        self.t2_latch_lo = keep.t2_latch_lo;
        self.sr = keep.sr;
        self.pa_in = keep.pa_in;
        self.pb_in = keep.pb_in;
        self.ca1 = keep.ca1;
        self.cb1 = keep.cb1;
    }

    /// IRQ output (true = asserted).
    #[inline]
    pub fn irq(&self) -> bool {
        self.ifr & self.ier & 0x7F != 0
    }

    /// Port A pin levels (outputs wired-AND with the external input).
    #[inline]
    pub fn pa_pins(&self) -> u8 {
        self.pa_in & (self.ora | !self.ddra)
    }

    /// Port B pin levels; PB7 follows the T1 output when ACR bit 7 is set.
    #[inline]
    pub fn pb_pins(&self) -> u8 {
        let p = self.pb_in & (self.orb | !self.ddrb);
        if self.acr & 0x80 != 0 {
            (p & 0x7F) | if self.t1_pb7 { 0x80 } else { 0 }
        } else {
            p
        }
    }

    /// Port B as driven by the VIA (input bits read 1).
    #[inline]
    pub fn pb_out(&self) -> u8 {
        let p = self.orb | !self.ddrb;
        if self.acr & 0x80 != 0 {
            (p & 0x7F) | if self.t1_pb7 { 0x80 } else { 0 }
        } else {
            p
        }
    }

    /// Port A as driven by the VIA (input bits read 1).
    #[inline]
    pub fn pa_out(&self) -> u8 {
        self.ora | !self.ddra
    }

    /// CA2 fell since the last call.
    pub fn take_ca2_fell(&mut self) -> bool {
        std::mem::take(&mut self.ca2_fell.0)
    }

    /// CA2 output level (only meaningful in output modes).
    pub fn ca2_out(&self) -> bool {
        match (self.pcr >> 1) & 7 {
            6 => false,
            7 => true,
            4 | 5 => self.ca2_hs,
            _ => true,
        }
    }

    /// CB2 output level (only meaningful in output modes).
    pub fn cb2_out(&self) -> bool {
        match (self.pcr >> 5) & 7 {
            6 => false,
            7 => true,
            4 | 5 => self.cb2_hs,
            _ => true,
        }
    }

    /// Drive the CA1 input; the active edge (PCR bit 0: 0 = falling, 1 = rising) sets
    /// the CA1 flag and latches port A when enabled.
    #[inline]
    pub fn set_ca1(&mut self, level: bool) {
        if level == self.ca1 {
            return;
        }
        self.ca1 = level;
        self.quiet = 0;
        self.events = self.events.wrapping_add(1);
        if level == (self.pcr & 1 != 0) {
            self.ifr |= IRQ_CA1;
            self.ira_latch = self.pa_pins();
            if (self.pcr >> 1) & 7 == 4 {
                self.ca2_hs = true;
            }
        }
    }

    /// Drive the CB1 input (PCR bit 4 selects the active edge).
    #[inline]
    pub fn set_cb1(&mut self, level: bool) {
        if level == self.cb1 {
            return;
        }
        self.cb1 = level;
        self.quiet = 0;
        self.events = self.events.wrapping_add(1);
        if level == (self.pcr & 0x10 != 0) {
            self.ifr |= IRQ_CB1;
            self.irb_latch = self.pb_pins();
            if (self.pcr >> 5) & 7 == 4 {
                self.cb2_hs = true;
            }
        }
    }

    fn port_a_access(&mut self, handshake: bool) {
        // CA2 in an input mode without "independent": the access clears its flag.
        let ca2 = (self.pcr >> 1) & 7;
        self.ifr &= !IRQ_CA1;
        if ca2 & 0b101 == 0 {
            self.ifr &= !IRQ_CA2;
        }
        if handshake {
            if matches!(ca2, 4 | 5) && self.ca2_hs {
                self.ca2_fell.0 = true;
            }
            match ca2 {
                4 => self.ca2_hs = false,
                5 => {
                    self.ca2_hs = false;
                    self.ca2_pulse = true;
                }
                _ => {}
            }
        }
    }

    fn port_b_access(&mut self, write: bool) {
        let cb2 = (self.pcr >> 5) & 7;
        self.ifr &= !IRQ_CB1;
        if cb2 & 0b101 == 0 {
            self.ifr &= !IRQ_CB2;
        }
        // CB2 handshake/pulse only on writes to ORB.
        if write {
            match cb2 {
                4 => self.cb2_hs = false,
                5 => {
                    self.cb2_hs = false;
                    self.cb2_pulse = true;
                }
                _ => {}
            }
        }
    }

    /// Port A read value (pins, or the latch when ACR bit 0 is set).
    fn ira(&self) -> u8 {
        if self.acr & 1 != 0 {
            self.ira_latch
        } else {
            self.pa_pins()
        }
    }

    /// Port B read value: output bits from ORB, input bits from the pins (or latch).
    fn irb(&self) -> u8 {
        let pins = if self.acr & 2 != 0 {
            self.irb_latch
        } else {
            self.pb_pins()
        };
        let v = (self.orb & self.ddrb) | (pins & !self.ddrb);
        if self.acr & 0x80 != 0 {
            (v & 0x7F) | if self.t1_pb7 { 0x80 } else { 0 }
        } else {
            v
        }
    }

    /// Register read with side effects (flag clears, handshakes).
    pub fn read(&mut self, reg: u8) -> u8 {
        self.sync();
        self.quiet = 0;
        let v = self.peek_now(reg);
        match reg & 0x0F {
            0x0 => self.port_b_access(false),
            0x1 => self.port_a_access(true),
            0x4 => self.ifr &= !IRQ_T1,
            0x8 => self.ifr &= !IRQ_T2,
            0xA => self.sr_start(),
            0xF => self.port_a_access(false),
            _ => {}
        }
        v
    }

    /// Side-effect-free register read.
    pub fn peek(&self, reg: u8) -> u8 {
        if self.lazy != 0 {
            let mut v = *self;
            v.sync();
            return v.peek_now(reg);
        }
        self.peek_now(reg)
    }

    fn peek_now(&self, reg: u8) -> u8 {
        match reg & 0x0F {
            0x0 => self.irb(),
            0x1 | 0xF => self.ira(),
            0x2 => self.ddrb,
            0x3 => self.ddra,
            0x4 => self.t1_counter as u8,
            0x5 => (self.t1_counter >> 8) as u8,
            0x6 => self.t1_latch as u8,
            0x7 => (self.t1_latch >> 8) as u8,
            0x8 => self.t2_counter as u8,
            0x9 => (self.t2_counter >> 8) as u8,
            0xA => self.sr,
            0xB => self.acr,
            0xC => self.pcr,
            0xD => {
                let f = self.ifr & 0x7F;
                if f & self.ier != 0 { f | 0x80 } else { f }
            }
            _ => self.ier | 0x80,
        }
    }

    pub fn write(&mut self, reg: u8, value: u8) {
        self.sync();
        self.quiet = 0;
        match reg & 0x0F {
            0x0 => {
                self.orb = value;
                self.port_b_access(true);
            }
            0x1 => {
                self.ora = value;
                self.port_a_access(true);
            }
            0x2 => self.ddrb = value,
            0x3 => self.ddra = value,
            0x4 | 0x6 => self.t1_latch = (self.t1_latch & 0xFF00) | value as u16,
            0x5 => {
                self.t1_latch = (self.t1_latch & 0x00FF) | (value as u16) << 8;
                self.t1_counter = self.t1_latch;
                self.ifr &= !IRQ_T1;
                self.t1_load = true;
                self.t1_reload = false;
                self.t1_armed = true;
                // PB7 goes low if its output is enabled, else it is set high (via10 C/D:
                // enabled after the write, the timeout toggles it from high to low).
                self.t1_pb7 = self.acr & 0x80 == 0;
            }
            0x7 => {
                self.t1_latch = (self.t1_latch & 0x00FF) | (value as u16) << 8;
                self.ifr &= !IRQ_T1;
            }
            0x8 => self.t2_latch_lo = value,
            0x9 => {
                self.t2_counter = (value as u16) << 8 | self.t2_latch_lo as u16;
                self.ifr &= !IRQ_T2;
                self.t2_load = true;
                self.t2_armed = true;
            }
            0xA => {
                self.sr = value;
                self.sr_start();
            }
            0xB => {
                self.acr = value;
            }
            0xC => {
                let old = self.ca2_out();
                self.pcr = value;
                self.ca2_fell.0 |= old && !self.ca2_out();
            }
            0xD => self.ifr &= !(value & 0x7F),
            0xE => {
                if value & 0x80 != 0 {
                    self.ier |= value & 0x7F;
                } else {
                    self.ier &= !(value & 0x7F);
                }
            }
            _ => {
                self.ora = value;
                self.port_a_access(false);
            }
        }
    }

    fn sr_start(&mut self) {
        self.ifr &= !IRQ_SR;
        if (self.acr >> 2) & 7 != 0 {
            self.sr_count = 8;
            self.sr_phase = 0;
        }
    }

    /// One shift-register clock (rising edge of the shift clock).
    fn sr_shift(&mut self) {
        self.events = self.events.wrapping_add(1);
        let mode = (self.acr >> 2) & 7;
        if mode & 4 != 0 {
            // Shift out: MSB first, recirculating (CB2 shows the bit).
            self.sr = self.sr.rotate_left(1);
        } else {
            // Shift in from CB2 (nothing connected: reads high).
            self.sr = (self.sr << 1) | 1;
        }
        if mode == 4 {
            return; // free-running output never stops or flags
        }
        self.sr_count -= 1;
        if self.sr_count == 0 {
            self.ifr |= IRQ_SR;
        }
    }

    /// Apply the deferred ticks; the next tick runs in full.
    #[inline]
    pub fn sync(&mut self) {
        if self.lazy != 0 {
            let n = std::mem::take(&mut self.lazy);
            self.advance(n as u64);
        }
        self.quiet = 0;
    }

    /// One φ2 cycle, deferred while it is a plain counter decrement.
    #[inline]
    pub fn tick_lazy(&mut self) {
        if self.quiet != 0 {
            self.quiet -= 1;
            self.lazy += 1;
            return;
        }
        self.tick_full();
    }

    #[cold]
    #[inline(never)]
    fn tick_full(&mut self) {
        if self.lazy != 0 {
            let n = std::mem::take(&mut self.lazy);
            self.advance(n as u64);
        }
        self.tick();
        // T2 counting PB6 pulses depends on the port pins: no deferring.
        self.quiet = if self.acr & 0x20 != 0 || self.t2_pulse_mode {
            0
        } else {
            self.quiet_ticks().min(u32::MAX as u64 / 2) as u32
        };
    }

    /// Same state as `other` except for the two timer counters (idle-loop detection).
    /// Both must be synced.
    pub fn same_except_counters(&self, other: &Via) -> bool {
        let mut o = *other;
        o.t1_counter = self.t1_counter;
        o.t2_counter = self.t2_counter;
        if !self.t1_armed && !o.t1_armed {
            // Unarmed T1 just cycles through latch..0, $FFFF (reload).
            o.t1_reload = self.t1_reload;
        }
        *self == o
    }

    /// [`Self::same_except_counters`] for VIA2 under a spinning disk: the inputs the
    /// read logic drives (port A, PB7 SYNC, CA1 with its flag, latch and event count)
    /// are ignored. Only true when CA1 can't interrupt and CA2 is no handshake output
    /// (a CA1 edge would then change SO or the IRQ line). Both must be synced.
    pub fn same_except_disk(&self, other: &Via) -> bool {
        if self.ier & IRQ_CA1 != 0 || matches!((self.pcr >> 1) & 7, 4 | 5) {
            return false;
        }
        let mut o = *other;
        o.pa_in = self.pa_in;
        o.pb_in = (o.pb_in & 0x7F) | (self.pb_in & 0x80);
        o.ca1 = self.ca1;
        o.ifr = (o.ifr & !IRQ_CA1) | (self.ifr & IRQ_CA1);
        o.ira_latch = self.ira_latch;
        o.events = self.events;
        self.same_except_counters(&o)
    }

    /// How many ticks are plain counter decrements from now on (no underflow, flag,
    /// reload, shift or handshake), i.e. how far [`Via::advance`] may jump. 0 when a
    /// pipeline stage is pending.
    pub fn quiet_ticks(&self) -> u64 {
        let sr_busy = self.sr_count != 0 || (self.acr >> 2) & 7 == 4;
        if self.t1_load
            || (self.t1_reload && self.t1_armed)
            || self.t2_load
            || self.ca2_pulse
            || self.cb2_pulse
            || sr_busy
            || self.t2_pulse_mode != (self.acr & 0x20 != 0)
        {
            return 0;
        }
        let mut n = if self.t1_armed {
            self.t1_counter as u64
        } else {
            u64::MAX
        };
        if self.t2_pulse_mode {
            if self.pb6_prev != (self.pb_pins() & 0x40 != 0) {
                return 0;
            }
        } else if self.t2_armed {
            n = n.min(self.t2_counter as u64);
        }
        n
    }

    /// `n` ticks at once; only valid for `n <= quiet_ticks()`.
    pub fn advance(&mut self, n: u64) {
        debug_assert!(n <= self.quiet_ticks());
        if self.t1_armed {
            self.t1_counter -= n as u16;
        } else {
            self.t1_free_run(n);
        }
        if !self.t2_pulse_mode {
            self.t2_counter = self.t2_counter.wrapping_sub(n as u16);
        }
    }

    /// `n` ticks of an unarmed T1: count down to 0, then $FFFF with the reload flag,
    /// then the latch – a cycle of latch + 2 ticks.
    fn t1_free_run(&mut self, mut n: u64) {
        if !self.t1_reload {
            let c = self.t1_counter as u64;
            if n <= c {
                self.t1_counter = (c - n) as u16;
                return;
            }
            n -= c + 1;
            self.t1_counter = 0xFFFF;
            self.t1_reload = true;
        }
        if n == 0 {
            return;
        }
        // Reload tick, then n − 1 ticks into the cycle starting at the latch.
        n -= 1;
        let latch = self.t1_latch as u64;
        n %= latch + 2;
        self.t1_reload = false;
        if n <= latch {
            self.t1_counter = (latch - n) as u16;
        } else {
            self.t1_counter = 0xFFFF;
            self.t1_reload = true;
        }
    }

    /// Advance one φ2 cycle (after the CPU access of the cycle).
    #[inline]
    pub fn tick(&mut self) {
        // Timer 1.
        let mut t2_low_underflow = false;
        if self.t1_load {
            self.t1_load = false;
        } else if self.t1_reload {
            self.t1_reload = false;
            self.t1_counter = self.t1_latch;
        } else if self.t1_counter == 0 {
            // An unarmed underflow only reloads the counter (nothing else sees it).
            if self.t1_armed {
                self.events = self.events.wrapping_add(1);
            }
            self.t1_counter = 0xFFFF;
            self.t1_reload = true;
            // Only an armed timeout (T1C-H written; free-running keeps it armed) flags
            // the IRQ and toggles PB7 – after a one-shot timeout, switching ACR to
            // free-running does not re-arm (viavarious via3/via10).
            if self.t1_armed {
                self.ifr |= IRQ_T1;
                if self.acr & 0x80 != 0 {
                    self.t1_pb7 = !self.t1_pb7;
                }
                self.t1_armed = self.acr & 0x40 != 0;
            }
        } else {
            self.t1_counter -= 1;
        }

        // Timer 2.
        if self.t2_load {
            self.t2_load = false;
        } else {
            let pulse_mode = self.t2_pulse_mode;
            self.t2_pulse_mode = self.acr & 0x20 != 0;
            let count = if pulse_mode {
                let pb6 = self.pb_pins() & 0x40 != 0;
                let edge = self.pb6_prev && !pb6;
                self.pb6_prev = pb6;
                edge
            } else {
                true
            };
            if count {
                if self.t2_counter as u8 == 0 {
                    t2_low_underflow = true;
                }
                if self.t2_counter == 0 && self.t2_armed {
                    self.events = self.events.wrapping_add(1);
                    self.ifr |= IRQ_T2;
                    self.t2_armed = false;
                }
                self.t2_counter = self.t2_counter.wrapping_sub(1);
            }
        }

        // Shift register (verify: rates from the datasheet, untested).
        if self.sr_count != 0 || (self.acr >> 2) & 7 == 4 {
            match (self.acr >> 2) & 7 {
                2 | 6 => {
                    self.sr_phase ^= 1;
                    if self.sr_phase == 0 {
                        self.sr_shift();
                    }
                }
                1 | 4 | 5 if t2_low_underflow => {
                    // T2's low byte reloads from its latch in SR mode.
                    self.t2_counter = (self.t2_counter & 0xFF00) | self.t2_latch_lo as u16;
                    self.sr_phase ^= 1;
                    if self.sr_phase == 0 {
                        self.sr_shift();
                    }
                }
                _ => {}
            }
        }

        // Pulse mode handshakes return high after one cycle.
        if self.ca2_pulse {
            self.ca2_pulse = false;
            self.ca2_hs = true;
        }
        if self.cb2_pulse {
            self.cb2_pulse = false;
            self.cb2_hs = true;
        }
    }
}

crate::fields!(Via {
    ora,
    orb,
    ddra,
    ddrb,
    pa_in,
    pb_in,
    ira_latch,
    irb_latch,
    t1_counter,
    t1_latch,
    t2_counter,
    t2_latch_lo,
    sr,
    acr,
    pcr,
    ifr,
    ier,
    t1_load,
    t1_reload,
    t1_armed,
    t1_pb7,
    t2_load,
    t2_armed,
    pb6_prev,
    t2_pulse_mode,
    sr_count,
    sr_phase,
    ca1,
    cb1,
    ca2_hs,
    cb2_hs,
    ca2_pulse,
    cb2_pulse,
    ca2_fell,
    events,
    lazy,
    quiet,
});

/// A flag added in state format 11 (older states: false).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Fell(pub bool);

impl crate::state::Field for Fell {
    fn field(&mut self, s: &mut crate::state::Snap) {
        if s.loading() && s.format() < 11 {
            self.0 = false;
            return;
        }
        self.0.field(s);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `advance(n)` equals n ticks in every quiet state (armed/unarmed T1, T2 armed or
    /// wrapping, pulse mode), for many latch values, start phases and jump lengths.
    #[test]
    fn advance_matches_ticks() {
        let mut seed = 0x1234_5678_9abc_def0u64;
        let mut rnd = |m: u64| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed % m
        };
        for case in 0..3000 {
            let mut v = Via::new();
            v.acr = [0x00, 0x40, 0x80, 0xC0, 0x20][case % 5];
            v.write(4, rnd(256) as u8);
            v.write(5, rnd(3) as u8);
            if rnd(2) == 0 {
                v.write(8, rnd(256) as u8);
                v.write(9, rnd(4) as u8);
            }
            for _ in 0..rnd(2000) {
                v.tick();
            }
            let q = v.quiet_ticks();
            if q == 0 {
                continue;
            }
            let n = rnd(q.min(5000)) + 1;
            let mut a = v;
            a.advance(n);
            let mut b = v;
            for _ in 0..n {
                b.tick();
            }
            assert_eq!(a, b, "case {case}: n {n} from {v:?}");
        }
    }

    /// Lazy ticking (`tick_lazy` + `sync` before every access) gives the same register
    /// values, flags and outputs as ticking every cycle, under random register writes,
    /// reads and CA1/CB1 edges.
    #[test]
    fn lazy_ticks_match_every_cycle() {
        let mut seed = 0x0bad_1ece_5eed_1234u64;
        let mut rnd = |m: u64| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed % m
        };
        for case in 0..400 {
            let mut a = Via::new();
            let mut b = Via::new();
            for _ in 0..300 {
                let gap = rnd(40);
                for _ in 0..gap {
                    a.tick();
                    b.tick_lazy();
                }
                assert_eq!(a.irq(), b.irq(), "case {case}");
                assert_eq!(a.pb_out(), b.pb_out(), "case {case}");
                match rnd(6) {
                    0 => {
                        let (r, v) = ([4, 5, 6, 7, 8, 9, 0xB, 0xD, 0xE][rnd(9) as usize], rnd(256));
                        let v = if r == 0xB { v as u8 & 0xE0 } else { v as u8 };
                        a.write(r, v);
                        b.write(r, v);
                    }
                    1 => {
                        let r = rnd(16) as u8;
                        assert_eq!(a.read(r), b.read(r), "case {case} reg {r}");
                    }
                    2 => {
                        let l = rnd(2) == 0;
                        a.set_ca1(l);
                        b.set_ca1(l);
                    }
                    3 => {
                        let r = rnd(16) as u8;
                        assert_eq!(a.peek(r), b.peek(r), "case {case} peek {r}");
                    }
                    _ => {}
                }
            }
            b.sync();
            a.quiet = b.quiet;
            assert_eq!(a, b, "case {case}");
        }
    }

    /// T1 counts N, N-1, …, 0, $FFFF, then reloads N: $FFFF is visible for exactly one
    /// cycle per period in both modes (VICE bug #2203: a VIC-20 game waits for the
    /// high byte to read $FF). Checked via `tick` and via the lazy `advance`.
    #[test]
    fn t1_shows_ffff_for_one_cycle_per_period() {
        for acr in [0x40u8, 0x00] {
            let mut v = Via::new();
            v.acr = acr;
            v.write(4, 0x26);
            v.write(5, 0x00);
            let mut seq = Vec::new();
            for _ in 0..200 {
                v.tick();
                seq.push(v.read(4) as u16 | (v.read(5) as u16) << 8);
            }
            let ffff: Vec<usize> = (0..seq.len()).filter(|&i| seq[i] == 0xFFFF).collect();
            assert!(ffff.len() >= 2, "acr {acr:02X}: {seq:X?}");
            for &i in ffff.iter().filter(|&&i| i > 0 && i + 1 < seq.len()) {
                assert_eq!(seq[i - 1], 0, "acr {acr:02X}: before $FFFF");
                assert_eq!(seq[i + 1], 0x26, "acr {acr:02X}: after $FFFF");
            }
            // Period N + 2 = $28.
            assert_eq!(ffff[1] - ffff[0], 0x28, "acr {acr:02X}");
            // The lazy path lands on $FFFF the same way.
            let mut a = Via::new();
            a.acr = acr;
            a.write(4, 0x26);
            a.write(5, 0x00);
            let mut b = a;
            let n = ffff[1] as u64 + 1;
            let q = a.quiet_ticks();
            if q >= n {
                a.advance(n);
                for _ in 0..n {
                    b.tick();
                }
                assert_eq!(a, b, "acr {acr:02X}");
            }
        }
    }

    #[test]
    fn t1_one_shot_flags_after_n_plus_1_5() {
        let mut v = Via::new();
        v.write(4, 3);
        v.write(5, 0); // cycle 0: load 3
        v.tick();
        let mut seen = Vec::new();
        for _ in 0..8 {
            seen.push((v.peek(4), v.ifr & IRQ_T1 != 0));
            v.tick();
        }
        // Reads after the write: 3 2 1 0 FF(flag) 3(reload) 2 1.
        assert_eq!(
            seen,
            vec![
                (3, false),
                (2, false),
                (1, false),
                (0, false),
                (0xFF, true),
                (3, true),
                (2, true),
                (1, true)
            ]
        );
    }

    #[test]
    fn t1_free_run_period_n_plus_2_and_pb7_toggles() {
        let mut v = Via::new();
        v.write(0xB, 0xC0);
        v.write(4, 2);
        v.write(5, 0);
        v.tick();
        let mut flags = Vec::new();
        let mut pb7 = Vec::new();
        for _ in 0..12 {
            flags.push(v.ifr & IRQ_T1 != 0);
            pb7.push(v.pb_pins() >> 7);
            v.ifr = 0;
            v.tick();
        }
        // Period 4 = N + 2.
        let at: Vec<usize> = (0..12).filter(|&i| flags[i]).collect();
        assert_eq!(at, vec![3, 7, 11]);
        assert_eq!(pb7, vec![0, 0, 0, 1, 1, 1, 1, 0, 0, 0, 0, 1]);
    }

    #[test]
    fn t2_one_shot_flags_once() {
        let mut v = Via::new();
        v.write(8, 1);
        v.write(9, 0);
        v.tick();
        let mut n = 0;
        for _ in 0..0x20000 {
            if v.ifr & IRQ_T2 != 0 {
                n += 1;
                v.ifr = 0;
            }
            v.tick();
        }
        assert_eq!(n, 1);
    }

    #[test]
    fn ca1_edge_and_ifr_ier() {
        let mut v = Via::new();
        v.write(0xE, 0x80 | IRQ_CA1);
        assert_eq!(v.peek(0xE), 0x80 | IRQ_CA1);
        v.write(0xC, 1); // rising edge
        v.set_ca1(false);
        assert!(!v.irq());
        v.set_ca1(true);
        assert!(v.irq());
        assert_eq!(v.peek(0xD), 0x80 | IRQ_CA1);
        v.read(1);
        assert!(!v.irq());
    }

    #[test]
    fn port_b_reads_orb_for_outputs() {
        let mut v = Via::new();
        v.pb_in = 0x0F;
        v.write(2, 0xF0);
        v.write(0, 0xA5);
        assert_eq!(v.peek(0), 0xAF, "outputs from ORB, inputs from the pins");
        v.write(0xB, 0x80);
        assert_eq!(v.peek(0) & 0x80, 0x80);
    }
}
