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
//! Mechanics: the disk turns at `rpm` (300.0, exact integer tick count per revolution);
//! the head position is kept as an angle, so a step keeps the angular position. The
//! stepper moves one half-track per phase change of VIA2 PB0/PB1 (+1 inward). No motor
//! inertia yet: the disk turns exactly while VIA2 PB2 is set (M7b).

use crate::media::{Disk, HALF_TRACKS};

/// 16 MHz crystal ticks per drive cycle.
const TICKS_PER_CYCLE: u32 = 16;
/// 16 MHz ticks per revolution at 300 RPM (200 ms).
pub const TICKS_PER_REV_300: u64 = 3_200_000;

#[derive(Clone)]
pub struct Mechanics {
    pub disk: Option<Box<Disk>>,
    /// Head position in half-tracks (0 = track 1).
    pub half_track: u8,
    /// Last stepper phase (VIA2 PB0/PB1).
    phase: u8,
    /// 16 MHz ticks per revolution.
    pub ticks_per_rev: u64,
    /// Angular position in 16 MHz ticks since the index angle (0..ticks_per_rev).
    /// The same for every track: a head step keeps it.
    angle: u64,
    /// Bit cell under the head on the current track and the angle where the next
    /// cell starts (cell `k` starts at `ceil(k * ticks_per_rev / bits)`).
    bit: u32,
    next_edge: u64,

    /// UE7: ticks left until the next carry.
    ue7: u8,
    /// UF4 counter value.
    uf4: u8,
    /// Read shift register (low 10 bits used for SYNC).
    shift: u16,
    /// Bit counter (0..=7).
    bitcnt: u8,
    /// SYNC detected (PB7 low).
    pub sync: bool,
    /// BYTE READY asserted (line low).
    pub byte_ready: bool,
}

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
            ticks_per_rev: TICKS_PER_REV_300,
            angle: 0,
            bit: 0,
            next_edge: u64::MAX,
            ue7: 16,
            uf4: 0,
            shift: 0,
            bitcnt: 0,
            sync: false,
            byte_ready: false,
        }
    }

    /// Insert (or with `None` eject) a disk; the angular position is kept.
    pub fn insert(&mut self, disk: Option<Disk>) {
        self.disk = disk.map(Box::new);
        self.retrack();
    }

    /// Bits on the track under the head (0 = no flux at all).
    #[inline]
    fn track_bits(&self) -> u32 {
        self.disk
            .as_ref()
            .map_or(0, |d| d.tracks[self.half_track as usize].bits)
    }

    /// Track under the head changed: find the bit cell at the current angle.
    fn retrack(&mut self) {
        let bits = self.track_bits() as u64;
        if bits == 0 {
            self.bit = 0;
            self.next_edge = u64::MAX;
            return;
        }
        let rev = self.ticks_per_rev;
        self.bit = (self.angle * bits / rev) as u32;
        self.next_edge = ((self.bit as u64 + 1) * rev).div_ceil(bits);
    }

    /// Stepper phase from VIA2 PB0/PB1.
    #[inline]
    fn step(&mut self, phase: u8) {
        if phase == self.phase {
            return;
        }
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
    pub fn tick(&mut self, pb: u8, read_mode: bool) -> u8 {
        self.step(pb & 3);
        if pb & 0x04 == 0 {
            // Motor off: the disk stands still (no inertia yet), no flux.
            return self.shift as u8;
        }
        let period = 16 - ((pb >> 5) & 3);
        let rev = self.ticks_per_rev;
        let mut left = TICKS_PER_CYCLE as u64;
        while left > 0 {
            // Ticks until the next revolution / bit-cell boundary and the next UE7 carry.
            let to_edge = self.next_edge.min(rev) - self.angle;
            let n = to_edge.min(self.ue7 as u64).min(left);
            left -= n;
            self.angle += n;
            self.ue7 -= n as u8;
            if n == to_edge {
                let flux = if self.angle == rev {
                    self.angle = 0;
                    self.retrack();
                    self.next_edge != u64::MAX && self.cell_flux()
                } else {
                    self.bit += 1;
                    let bits = self.track_bits() as u64;
                    let k = self.bit as u64 + 1;
                    self.next_edge = (k * rev).div_ceil(bits);
                    self.cell_flux()
                };
                if flux && read_mode {
                    self.ue7 = period;
                    self.set_uf4(0, read_mode);
                    continue;
                }
            }
            if self.ue7 == 0 {
                self.ue7 = period;
                self.set_uf4((self.uf4 + 1) & 15, read_mode);
            }
        }
        self.shift as u8
    }

    /// A flux transition at the start of the current bit cell.
    #[inline]
    fn cell_flux(&self) -> bool {
        self.disk
            .as_ref()
            .is_some_and(|d| d.tracks[self.half_track as usize].bit(self.bit))
    }

    #[inline]
    fn set_uf4(&mut self, v: u8, read_mode: bool) {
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
        } else if old_qb && !qb && !self.sync {
            self.bitcnt = (self.bitcnt + 1) & 7;
        }
        self.byte_ready = qb && self.bitcnt == 7;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::media::{Track, gcr::BitWriter};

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
        d.tracks[34] = Track::from_bytes(w.data);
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
            let v = m.tick(pb, true);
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
            m.tick(p, true);
        }
        assert_eq!(m.half_track, 38);
        assert_eq!(m.track(), 20);
        m.tick(3, true);
        assert_eq!(m.half_track, 37);
    }
}
