//! 1541 disk mechanics and read electronics, clocked from the 16 MHz crystal.
//!
//! Read path (1541 schematic, modelled at gate level per 16 MHz tick):
//! - UE7 (4-bit counter) divides 16 MHz by `16 − density` (VIA2 PB5/PB6); each
//!   carry clocks UF4 (4-bit counter). A flux transition reloads UE7 and clears UF4.
//! - UF4 QB rising (counts 2, 6, 10, 14) clocks the read shift register with
//!   `NOR(QC, QD)`: a 1 in the bit cell after a flux transition, 0s after it, and a
//!   spurious 1 every 16 counts without flux (why GCR allows at most two 0s).
//! - QB falling (also through the clear) clocks the 3-bit bit counter. BYTE READY is
//!   low while the counter is 7 and QB is high (two UF4 counts, ~1.6-2 µs), i.e. right
//!   after the 8th bit of a byte was shifted in. (verify the exact edges on real HW)
//! - SYNC = the last 10 bits all 1 in read mode; it holds the bit counter at 0.
//! - BYTE READY drives VIA2 CA1 (latches the shift register into port A) and, gated by
//!   SOE (VIA2 CA2), the CPU's SO pin.
//!
//! Write path (verify the exact edges on real HW): in write mode (CB2 low) flux
//! transitions no longer reset UE7/UF4, so UF4 free-runs and QB rises once per bit
//! cell. The write shift register parallel-loads VIA2 port A on the QB rise that
//! raises BYTE READY (bit counter 7) and shifts one bit out per QB rise, MSB first;
//! each 1 toggles the write current, i.e. puts a flux transition at that angle.
//! The head overwrites everything it passes while writing (old transitions in the
//! swept arc are erased). A covered write-protect notch inhibits writing.
//!
//! Mechanics: tracks are flux transition lists over one revolution in angle units
//! ([`REV`] per revolution = 16 MHz ticks at 300 RPM) and the head position is a global
//! angle, so a step keeps the angular position. The disk speed is a 32.32 fixed-point
//! number of angle units per 16 MHz tick ([`MechConfig`]: set RPM, seeded wobble,
//! motor spin-up/coast-down ramps); at exactly 300 RPM the angle advances one unit
//! per tick. The stepper moves one half-track per phase change of VIA2 PB0/PB1
//! (+1 inward). Seeded noise: without flux for a while the read amplifier's gain
//! makes random transitions (unformatted or erased areas).

use crate::media::{Disk, HALF_TRACKS, REV};

/// 16 MHz crystal ticks per drive cycle.
const TICKS_PER_CYCLE: u32 = 16;

/// Disk speed of one angle unit per tick (300 RPM), 32.32 fixed point.
const ONE: u64 = 1 << 32;

/// Motor ramps (drive cycles from standstill to 300 RPM and back). The DOS waits
/// ~0.9 s after switching the motor on before it reads; the values are guesses
/// (verify on real HW).
pub const SPIN_UP_CYCLES: u64 = 300_000;
pub const SPIN_DOWN_CYCLES: u64 = 400_000;

/// Head inertia: drive cycles the stepper rotor needs for one half-track (between
/// the 0.5 ms steps of `drive/inertia`, which a real head cannot follow, and the
/// ~3.6 ms of the fastest loader seen, Sparkle; guess, verify).
const STEP_CYCLES: u32 = 2000;

/// Wobble: per revolution the speed deviation follows `d = d·7/8 + U(−J, J)` (σ ≈
/// 1.2·J); J = 40 ppm gives the ±20-cycle-per-revolution scatter of a real 1541-II
/// in VICE's `rpm1plot` photo (verify with more drives).
const WOBBLE_PPM: u64 = 40;

/// Noise: after this many angle units without flux the read amplifier produces a
/// random transition within the following `NOISE_SPREAD` units (~20 + 0..20 µs;
/// guess, verify).
/// (GCR has at most 3 cells, 156-192 units, between transitions.)
const NOISE_GAP: u32 = 320;
const NOISE_SPREAD: u32 = 320;

/// Mechanical/analog parameters of a drive. [`MechConfig::default`] is a real drive
/// (wobble and noise on); [`MechConfig::ideal`] is the reproducible one for tests,
/// oracle runs and benchmarks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MechConfig {
    /// Set motor speed in 1/100 RPM (30000 = 300 RPM).
    pub rpm_centi: u32,
    /// Motor spin-up/coast-down ramps instead of an instant start/stop.
    pub inertia: bool,
    /// Seeded speed wobble.
    pub wobble: bool,
    /// Seeded random flux in areas without transitions.
    pub noise: bool,
    /// Seed for wobble and noise.
    pub seed: u64,
}

impl Default for MechConfig {
    fn default() -> Self {
        MechConfig {
            rpm_centi: 30000,
            inertia: true,
            wobble: true,
            noise: true,
            seed: 0x1541,
        }
    }
}

impl MechConfig {
    /// Nominal 300 RPM without wobble or noise.
    pub fn ideal() -> Self {
        MechConfig {
            wobble: false,
            noise: false,
            ..Self::default()
        }
    }

    /// Set speed (32.32 angle units per tick).
    fn speed(&self) -> u64 {
        ONE * self.rpm_centi as u64 / 30000
    }
}

/// xorshift64* step (deterministic, seeded).
#[inline]
fn rand(s: &mut u64) -> u64 {
    *s ^= *s >> 12;
    *s ^= *s << 25;
    *s ^= *s >> 27;
    s.wrapping_mul(0x2545_F491_4F6C_DD1D)
}

