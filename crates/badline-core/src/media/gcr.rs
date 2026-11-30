//! Commodore GCR: 4 data bits → 5 code bits (no more than two 0 bits in a row).

const ENC: [u8; 16] = [
    0x0A, 0x0B, 0x12, 0x13, 0x0E, 0x0F, 0x16, 0x17, 0x09, 0x19, 0x1A, 0x1B, 0x0D, 0x1D, 0x1E, 0x15,
];

/// 5-bit code → nibble, `None` for invalid codes.
pub fn decode_quintet(code: u8) -> Option<u8> {
    ENC.iter().position(|&c| c == code & 0x1F).map(|n| n as u8)
}

/// Appends bits to a byte vector, MSB first.
#[derive(Default)]
pub struct BitWriter {
    pub data: Vec<u8>,
    acc: u64,
    n: u32,
}

impl BitWriter {
    pub fn push(&mut self, value: u64, bits: u32) {
        self.acc = (self.acc << bits) | (value & ((1 << bits) - 1));
        self.n += bits;
        while self.n >= 8 {
            self.n -= 8;
            self.data.push((self.acc >> self.n) as u8);
        }
    }

    /// Raw bytes (not GCR-encoded): syncs and gaps.
    pub fn raw(&mut self, byte: u8, count: usize) {
        for _ in 0..count {
            self.push(byte as u64, 8);
        }
    }

    /// GCR-encode bytes (4 → 5 bytes per group).
    pub fn gcr(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.push(ENC[(b >> 4) as usize] as u64, 5);
            self.push(ENC[(b & 15) as usize] as u64, 5);
        }
    }

    pub fn len(&self) -> usize {
        self.data.len()
    }

    pub fn is_empty(&self) -> bool {
        self.data.is_empty() && self.n == 0
    }
}

/// Decode GCR bytes (a multiple of 5) into data bytes; `None` on an invalid code.
pub fn decode(gcr: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(gcr.len() * 4 / 5);
    for g in gcr.chunks(5) {
        let mut v = 0u64;
        for &b in g {
            v = (v << 8) | b as u64;
        }
        v <<= 8 * (5 - g.len()) as u64;
        for i in 0..(g.len() * 8 / 10) {
            let hi = decode_quintet((v >> (35 - i * 10)) as u8)?;
            let lo = decode_quintet((v >> (30 - i * 10)) as u8)?;
            out.push(hi << 4 | lo);
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip() {
        let data: Vec<u8> = (0..=255).collect();
        let mut w = BitWriter::default();
        w.gcr(&data);
        assert_eq!(w.len(), 320);
        assert_eq!(decode(&w.data).unwrap(), data);
        // $08 header id → 01010 01001
        let mut w = BitWriter::default();
        w.gcr(&[0x08, 0, 0, 0]);
        assert_eq!(w.data[0], 0b0101_0010);
    }
}
