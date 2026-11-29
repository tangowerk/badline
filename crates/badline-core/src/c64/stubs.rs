//! Placeholder I/O chips until the real ones exist (CIA: M3, VIC-II: M4, SID: M6).
//!
//! They implement just enough register behaviour for the KERNAL to boot to BASIC:
//! a free-running PAL raster counter with raster compare latch (used by the KERNAL's
//! PAL/NTSC detection) and plain register files for CIA/SID.

/// PAL 6569: cycles per line and lines per frame.
pub const PAL_CYCLES_PER_LINE: u16 = 63;
pub const PAL_LINES: u16 = 312;

/// Minimal VIC-II stand-in: register file + raster counter + raster IRQ latch.
#[derive(Clone, Debug)]
pub struct VicStub {
    pub regs: [u8; 64],
    pub line: u16,
    pub cycle: u16,
    pub compare: u16,
    /// $D019 latch bits (0-3).
    pub irq_latch: u8,
}

impl Default for VicStub {
    fn default() -> Self {
        Self::new()
    }
}

impl VicStub {
    pub fn new() -> Self {
        VicStub {
            regs: [0; 64],
            line: 0,
            cycle: 0,
            compare: 0,
            irq_latch: 0,
        }
    }

    pub fn tick(&mut self) {
        self.cycle += 1;
        if self.cycle == PAL_CYCLES_PER_LINE {
            self.cycle = 0;
            self.line += 1;
            if self.line == PAL_LINES {
                self.line = 0;
            }
            if self.line == self.compare {
                self.irq_latch |= 0x01;
            }
        }
    }

    /// IRQ output (`true` = asserted).
    pub fn irq(&self) -> bool {
        self.irq_latch & self.regs[0x1A] & 0x0F != 0
    }

    pub fn read(&self, reg: u8) -> u8 {
        let r = (reg & 0x3F) as usize;
        match r {
            0x11 => (self.regs[r] & 0x7F) | (((self.line >> 8) as u8) << 7),
            0x12 => self.line as u8,
            0x16 => self.regs[r] | 0xC0,
            0x18 => self.regs[r] | 0x01,
            0x19 => self.irq_latch | 0x70 | if self.irq() { 0x80 } else { 0 },
            0x1A => self.regs[r] | 0xF0,
            0x1E | 0x1F => 0,
            0x20..=0x2E => self.regs[r] | 0xF0,
            0x2F..=0x3F => 0xFF,
            _ => self.regs[r],
        }
    }

    pub fn write(&mut self, reg: u8, value: u8) {
        let r = (reg & 0x3F) as usize;
        match r {
            0x11 => {
                self.regs[r] = value;
                self.compare = (self.compare & 0xFF) | (((value & 0x80) as u16) << 1);
            }
            0x12 => self.compare = (self.compare & 0x100) | value as u16,
            0x19 => self.irq_latch &= !value & 0x0F,
            0x2F..=0x3F => {}
            _ => self.regs[r] = value,
        }
    }
}

/// Minimal CIA stand-in: register file; ports read back outputs, inputs pulled high.
#[derive(Clone, Debug, Default)]
pub struct CiaStub {
    pub regs: [u8; 16],
}

impl CiaStub {
    pub fn read(&self, reg: u8) -> u8 {
        let r = (reg & 0x0F) as usize;
        match r {
            0x00 | 0x01 => {
                let ddr = self.regs[r + 2];
                (self.regs[r] & ddr) | !ddr
            }
            0x0D => 0,
            _ => self.regs[r],
        }
    }

    pub fn write(&mut self, reg: u8, value: u8) {
        self.regs[(reg & 0x0F) as usize] = value;
    }

    /// Port A output level (inputs pulled high).
    pub fn port_a(&self) -> u8 {
        self.read(0)
    }
}

/// Minimal SID stand-in: write-only register file, reads return 0.
#[derive(Clone, Debug, Default)]
pub struct SidStub {
    pub regs: [u8; 32],
}

impl SidStub {
    pub fn read(&self, _reg: u8) -> u8 {
        0
    }

    pub fn write(&mut self, reg: u8, value: u8) {
        self.regs[(reg & 0x1F) as usize] = value;
    }
}
