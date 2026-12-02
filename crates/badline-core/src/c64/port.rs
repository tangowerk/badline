//! The 6510's on-chip 6-bit I/O port at $00 (data direction) / $01 (data).
//!
//! C64 wiring: P0 LORAM, P1 HIRAM, P2 CHAREN (all with external pull-ups),
//! P3 cassette write, P4 cassette sense (pull-up; low = button pressed),
//! P5 cassette motor (the motor driver pulls it low: reads 0 as input; Lorenz cpuport).
//! Bits 6/7 are not bonded out on the 6510; together with P3 they have no pull-up and,
//! when switched to input, keep their last driven level on the pin capacitance for a
//! while before it decays to 0 (Lorenz cpuport confirms the set; verify decay time).

/// Cycles until a floating input bit decays to 0 (verify; order of magnitude only).
pub const FLOAT_DECAY_CYCLES: u64 = 350_000;

/// Bits without pull-up that float when configured as input.
const FLOATING: u8 = 0xC8;
/// Bits with external pull-ups (read 1 when configured as input).
const PULLUP: u8 = 0x07;

#[derive(Clone, Copy, Debug)]
pub struct CpuPort {
    pub ddr: u8,
    pub data: u8,
    /// Cassette sense input (P4): `true` = a datasette button is pressed (pin low).
    pub cassette_sense: bool,
    /// Last driven level of each floating bit and the cycle it stopped being driven.
    float_level: u8,
    float_since: [u64; 8],
}

impl Default for CpuPort {
    fn default() -> Self {
        Self::new()
    }
}

impl CpuPort {
    /// Power-on state: all bits input.
    pub fn new() -> Self {
        CpuPort {
            ddr: 0,
            data: 0,
            cassette_sense: false,
            float_level: 0,
            float_since: [0; 8],
        }
    }

    /// Level on the port pins as seen by the outside world (PLA, datasette).
    /// Input bits with pull-ups read high.
    pub fn pins(&self) -> u8 {
        (self.data & self.ddr) | (!self.ddr & PULLUP)
    }

    /// Value read from $01 at cycle `now`.
    pub fn read_data(&self, now: u64) -> u8 {
        let mut inputs = PULLUP;
        if !self.cassette_sense {
            inputs |= 0x10;
        }
        for bit in 0..8 {
            let mask = 1u8 << bit;
            if FLOATING & mask != 0
                && self.float_level & mask != 0
                && now.saturating_sub(self.float_since[bit]) < FLOAT_DECAY_CYCLES
            {
                inputs |= mask;
            }
        }
        (self.data & self.ddr) | (inputs & !self.ddr)
    }

    pub fn write_ddr(&mut self, value: u8, now: u64) {
        let released = self.ddr & !value;
        self.track_release(released, now);
        self.ddr = value;
    }

    pub fn write_data(&mut self, value: u8, now: u64) {
        self.data = value;
        // Outputs keep the pin capacitance charged to the driven level.
        self.track_release(self.ddr, now);
    }

    /// Record the driven level of floating bits that are (still) outputs or were just
    /// switched to input.
    fn track_release(&mut self, bits: u8, now: u64) {
        for bit in 0..8 {
            let mask = 1u8 << bit;
            if bits & mask != 0 && FLOATING & mask != 0 {
                self.float_level = (self.float_level & !mask) | (self.data & mask);
                self.float_since[bit] = now;
            }
        }
    }
}

crate::fields!(CpuPort {
    ddr,
    data,
    cassette_sense,
    float_level,
    float_since
});

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn power_on_reads_pullups() {
        let p = CpuPort::new();
        assert_eq!(p.pins() & 7, 7);
        assert_eq!(p.read_data(0), 0x17);
    }

    #[test]
    fn kernal_init_value() {
        let mut p = CpuPort::new();
        p.write_ddr(0x2F, 0);
        p.write_data(0x37, 0);
        assert_eq!(p.read_data(10), 0x37);
        assert_eq!(p.pins() & 7, 7);
    }

    #[test]
    fn output_bits_drive_the_pla_lines() {
        let mut p = CpuPort::new();
        p.write_ddr(0x07, 0);
        p.write_data(0x00, 0);
        assert_eq!(p.pins() & 7, 0);
        p.write_ddr(0x00, 0);
        assert_eq!(p.pins() & 7, 7, "inputs are pulled up");
    }

    #[test]
    fn floating_bits_decay() {
        let mut p = CpuPort::new();
        p.write_ddr(0xC0, 100);
        p.write_data(0xC0, 100);
        p.write_ddr(0x00, 200);
        assert_eq!(p.read_data(201) & 0xC0, 0xC0);
        assert_eq!(p.read_data(200 + FLOAT_DECAY_CYCLES) & 0xC0, 0);
    }

    #[test]
    fn cassette_sense() {
        let mut p = CpuPort::new();
        assert_ne!(p.read_data(0) & 0x10, 0);
        p.cassette_sense = true;
        assert_eq!(p.read_data(0) & 0x10, 0);
    }
}
