//! CRT cartridge images (no file I/O).
//!
//! Layout (CRT format documentation, Codebase64 / Ultimate docs): a header
//! `"C64 CARTRIDGE   "`, header length (big endian), version, hardware type, EXROM
//! and GAME line levels at power-on (0 = active/low), the cartridge name; then CHIP
//! packets (`"CHIP"`, packet length, chip type, bank, load address, image size, data).
//! All multi-byte fields are big endian.

/// Signature at offset 0.
pub const SIGNATURE: &[u8; 16] = b"C64 CARTRIDGE   ";

/// What kind of memory a CHIP packet holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChipKind {
    Rom,
    Ram,
    Flash,
    Eeprom,
}

/// One CHIP packet.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Chip {
    pub kind: ChipKind,
    pub bank: u16,
    pub load: u16,
    pub data: Vec<u8>,
}

/// A parsed CRT image.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Crt {
    pub version: u16,
    /// Hardware type (0 = normal cartridge, 5 = Ocean, 32 = EasyFlash, …).
    pub hw_type: u16,
    pub hw_subtype: u8,
    /// Line levels at power-on, `true` = high (inactive).
    pub exrom: bool,
    pub game: bool,
    pub name: String,
    pub chips: Vec<Chip>,
}

fn be16(d: &[u8], i: usize) -> u16 {
    u16::from_be_bytes([d[i], d[i + 1]])
}

fn be32(d: &[u8], i: usize) -> u32 {
    u32::from_be_bytes([d[i], d[i + 1], d[i + 2], d[i + 3]])
}

impl Crt {
    pub fn parse(data: &[u8]) -> Result<Crt, String> {
        if data.len() < 0x40 || &data[..16] != SIGNATURE {
            return Err("not a CRT image (signature missing)".into());
        }
        // Some images carry a header length of $20 although the header is $40 long.
        let hlen = (be32(data, 0x10) as usize).max(0x40);
        let name_bytes = &data[0x20..0x40];
        let end = name_bytes.iter().position(|&b| b == 0).unwrap_or(32);
        let name = name_bytes[..end]
            .iter()
            .map(|&b| {
                if (0x20..0x7F).contains(&b) {
                    b as char
                } else {
                    '?'
                }
            })
            .collect::<String>()
            .trim_end()
            .to_string();
        let mut crt = Crt {
            version: be16(data, 0x14),
            hw_type: be16(data, 0x16),
            hw_subtype: data[0x1A],
            exrom: data[0x18] != 0,
            game: data[0x19] != 0,
            name,
            chips: Vec::new(),
        };
        let mut p = hlen;
        while p + 0x10 <= data.len() {
            if &data[p..p + 4] != b"CHIP" {
                return Err(format!("CHIP packet expected at offset {p:#x}"));
            }
            let plen = be32(data, p + 4) as usize;
            let kind = match be16(data, p + 8) {
                0 => ChipKind::Rom,
                1 => ChipKind::Ram,
                2 => ChipKind::Flash,
                3 => ChipKind::Eeprom,
                k => return Err(format!("unknown CHIP type {k}")),
            };
            let size = be16(data, p + 0x0E) as usize;
            let start = p + 0x10;
            if start + size > data.len() {
                return Err(format!("CHIP packet at {p:#x} is truncated"));
            }
            crt.chips.push(Chip {
                kind,
                bank: be16(data, p + 0x0A),
                load: be16(data, p + 0x0C),
                data: data[start..start + size].to_vec(),
            });
            // The packet length is authoritative; fall back to header + size if broken.
            p += if plen >= 0x10 + size {
                plen
            } else {
                0x10 + size
            };
        }
        if crt.chips.is_empty() {
            return Err("CRT image without CHIP packets".into());
        }
        Ok(crt)
    }

    /// Serialize (version 1.0 header, packets in the stored order).
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(SIGNATURE);
        out.extend_from_slice(&0x40u32.to_be_bytes());
        out.extend_from_slice(&self.version.max(0x0100).to_be_bytes());
        out.extend_from_slice(&self.hw_type.to_be_bytes());
        out.push(self.exrom as u8);
        out.push(self.game as u8);
        out.push(self.hw_subtype);
        out.extend_from_slice(&[0; 5]);
        let mut name = [0u8; 32];
        for (d, s) in name.iter_mut().zip(self.name.bytes()) {
            *d = s;
        }
        out.extend_from_slice(&name);
        for c in &self.chips {
            out.extend_from_slice(b"CHIP");
            out.extend_from_slice(&(0x10 + c.data.len() as u32).to_be_bytes());
            let kind: u16 = match c.kind {
                ChipKind::Rom => 0,
                ChipKind::Ram => 1,
                ChipKind::Flash => 2,
                ChipKind::Eeprom => 3,
            };
            out.extend_from_slice(&kind.to_be_bytes());
            out.extend_from_slice(&c.bank.to_be_bytes());
            out.extend_from_slice(&c.load.to_be_bytes());
            out.extend_from_slice(&(c.data.len() as u16).to_be_bytes());
            out.extend_from_slice(&c.data);
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    pub fn sample() -> Crt {
        Crt {
            version: 0x0100,
            hw_type: 5,
            hw_subtype: 0,
            exrom: false,
            game: true,
            name: "TEST CART".into(),
            chips: (0..4)
                .map(|b| Chip {
                    kind: ChipKind::Rom,
                    bank: b,
                    load: 0x8000,
                    data: vec![b as u8; 0x2000],
                })
                .collect(),
        }
    }

    #[test]
    fn round_trip() {
        let c = sample();
        let bytes = c.to_bytes();
        assert_eq!(&bytes[..16], SIGNATURE);
        assert_eq!(Crt::parse(&bytes).unwrap(), c);
    }

    #[test]
    fn rejects_garbage() {
        assert!(Crt::parse(b"hello").is_err());
        let mut b = sample().to_bytes();
        b.truncate(0x40 + 0x10 + 100);
        assert!(Crt::parse(&b).is_err());
    }
}