#[derive(Clone)]
pub struct Mechanics {
    pub disk: Option<Box<Disk>>,
    /// Head position in half-tracks (0 = track 1).
    pub half_track: u8,
    /// Last stepper phase (VIA2 PB0/PB1).
    phase: u8,
    /// Angular position in angle units since the index angle (0..REV) and its 32-bit
    /// fraction. The same for every track: a head step keeps it.
    angle: u32,
    frac: u32,
    /// Current disk speed (32.32 angle units per tick) and the motor's target.
    speed: u64,
    speed_target: u64,
    /// Wobble deviation of the target speed (32.32 units, signed).
    wobble: i64,
    /// Head inertia: half-track the energized stepper phase pulls the head to and
    /// drive cycles left until the head arrives at the next half-track towards it
    /// (0 = at rest).
    target: u8,
    step_left: u32,
    /// Angle of the next noise transition (`u32::MAX` = none).
    noise_at: u32,
    rng: u64,
    /// Set speed from `cfg` (32.32).
    base: u64,
    cfg: MechConfig,
    /// Index of the next flux transition (angle > `angle`) on the current track and
    /// its angle (`u32::MAX` = none before the end of the revolution).
    next: usize,
    next_flux: u32,

    /// UE7: ticks left until the next carry.
    ue7: u8,
    /// UF4 counter value.
    uf4: u8,
    /// Read shift register (low 10 bits used for SYNC).
    shift: u16,
    /// Bit counter (0..=7).
    bitcnt: u8,
    /// Write shift register (VIA2 port A latched at byte boundaries).
    wsr: u8,
    /// Writing: angle where the current written arc starts and the transitions
    /// written since (spliced into the track by `flush`).
    writing: bool,
    wstart: u32,
    wflux: Vec<u32>,
    /// UE7 period while writing: the written arc's cell grid.
    wperiod: u8,
    /// SYNC detected (PB7 low).
    pub sync: bool,
    /// BYTE READY asserted (line low).
    pub byte_ready: bool,
    /// Disk change in progress: the disk sliding in (applied when the sequence ends),
    /// the current stage and drive cycles left in it.
    incoming: Option<Box<Disk>>,
    change: Change,
    change_left: u32,
}

/// The part of [`Mechanics`] that reading under constant VIA2 outputs changes.
#[derive(Clone, Copy, Default)]
pub struct ReadState {
    angle: u32,
    frac: u32,
    speed: u64,
    speed_target: u64,
    wobble: i64,
    noise_at: u32,
    rng: u64,
    next: usize,
    next_flux: u32,
    ue7: u8,
    uf4: u8,
    shift: u16,
    bitcnt: u8,
    sync: bool,
    byte_ready: bool,
    wperiod: u8,
    wstart: u32,
}

impl ReadState {
    /// The disk speed was zero.
    pub fn standing(&self) -> bool {
        self.speed == 0
    }
}

/// Stages of a disk change as the write-protect light barrier sees them.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Change {
    Idle,
    /// The old disk's jacket slides past the sensor (blocked).
    Eject,
    /// No disk between eject and insert (light passes).
    Empty,
    /// The new disk's jacket slides past the sensor (blocked) until the notch arrives.
    Insert,
}

/// Drive cycles the jacket blocks the light barrier while a disk is pulled out / slid
/// in, and the empty gap when one disk replaces another. VICE `drive/diskchange`
/// (pollwp readme) measured ~0.58 s per jacket and ~0.6 s gap by hand on real HW and
/// calls < $20000 ticks (~0.13 s) hard to achieve; KC chose 0.2 s each – above that
/// bound, still a quick change.
pub const EJECT_CYCLES: u32 = 200_000;
pub const EMPTY_CYCLES: u32 = 200_000;
pub const INSERT_CYCLES: u32 = 200_000;

impl Default for Mechanics {
    fn default() -> Self {
        Self::new()
    }
}

impl Mechanics {
    pub fn new() -> Self {
        let mut m = Mechanics {
            disk: None,
            half_track: 34, // track 18
            phase: 0,
            angle: 0,
            frac: 0,
            speed: 0,
            speed_target: 0,
            wobble: 0,
            noise_at: u32::MAX,
            target: 34,
            step_left: 0,
            rng: 0,
            base: ONE,
            cfg: MechConfig::default(),
            next: 0,
            next_flux: u32::MAX,
            ue7: 16,
            uf4: 0,
            shift: 0,
            bitcnt: 0,
            wsr: 0,
            writing: false,
            wstart: 0,
            wflux: Vec::new(),
            wperiod: 16,
            sync: false,
            byte_ready: false,
            incoming: None,
            change: Change::Idle,
            change_left: 0,
        };
        m.set_config(MechConfig::default());
        m
    }

    /// Mechanical parameters in use.
    pub fn config(&self) -> MechConfig {
        self.cfg
    }

    /// Change the mechanical parameters; restarts wobble and noise from the seed.
    pub fn set_config(&mut self, cfg: MechConfig) {
        self.cfg = cfg;
        self.base = cfg.speed();
        self.rng = cfg.seed ^ 0x9E37_79B9_7F4A_7C15;
        if self.rng == 0 {
            self.rng = 1;
        }
        self.wobble = 0;
        self.noise_at = if cfg.noise {
            self.angle + NOISE_GAP
        } else {
            u32::MAX
        };
    }

    /// Current disk speed in RPM (0 = standing still).
    pub fn rpm(&self) -> f64 {
        self.speed as f64 * 300.0 / ONE as f64
    }

    /// Put a disk in (or with `None` take it out) at once, as if it had been in the
    /// drive at power-on – no light-barrier sequence. Returns the previous disk.
    pub fn attach(&mut self, disk: Option<Disk>) -> Option<Disk> {
        self.end_write();
        let old = self.disk.take().or(self.incoming.take());
        self.disk = disk.map(Box::new);
        self.change = Change::Idle;
        self.change_left = 0;
        self.retrack();
        old.map(|d| *d)
    }

