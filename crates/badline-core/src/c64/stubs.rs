//! Placeholder I/O chips until the real ones exist (SID: M6).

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
