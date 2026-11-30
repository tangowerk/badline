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
//! Mechanics: the disk turns at 300 RPM ([`REV`] ticks per revolution); tracks are
//! flux transition lists over one revolution and the head position is a global
//! angle, so a step keeps the angular position. The
//! stepper moves one half-track per phase change of VIA2 PB0/PB1 (+1 inward). No motor
//! inertia yet: the disk turns exactly while VIA2 PB2 is set (M7b).

use crate::media::{Disk, HALF_TRACKS, REV};

/// 16 MHz crystal ticks per drive cycle.
const TICKS_PER_CYCLE: u32 = 16;

#[derive(Clone)]
pub struct Mechanics {
    pub disk: Option<Box<Disk>>,
    /// Head position in half-tracks (0 = track 1).
    pub half_track: u8,
    /// Last stepper phase (VIA2 PB0/PB1).
    phase: u8,
    /// Angular position in 16 MHz ticks since the index angle (0..REV).
    /// The same for every track: a head step keeps it.
    angle: u32,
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
/// in, and the empty gap when one disk replaces another (~human hand speed; the DOS
/// only needs to see the edges, verify against x64sc/real HW).
pub const EJECT_CYCLES: u32 = 100_000;
pub const EMPTY_CYCLES: u32 = 200_000;
pub const INSERT_CYCLES: u32 = 100_000;

impl Default for Mechanics {
    fn default() -> Self {
        Self::new()
    }
}

impl Mechanics {
    pub fn new() -> Self {
        Mechanics {
            disk: None,
            half_track: 34, // track 18
            phase: 0,
            angle: 0,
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
        }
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
        let (start, end) = (self.wstart, self.angle);
        if let Some(d) = self.disk.as_deref_mut()
            && end > start
        {
            let t = &mut d.tracks[self.half_track as usize];
            t.replace(start, end, &self.wflux);
            t.cells = REV / (4 * self.wperiod as u32);
            d.dirty = true;
        }
        self.wflux.clear();
        self.wstart = self.angle;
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
    fn retrack(&mut self) {
        let angle = self.angle;
        let i = self.flux().partition_point(|&a| a <= angle);
        self.seek(i);
    }

    /// Stepper phase from VIA2 PB0/PB1.
    #[inline]
    fn step(&mut self, phase: u8) {
        if phase == self.phase {
            return;
        }
        self.end_write();
        match phase.wrapping_sub(self.phase) & 3 {
            1 if (self.half_track as usize) < HALF_TRACKS - 1 => self.half_track += 1,
            3 if self.half_track > 0 => self.half_track -= 1,
            _ => {}
        }
        self.phase = phase;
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
        let gate = self.write_gate(pb & 0x04 != 0, read_mode);
        if gate != self.writing {
            if gate {
                self.writing = true;
                self.wstart = self.angle;
            } else {
                self.end_write();
            }
        }
        if pb & 0x04 == 0 {
            // Motor off: the disk stands still (no inertia yet), no flux.
            return self.shift as u8;
        }
        let period = 16 - ((pb >> 5) & 3);
        self.wperiod = period;
        let mut left = TICKS_PER_CYCLE;
        while left > 0 {
            // Ticks until the next transition / end of revolution and the next UE7 carry.
            let to_edge = self.next_flux.min(REV) - self.angle;
            let n = to_edge.min(self.ue7 as u32).min(left);
            left -= n;
            self.angle += n;
            self.ue7 -= n as u8;
            if n == to_edge {
                if self.angle == REV {
                    if self.writing {
                        self.flush();
                        self.wstart = 0;
                    }
                    self.angle = 0;
                    self.seek(0);
                }
                // A transition right here (also one at angle 0 after the wrap).
                if self.next_flux == self.angle {
                    self.seek(self.next + 1);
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
        self.shift as u8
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

    #[test]
    fn reads_bytes_after_sync() {
        let mut m = Mechanics::new();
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

    #[test]
    fn stepper_moves_half_tracks() {
        let mut m = Mechanics::new();
        for p in [1u8, 2, 3, 0] {
            m.tick(p, true, 0);
        }
        assert_eq!(m.half_track, 38);
        assert_eq!(m.track(), 20);
        m.tick(3, true, 0);
        assert_eq!(m.half_track, 37);
    }
}