    /// Insert (or with `None` eject) a disk the way a hand does it: the old disk is
    /// pulled out (light barrier blocked, then free), the new one slid in (blocked
    /// until its notch – or, write-protected, its jacket – sits at the sensor). The
    /// head reads nothing during the sequence; the DOS sees the PB4 edges and
    /// re-reads the BAM. The angular position is kept. Returns the previous disk
    /// (with all writes applied) immediately.
    pub fn insert(&mut self, disk: Option<Disk>) -> Option<Disk> {
        self.end_write();
        let old = self.disk.take().or(self.incoming.take());
        self.incoming = disk.map(Box::new);
        (self.change, self.change_left) = match (&old, &self.incoming) {
            (Some(_), _) => (Change::Eject, EJECT_CYCLES),
            (None, Some(_)) => (Change::Insert, INSERT_CYCLES),
            (None, None) => (Change::Idle, 0),
        };
        self.retrack();
        old.map(|d| *d)
    }

    /// Advance the disk-change sequence by one drive cycle.
    #[cold]
    fn change_tick(&mut self) {
        self.change_left -= 1;
        if self.change_left > 0 {
            return;
        }
        (self.change, self.change_left) = match self.change {
            Change::Eject if self.incoming.is_some() => (Change::Empty, EMPTY_CYCLES),
            Change::Empty => (Change::Insert, INSERT_CYCLES),
            Change::Insert => {
                self.disk = self.incoming.take();
                self.retrack();
                (Change::Idle, 0)
            }
            _ => (Change::Idle, 0),
        };
    }

    /// Write-protect sense (VIA2 PB4): low while the light barrier is blocked – a
    /// covered notch, or a disk jacket sliding past during a change.
    #[inline]
    pub fn wps_low(&self) -> bool {
        match self.change {
            Change::Idle => self.disk.as_ref().is_some_and(|d| d.write_protect),
            Change::Empty => false,
            Change::Eject | Change::Insert => true,
        }
    }

    /// Nothing moves: no disk change, head at rest, disk standing still with the motor
    /// off, not writing. With constant VIA2 outputs [`Mechanics::tick`] is then a no-op.
    #[inline]
    pub fn frozen(&self) -> bool {
        self.change_left == 0
            && self.step_left == 0
            && self.speed == 0
            && self.speed_target == 0
            && !self.writing
    }

    /// The disk speed is settled for the motor bit of VIA2 port B `pb` (running at the
    /// set speed, or standing still with the motor off): [`Self::frozen`] and
    /// [`Self::spinning`] can't change while the mechanics run on under that `pb`.
    #[inline]
    pub fn steady(&self, pb: u8) -> bool {
        self.speed == self.speed_target && (self.speed_target != 0) == (pb & 0x04 != 0)
    }

    /// The disk moves (or the head, or a disk change runs) while only reading: with
    /// constant VIA2 outputs the mechanics evolve on their own, an idle loop that
    /// doesn't look at VIA2 can be skipped while they run on (backlog #139).
    #[inline]
    pub fn spinning(&self) -> bool {
        !self.writing && !self.frozen()
    }

    /// An idle-loop snapshot may be taken: frozen or spinning.
    #[inline]
    pub fn probe_ok(&self) -> bool {
        !self.writing
    }

    /// Head position and stepper state (idle loops with a spinning disk).
    #[inline]
    pub fn head_key(&self) -> (u8, u8, u8) {
        (self.half_track, self.phase, self.target)
    }

    /// Head, disk and read-logic state for idle-loop comparison (only meaningful while
    /// [`Mechanics::frozen`]).
    #[inline]
    pub fn idle_key(&self) -> (u8, u8, u8, u32, u16, u8, u8, u8, bool, bool) {
        (
            self.half_track,
            self.phase,
            self.target,
            self.angle,
            self.shift,
            self.uf4,
            self.ue7,
            self.bitcnt,
            self.sync,
            self.byte_ready,
        )
    }

    /// Whether the disk holds changes not yet saved (also while a write is still
    /// buffered) – cheap, no flush.
    pub fn modified(&self) -> bool {
        self.writing || self.disk.as_ref().is_some_and(|d| d.dirty)
    }

    /// Whether the head is writing right now (the arc so far is not spliced in yet).
    pub fn writing(&self) -> bool {
        self.writing
    }

    /// Whether a disk change sequence is running.
    pub fn changing(&self) -> bool {
        self.change != Change::Idle
    }

    /// The disk (also one still sliding in) with all writes so far applied.
    pub fn disk(&mut self) -> Option<&mut Disk> {
        if self.writing {
            self.flush();
        }
        match self.disk {
            Some(ref mut d) => Some(d),
            None => self.incoming.as_deref_mut(),
        }
    }

    /// Splice the arc written so far into the track; writing continues from here.
    fn flush(&mut self) {
        // The arc is taken up to and including the current angle: a transition
        // written in this cycle's last step sits exactly there, and the next arc
        // starts one step behind it – starting it at the angle itself replaced (lost)
        // that transition when the disk was looked at in the middle of a write.
        let (start, end) = (self.wstart, self.angle);
        if let Some(d) = self.disk.as_deref_mut()
            && end >= start
        {
            let t = &mut d.tracks[self.half_track as usize];
            t.replace(start, end + 1, &self.wflux);
            t.cells = REV / (4 * self.wperiod as u32);
            d.dirty = true;
            if let Some(live) = d.live.as_mut() {
                live.written |= 1u128 << self.half_track;
            }
        }
        self.wflux.clear();
        self.wstart = self.angle + 1;
        self.retrack();
    }

    /// Stop writing (mode, motor, head or disk change).
    fn end_write(&mut self) {
        if self.writing {
            self.flush();
            self.writing = false;
        }
    }

    /// Whether the head writes in the coming cycle.
    #[inline]
    fn write_gate(&self, motor: bool, read_mode: bool) -> bool {
        motor && !read_mode && self.disk.as_ref().is_some_and(|d| !d.write_protect)
    }

    /// Flux transitions of the track under the head.
    #[inline]
    fn flux(&self) -> &[u32] {
        self.disk
            .as_ref()
            .map_or(&[], |d| &d.tracks[self.half_track as usize].flux)
    }

    /// Set the next transition to index `i` of the current track.
    #[inline]
    fn seek(&mut self, i: usize) {
        self.next = i;
        self.next_flux = self.flux().get(i).copied().unwrap_or(u32::MAX);
    }

    /// Track under the head changed: find the next transition after the current angle.
    /// A live disk fetches the track first if the head lands on it for the first time.
    fn retrack(&mut self) {
        let half = self.half_track as usize;
        if let Some(d) = self.disk.as_deref_mut()
            && d.pending(half)
        {
            d.fetch(half);
        }
        let angle = self.angle;
        let i = self.flux().partition_point(|&a| a <= angle);
        self.seek(i);
    }

    /// Stepper phase from VIA2 PB0/PB1. Each phase change moves the pull point one
    /// half-track (+1 inward); the energized coil pulls the rotor to the nearest
    /// position of that phase, so the pull point is never more than two half-tracks
    /// from the head (a tie goes in the step direction). Four quick steps in one
    /// direction therefore leave the head where it was (VICE `drive/inertia`).
    #[inline]
    fn step(&mut self, phase: u8) {
        if phase == self.phase {
            return;
        }
        let dir: i8 = match phase.wrapping_sub(self.phase) & 3 {
            1 => 1,
            3 => -1,
            _ => 0,
        };
        self.phase = phase;
        if dir == 0 {
            return;
        }
        let old = self.target;
        let want = self.target as i16 + dir as i16;
        let head = self.half_track as i16;
        let mut d = (want - head).rem_euclid(4);
        if d == 3 || (d == 2 && dir < 0) {
            d -= 4;
        }
        self.target = (head + d).clamp(0, HALF_TRACKS as i16 - 1) as u8;
        if !self.cfg.inertia {
            self.move_head(self.target);
            return;
        }
        // Moving off, or the pull reversed: the rotor starts a new half-step.
        let reversed = (old as i16 - head).signum() != (self.target as i16 - head).signum();
        if self.target == self.half_track {
            self.step_left = 0;
        } else if self.step_left == 0 || reversed {
            self.step_left = STEP_CYCLES;
        }
    }

    /// The head arrives at the next half-track towards the pull point.
    #[cold]
    fn head_step(&mut self) {
        let next = if self.target > self.half_track {
            self.half_track + 1
        } else {
            self.half_track - 1
        };
        self.move_head(next);
        if self.half_track != self.target {
            self.step_left = STEP_CYCLES;
        }
    }

    fn move_head(&mut self, half_track: u8) {
        if half_track == self.half_track {
            return;
        }
        self.end_write();
        self.half_track = half_track;
        self.retrack();
    }

    /// Whole track under the head (1-based, `.5` positions rounded down).
    pub fn track(&self) -> u8 {
        self.half_track / 2 + 1
    }

    /// Advance one drive cycle. `pb` = VIA2 port B outputs, `read_mode` = CB2 high.
    /// Returns the shift register byte (VIA2 port A input).
    #[inline]
    pub fn tick(&mut self, pb: u8, read_mode: bool, pa: u8) -> u8 {
        if self.change_left != 0 {
            self.change_tick();
        }
        self.step(pb & 3);
        if self.step_left != 0 {
            self.step_left -= 1;
            if self.step_left == 0 {
                self.head_step();
            }
        }
        let motor = pb & 0x04 != 0;
        let gate = self.write_gate(motor, read_mode);
        if gate != self.writing {
            if gate {
                self.writing = true;
                self.wstart = self.angle;
            } else {
                self.end_write();
            }
        }
        self.speed_target = if motor {
            self.base.wrapping_add_signed(self.wobble)
        } else {
            0
        };
        if self.speed != self.speed_target {
            self.ramp();
        }
        if self.speed == 0 {
            // The disk stands still: no flux; the read logic is frozen (verify).
            return self.shift as u8;
        }
        let period = 16 - ((pb >> 5) & 3);
        self.wperiod = period;
        self.cycle_flux(period, read_mode, pa);
        self.shift as u8
    }

    /// `n` drive cycles at once under constant VIA2 outputs `pb`/`read_mode`/`pa`, the
    /// same as `n` calls of [`Self::tick`] – only valid while [`Self::batch_ok`]. `ev`
    /// gets the cycle index (0-based), BYTE READY, SYNC and the shift register byte at
    /// the end of every cycle after which BYTE READY or SYNC differ from the cycle
    /// before (idle-loop skips with a spinning disk, backlog #139).
    #[inline]
    pub fn run_read(
        &mut self,
        n: u64,
        pb: u8,
        read_mode: bool,
        pa: u8,
        mut ev: impl FnMut(u64, bool, bool, u8),
    ) {
        debug_assert!(self.batch_ok(pb, read_mode));
        let motor = pb & 0x04 != 0;
        let period = 16 - ((pb >> 5) & 3);
        let mut k = 0;
        while k < n {
            self.speed_target = if motor {
                self.base.wrapping_add_signed(self.wobble)
            } else {
                0
            };
            if self.speed != self.speed_target {
                self.ramp();
            }
            if self.speed == 0 {
                if self.speed_target == 0 {
                    return; // standing still for good
                }
                k += 1;
                continue;
            }
            self.wperiod = period;
            if self.speed == self.speed_target {
                k = self.flux_run(k, n, period, read_mode, pa, &mut ev);
                continue;
            }
            // Ramping: one cycle at a time.
            let (ready, sync) = (self.byte_ready, self.sync);
            self.cycle_flux(period, read_mode, pa);
            if self.byte_ready != ready || self.sync != sync {
                ev(k, self.byte_ready, self.sync, self.shift as u8);
            }
            k += 1;
        }
    }

    /// Cycles `k0..n` at constant speed in one event loop – [`Self::cycle_flux`] per
    /// cycle without the cycle boundaries. An event (carry or reset) at tick `e` after
    /// the start belongs to the cycle `(e − 1) / 16` when the step leading to it took
    /// time, else to `e / 16` (a zero-length step never runs at the very end of a cycle
    /// in the per-cycle loop). Stops at the end of a cycle that wrapped around the
    /// index (wobble may change the target speed there); returns the next cycle.
    #[inline]
    fn flux_run(
        &mut self,
        k0: u64,
        n: u64,
        period: u8,
        read_mode: bool,
        pa: u8,
        ev: &mut impl FnMut(u64, bool, bool, u8),
    ) -> u64 {
        let total = (n - k0) * TICKS_PER_CYCLE as u64;
        let mut limit = total;
        let mut t = 0u64;
        // Cycle of the last event and BYTE READY/SYNC at its start.
        let mut cur = 0u64;
        let mut st = (self.byte_ready, self.sync);
        macro_rules! event {
            ($c:expr) => {
                let c = $c;
                if c != cur {
                    if (self.byte_ready, self.sync) != st {
                        ev(k0 + cur, self.byte_ready, self.sync, self.shift as u8);
                    }
                    cur = c;
                    st = (self.byte_ready, self.sync);
                }
            };
        }
        while t < limit {
            let edge = self.next_flux.min(self.noise_at).min(REV);
            let to_edge = if self.speed == ONE {
                edge - self.angle
            } else {
                self.ticks_to(edge)
            };
            let left = (limit - t).min(u32::MAX as u64) as u32;
            let span = to_edge.min(left);
            // The carries that come before the edge/limit, without recomputing the
            // edge. A carry from an even UF4 value leaves QB alone (0→1, 2→3, …): it
            // only counts, so it is folded into the step towards the next carry.
            let mut done = 0u32;
            let step = loop {
                let quiet = self.uf4 & 1 == 0;
                let ue7 = self.ue7 as u32;
                let to_carry = if quiet { ue7 + period as u32 } else { ue7 };
                let rest = span - done;
                if to_carry >= rest {
                    // The last stretch: up to the edge or limit (a carry right there
                    // comes after the edge, as in `cycle_flux`).
                    if quiet && rest >= ue7 {
                        self.uf4 += 1;
                        self.ue7 = (to_carry - rest) as u8;
                    } else {
                        self.ue7 -= rest as u8;
                    }
                    break rest;
                }
                done += to_carry;
                self.uf4 += quiet as u8;
                self.ue7 = period;
                event!((t + done as u64 - 1) / 16);
                self.set_uf4((self.uf4 + 1) & 15, read_mode, pa);
            };
            t += span as u64;
            if self.speed == ONE {
                self.angle += span;
            } else {
                let pos = ((self.angle as u64) << 32 | self.frac as u64) + span as u64 * self.speed;
                self.angle = (pos >> 32) as u32;
                self.frac = pos as u32;
            }
            let c = if step > 0 { (t - 1) / 16 } else { t / 16 };
            if span == to_edge {
                if self.angle >= REV {
                    self.wrap();
                    limit = limit.min((c + 1) * 16);
                }
                let real = self.next_flux <= self.angle;
                if real {
                    self.seek(self.next + 1);
                }
                if real || self.noise_at <= self.angle {
                    if self.cfg.noise {
                        self.noise_at = self.angle
                            + NOISE_GAP
                            + (rand(&mut self.rng) % NOISE_SPREAD as u64) as u32;
                    }
                    if read_mode {
                        self.ue7 = period;
                        event!(c);
                        self.set_uf4(0, read_mode, pa);
                        continue;
                    }
                }
            }
            if self.ue7 == 0 {
                self.ue7 = period;
                event!(c);
                self.set_uf4((self.uf4 + 1) & 15, read_mode, pa);
            }
        }
        if (self.byte_ready, self.sync) != st {
            ev(k0 + cur, self.byte_ready, self.sync, self.shift as u8);
        }
        k0 + limit / 16
    }

    /// [`Self::tick`] reduces to [`Self::run_read`]'s loop: no disk change, the head at
    /// rest on the stepper phase `pb` selects, reading.
    #[inline]
    pub fn batch_ok(&self, pb: u8, read_mode: bool) -> bool {
        self.change_left == 0
            && self.step_left == 0
            && !self.writing
            && read_mode
            && self.phase == pb & 3
    }

    /// Rotation angle of the disk (0..`REV`). Call [`super::Drive::sync_disk`] first:
    /// the mechanics may run ahead.
    pub fn angle(&self) -> u32 {
        self.angle
    }

    /// Turn the disk to `angle` (a disk just put in: its angle is arbitrary).
    pub fn set_angle(&mut self, angle: u32) {
        // A write in progress keeps what it wrote up to here (`flush` only takes
        // the stretch from `wstart` forward – a jump back would drop it all) and
        // goes on at the new angle.
        if self.writing {
            self.flush();
        }
        self.angle = angle % crate::media::REV;
        self.wstart = self.angle;
        // The next noise event must lie ahead of the new angle: the read loop runs
        // to the nearest event, and one behind the angle is never reached (no
        // transitions, no wrap – the drive went deaf after a jump forward).
        if self.noise_at != u32::MAX {
            self.noise_at = self.angle + NOISE_GAP;
        }
        self.reseek();
    }

    /// The flux of the track under the head was replaced from outside: find the
    /// read position again by the angle.
    pub fn reseek(&mut self) {
        let angle = self.angle;
        let i = self.flux().partition_point(|&a| a <= angle);
        self.seek(i);
    }

    /// Read shift register byte (VIA2 port A input).
    #[inline]
    pub fn byte(&self) -> u8 {
        self.shift as u8
    }

    /// Everything [`Self::run_read`] changes (the drive's run-ahead rolls back to it).
    #[inline]
    pub fn read_state(&self) -> ReadState {
        ReadState {
            angle: self.angle,
            frac: self.frac,
            speed: self.speed,
            speed_target: self.speed_target,
            wobble: self.wobble,
            noise_at: self.noise_at,
            rng: self.rng,
            next: self.next,
            next_flux: self.next_flux,
            ue7: self.ue7,
            uf4: self.uf4,
            shift: self.shift,
            bitcnt: self.bitcnt,
            sync: self.sync,
            byte_ready: self.byte_ready,
            wperiod: self.wperiod,
            wstart: self.wstart,
        }
    }

    /// Go back to a state taken by [`Self::read_state`] (same disk, head and outputs).
    pub fn set_read_state(&mut self, s: &ReadState) {
        self.angle = s.angle;
        self.frac = s.frac;
        self.speed = s.speed;
        self.speed_target = s.speed_target;
        self.wobble = s.wobble;
        self.noise_at = s.noise_at;
        self.rng = s.rng;
        self.next = s.next;
        self.next_flux = s.next_flux;
        self.ue7 = s.ue7;
        self.uf4 = s.uf4;
        self.shift = s.shift;
        self.bitcnt = s.bitcnt;
        self.sync = s.sync;
        self.byte_ready = s.byte_ready;
        self.wperiod = s.wperiod;
        self.wstart = s.wstart;
    }

    /// Current disk speed is zero.
    #[inline]
    pub fn standing(&self) -> bool {
        self.speed == 0
    }

    /// The read logic over one drive cycle (16 ticks of the 16 MHz clock).
    #[inline(always)]
    fn cycle_flux(&mut self, period: u8, read_mode: bool, pa: u8) {
        let mut left = TICKS_PER_CYCLE;
        while left > 0 {
            // Ticks until the next event (transition, noise, end of revolution) and
            // the next UE7 carry.
            let edge = self.next_flux.min(self.noise_at).min(REV);
            let to_edge = if self.speed == ONE {
                edge - self.angle
            } else {
                self.ticks_to(edge)
            };
            let n = to_edge.min(self.ue7 as u32).min(left);
            left -= n;
            self.ue7 -= n as u8;
            if self.speed == ONE {
                self.angle += n;
            } else {
                let pos = ((self.angle as u64) << 32 | self.frac as u64) + n as u64 * self.speed;
                self.angle = (pos >> 32) as u32;
                self.frac = pos as u32;
            }
            if n == to_edge {
                if self.angle >= REV {
                    self.wrap();
                }
                // A transition right here (also one at angle 0 after the wrap).
                let real = self.next_flux <= self.angle;
                if real {
                    self.seek(self.next + 1);
                }
                if real || self.noise_at <= self.angle {
                    if self.cfg.noise {
                        self.noise_at = self.angle
                            + NOISE_GAP
                            + (rand(&mut self.rng) % NOISE_SPREAD as u64) as u32;
                    }
                    if read_mode {
                        self.ue7 = period;
                        self.set_uf4(0, read_mode, pa);
                        continue;
                    }
                }
            }
            if self.ue7 == 0 {
                self.ue7 = period;
                self.set_uf4((self.uf4 + 1) & 15, read_mode, pa);
            }
        }
    }

    /// Ticks until the angle reaches `edge` at the current (non-unit) speed.
    #[inline]
    fn ticks_to(&self, edge: u32) -> u32 {
        let pos = (self.angle as u64) << 32 | self.frac as u64;
        let need = ((edge as u64) << 32) - pos;
        need.div_ceil(self.speed).min(u32::MAX as u64) as u32
    }

    /// End of a revolution: back to the index angle; new wobble deviation.
    fn wrap(&mut self) {
        if self.writing {
            self.flush();
        }
        self.wstart = 0;
        self.angle -= REV;
        if self.noise_at != u32::MAX {
            self.noise_at = self.noise_at.saturating_sub(REV);
        }
        if self.writing {
            self.wstart = self.angle;
        }
        self.seek(0);
        if self.cfg.wobble {
            let j = (ONE * WOBBLE_PPM / 1_000_000) as i64;
            let u = (rand(&mut self.rng) % (2 * j as u64 + 1)) as i64 - j;
            self.wobble = self.wobble - self.wobble / 8 + u;
        }
    }

    /// Motor ramp towards the target speed.
    #[cold]
    fn ramp(&mut self) {
        if !self.cfg.inertia {
            self.speed = self.speed_target;
        } else if self.speed < self.speed_target {
            self.speed = (self.speed + ONE / SPIN_UP_CYCLES).min(self.speed_target);
        } else {
            self.speed = self
                .speed
                .saturating_sub(ONE / SPIN_DOWN_CYCLES)
                .max(self.speed_target);
        }
    }

    #[inline]
    fn set_uf4(&mut self, v: u8, read_mode: bool, pa: u8) {
        let old_qb = self.uf4 & 2 != 0;
        let qb = v & 2 != 0;
        self.uf4 = v;
        if qb && !old_qb {
            let bit = (v & 0x0C == 0) as u16;
            self.shift = (self.shift << 1) | bit;
            self.sync = read_mode && self.shift & 0x3FF == 0x3FF;
            if self.sync {
                self.bitcnt = 0;
            }
            if !read_mode {
                if self.bitcnt == 7 {
                    self.wsr = pa;
                }
                if self.wsr & 0x80 != 0 && self.writing {
                    self.wflux.push(self.angle);
                }
                self.wsr <<= 1;
            }
        } else if old_qb && !qb && !self.sync {
            self.bitcnt = (self.bitcnt + 1) & 7;
        }
        self.byte_ready = qb && self.bitcnt == 7;
    }
}

crate::fields!(MechConfig {
    rpm_centi,
    inertia,
    wobble,
    noise,
    seed
});
crate::unit_enum!(Change {
    Idle,
    Eject,
    Empty,
    Insert
});

crate::fields!(Mechanics {
    disk,
    half_track,
    phase,
    angle,
    frac,
    speed,
    speed_target,
    wobble,
    target,
    step_left,
    noise_at,
    rng,
    base,
    cfg,
    next,
    next_flux,
    ue7,
    uf4,
    shift,
    bitcnt,
    wsr,
    writing,
    wstart,
    wflux,
    wperiod,
    sync,
    byte_ready,
    incoming,
    change,
    change_left,
});

crate::fields!(ReadState {
    angle,
    frac,
    speed,
    speed_target,
    wobble,
    noise_at,
    rng,
    next,
    next_flux,
    ue7,
    uf4,
    shift,
    bitcnt,
    sync,
    byte_ready,
    wperiod,
    wstart,
});

#[cfg(test)]
mod tests {
    use super::*;
    use crate::media::{FluxTrack, Track, gcr::BitWriter};

    /// A disk whose track 18 is `sync + bytes` repeated, at density `zone`.
    fn disk_with(bytes: &[u8]) -> Disk {
        let mut w = BitWriter::default();
        while w.len() < 7000 {
            w.raw(0xFF, 5);
            w.raw(0x55, 3);
            w.gcr(bytes);
            w.raw(0x55, 20);
        }
        let mut d = Disk::blank();
        d.tracks[34] = FluxTrack::from_cells(&Track::from_bytes(w.data));
        d
    }

    /// `run_read` in chunks equals cycle-by-cycle ticking: events (cycle, BYTE READY,
    /// SYNC, byte) and the final state – spin-up, wobble, flux noise, both zones.
    #[test]
    fn run_read_matches_ticks() {
        for (pb, cfg) in [
            (0x04 | 0x60, MechConfig::default()),
            (0x04 | 0x20, MechConfig::ideal()),
            (
                0x04,
                MechConfig {
                    inertia: false,
                    ..MechConfig::default()
                },
            ),
        ] {
            let mut a = Mechanics::new();
            a.set_config(cfg);
            a.attach(Some(disk_with(&[0x08, 0x12, 0x34, 0x56, 0x9A])));
            let mut b = a.clone();
            let mut want = Vec::new();
            let total = 600_000u64;
            for k in 0..total {
                let (r, s) = (a.byte_ready, a.sync);
                let v = a.tick(pb, true, 0);
                if (a.byte_ready, a.sync) != (r, s) {
                    want.push((k, a.byte_ready, a.sync, v));
                }
            }
            let mut got = Vec::new();
            let (mut k, mut rng) = (0u64, 12345u64);
            while k < total {
                let n = (rand(&mut rng) % 3000 + 1).min(total - k);
                assert!(b.batch_ok(pb, true));
                b.run_read(n, pb, true, 0, |i, r, s, v| got.push((k + i, r, s, v)));
                k += n;
            }
            assert!(want.len() > 10_000, "{}", want.len());
            assert_eq!(want, got);
            assert_eq!(a.idle_key(), b.idle_key());
            assert_eq!(
                (a.frac, a.speed, a.wobble, a.rng, a.noise_at),
                (b.frac, b.speed, b.wobble, b.rng, b.noise_at)
            );
        }
    }

    #[test]
    fn reads_bytes_after_sync() {
        let mut m = Mechanics::new();
        // Disk at speed from the start (no spin-up).
        m.set_config(MechConfig {
            inertia: false,
            ..MechConfig::ideal()
        });
        let data = [0x08, 0x12, 0x34, 0x56];
        m.insert(Some(disk_with(&data)));
        let mut enc = BitWriter::default();
        enc.raw(0x55, 3);
        enc.gcr(&data);
        // Density zone 3 (track 18 is zone 2, but the disk was "written" at 7000+ bytes).
        let pb = 0x04 | 0x60;
        let mut got = Vec::new();
        let mut saw_sync = false;
        let mut prev_ready = false;
        for _ in 0..400_000 {
            let v = m.tick(pb, true, 0);
            if m.sync {
                saw_sync = true;
                got.clear();
            }
            if saw_sync && m.byte_ready && !prev_ready {
                got.push(v);
                if got.len() == enc.len() {
                    break;
                }
            }
            prev_ready = m.byte_ready;
        }
        assert_eq!(got, enc.data);
    }

    /// The live disk's phase lock sets the angle; a write in progress must keep what
    /// it wrote before the jump (it was dropped: `flush` takes wstart..angle only).
    #[test]
    fn angle_jump_keeps_a_write_in_progress() {
        let mut m = Mechanics::new();
        m.set_config(MechConfig {
            inertia: false,
            ..MechConfig::ideal()
        });
        m.attach(Some(Disk::blank()));
        let pb = 0x04 | 0x40;
        // Far enough from angle 0 that the jump back does not wrap.
        for _ in 0..40_000 {
            m.tick(pb, true, 0);
        }
        let start = m.angle();
        assert!(start > 500_000);
        for _ in 0..50_000 {
            m.tick(pb, false, 0x55);
        }
        let before = m.angle();
        m.set_angle(start.wrapping_sub(400_000) % REV);
        for _ in 0..20_000 {
            m.tick(pb, false, 0x55);
        }
        m.tick(pb, true, 0);
        let t = &m.disk().unwrap().tracks[34];
        let first = t.flux.iter().filter(|&&a| a >= start && a < before).count();
        // 50 000 cycles of $55 = one transition per two bit cells (~3.5 µs each).
        assert!(first > 5000, "the stretch before the jump is gone: {first}");
        let second = t
            .flux
            .iter()
            .filter(|&&a| a + 400_000 >= start && a < start)
            .count();
        assert!(second > 1000, "the stretch after the jump: {second}");
    }

    /// Looking at the disk while the head writes (`disk()` flushes the written arc –
    /// the live disk does it for other tracks at any time) must not change what
    /// ends up on the track.
    #[test]
    fn flushing_during_a_write_changes_nothing() {
        let run = |every: u32| {
            let mut m = Mechanics::new();
            m.set_config(MechConfig {
                inertia: false,
                rpm_centi: 30050,
                ..MechConfig::ideal()
            });
            m.attach(Some(Disk::blank()));
            let pb = 0x04 | 0x40;
            for _ in 0..37_000 {
                m.tick(pb, true, 0);
            }
            let mut x = 0x1234_5678u32;
            let mut byte = 0u8;
            // A bit more than a revolution (wraps at angle 0), new byte every 26
            // cycles like the 1541's write loop.
            for i in 0..240_000u32 {
                if i % 26 == 0 {
                    x ^= x << 13;
                    x ^= x >> 17;
                    x ^= x << 5;
                    byte = x as u8;
                }
                m.tick(pb, false, byte);
                if every > 0 && i % every == every / 2 {
                    m.disk();
                }
            }
            m.tick(pb, true, 0);
            m.disk().unwrap().tracks[34].flux.to_vec()
        };
        let plain = run(0);
        assert!(plain.len() > 10_000);
        for every in [1, 3, 997, 4_001, 20_011] {
            let f = run(every);
            let diff = f.iter().zip(&plain).position(|(a, b)| a != b);
            assert!(
                f == plain,
                "flush every {every}: {} vs {} transitions, first difference at {diff:?}",
                f.len(),
                plain.len()
            );
        }
    }

    /// Like a sector writer: short writes between reads over several revolutions on
    /// a formatted track, the disk looked at (flushed) now and then.
    #[test]
    fn flushing_between_short_writes_changes_nothing() {
        let run = |every: u32| {
            let mut m = Mechanics::new();
            m.set_config(MechConfig {
                inertia: false,
                rpm_centi: 30054,
                ..MechConfig::ideal()
            });
            let mut d = Disk::blank();
            d.tracks[34] = FluxTrack {
                flux: std::sync::Arc::new(
                    (0..20_000u32).map(|k| 77 + k * (REV / 20_000)).collect(),
                ),
                cells: 57_142,
            };
            m.attach(Some(d));
            let pb = 0x04 | 0x40;
            let mut x = 0x2468_ace1u32;
            let mut byte = 0u8;
            for i in 0..700_000u32 {
                let writing = i % 3_500 >= 2_000;
                if i % 26 == 0 {
                    x ^= x << 13;
                    x ^= x >> 17;
                    x ^= x << 5;
                    byte = x as u8;
                }
                m.tick(pb, !writing, byte);
                if every > 0 && i % every == every / 2 {
                    m.disk();
                }
            }
            m.tick(pb, true, 0);
            m.disk().unwrap().tracks[34].flux.to_vec()
        };
        let plain = run(0);
        for every in [1, 7, 101, 3_001] {
            let f = run(every);
            let diff = f.iter().zip(&plain).position(|(a, b)| a != b);
            assert!(
                f == plain,
                "flush every {every}: {} vs {} transitions, first difference at {diff:?}",
                f.len(),
                plain.len()
            );
        }
    }

    #[test]
    fn stepper_moves_half_tracks() {
        let mut m = Mechanics::new();
        m.set_config(MechConfig {
            inertia: false,
            ..MechConfig::ideal()
        });
        for p in [1u8, 2, 3, 0] {
            m.tick(p, true, 0);
        }
        assert_eq!(m.half_track, 38);
        assert_eq!(m.track(), 20);
        m.tick(3, true, 0);
        assert_eq!(m.half_track, 37);
    }

    #[test]
    fn head_follows_slow_steps_but_not_fast_ones() {
        let mut m = Mechanics::new();
        m.set_config(MechConfig::ideal());
        let run = |m: &mut Mechanics, phase: u8, cycles: u32| {
            for _ in 0..cycles {
                m.tick(phase, true, 0);
            }
        };
        // Four half-steps outwards 500 cycles apart: back at the same phase, the
        // rotor never got away from its position.
        for p in [3u8, 2, 1, 0] {
            run(&mut m, p, 500);
        }
        run(&mut m, 0, 10_000);
        assert_eq!(m.half_track, 34);
        // The same steps 7000 cycles apart: two tracks out.
        for p in [3u8, 2, 1, 0] {
            run(&mut m, p, 7000);
        }
        assert_eq!(m.half_track, 30);
        // One step only arrives after the rotor moved.
        run(&mut m, 1, STEP_CYCLES - 1);
        assert_eq!(m.half_track, 30);
        run(&mut m, 1, 1);
        assert_eq!(m.half_track, 31);
    }

    #[test]
    fn motor_spins_up_and_coasts() {
        let mut m = Mechanics::new();
        m.set_config(MechConfig::ideal());
        for _ in 0..SPIN_UP_CYCLES / 2 {
            m.tick(0x04, true, 0);
        }
        assert!((m.rpm() - 150.0).abs() < 1.0, "{}", m.rpm());
        for _ in 0..SPIN_UP_CYCLES {
            m.tick(0x04, true, 0);
        }
        assert_eq!(m.rpm(), 300.0);
        for _ in 0..SPIN_DOWN_CYCLES / 4 {
            m.tick(0, true, 0);
        }
        assert!((m.rpm() - 225.0).abs() < 1.0, "{}", m.rpm());
    }

    /// Bytes the read logic assembles on an unformatted track over `cycles`.
    fn read_blank(cfg: MechConfig, cycles: u32) -> Vec<u8> {
        let mut m = Mechanics::new();
        m.set_config(cfg);
        m.attach(Some(Disk::blank()));
        let mut out = Vec::new();
        let mut prev = false;
        for _ in 0..cycles {
            let v = m.tick(0x04 | 0x60, true, 0);
            if m.byte_ready && !prev {
                out.push(v);
            }
            prev = m.byte_ready;
        }
        out
    }

    #[test]
    fn noise_on_unformatted_tracks_is_seeded() {
        let quiet = read_blank(MechConfig::ideal(), 600_000);
        let noisy = read_blank(MechConfig::default(), 600_000);
        let again = read_blank(MechConfig::default(), 600_000);
        let other = read_blank(
            MechConfig {
                seed: 7,
                ..MechConfig::default()
            },
            600_000,
        );
        let tail = |v: &Vec<u8>| v[v.len() - 200..].to_vec();
        // Without flux the counters free-run: the same byte pattern over and over.
        let q = tail(&quiet);
        assert!(q.iter().collect::<std::collections::BTreeSet<_>>().len() <= 4);
        // Noise: varied bytes, reproducible per seed.
        let n = tail(&noisy);
        assert!(n.iter().collect::<std::collections::BTreeSet<_>>().len() > 20);
        assert_eq!(noisy, again);
        assert_ne!(noisy, other);
    }
}
