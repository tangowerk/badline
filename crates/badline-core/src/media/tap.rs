//! TAP images (`C64-TAPE-RAW`): datasette pulse streams, versions 0, 1 and 2.
//!
//! A pulse is the time between two read pulses of the datasette (one full wave of
//! the recorded signal), stored in units of 8 machine cycles. Version 0 stores 0 for
//! any pulse that does not fit a byte; version 1 follows a 0 with the exact length in
//! cycles (24 bits, little endian); version 2 (C16/Plus4 half waves) stores every
//! half wave on its own – two consecutive entries make one pulse here.
//!
//! Pulses are kept in machine cycles of the image's own clock ([`Tap::clock_hz`]); the
//! datasette converts them to C64 PAL cycles on playback.

/// File signature.
pub const MAGIC: &[u8; 12] = b"C64-TAPE-RAW";
/// Header size.
pub const HEADER: usize = 20;
/// Length of a version-0 overflow entry (the format has no length for it, verify).
pub const V0_OVERFLOW_CYCLES: u32 = 20_000;

/// PAL and NTSC CPU clocks (Hz) for the TAP video-standard byte.
pub const PAL_HZ: u32 = 985_248;
pub const NTSC_HZ: u32 = 1_022_727;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Tap {
    /// Format version (0, 1 or 2) of the source image; images we write are version 1.
    pub version: u8,
    /// Machine byte (0 = C64, 1 = VIC-20, 2 = C16/Plus4, 3 = PET, …).
    pub machine: u8,
    /// Video standard byte (0 = PAL, 1 = NTSC, 2 = old NTSC, 3 = PALN).
    pub video: u8,
    /// Pulse lengths in machine cycles of [`Tap::clock_hz`] (never 0).
    pub pulses: Vec<u32>,
}

impl Tap {
    /// An empty C64 PAL tape.
    pub fn blank() -> Self {
        Tap {
            version: 1,
            machine: 0,
            video: 0,
            pulses: Vec::new(),
        }
    }

    /// CPU clock the pulse lengths are counted in.
    pub fn clock_hz(&self) -> u32 {
        match self.video {
            1 | 2 => NTSC_HZ,
            _ => PAL_HZ,
        }
    }

    /// Total length in cycles of [`Tap::clock_hz`].
    pub fn cycles(&self) -> u64 {
        self.pulses.iter().map(|&p| p as u64).sum()
    }

    pub fn parse(data: &[u8]) -> Result<Tap, String> {
        if data.len() < HEADER || &data[..12] != MAGIC {
            return Err("not a TAP image (missing C64-TAPE-RAW signature)".into());
        }
        let version = data[12];
        if version > 2 {
            return Err(format!("unsupported TAP version {version}"));
        }
        let size = u32::from_le_bytes([data[16], data[17], data[18], data[19]]) as usize;
        // Some tools write a wrong size: take what is there.
        let body = &data[HEADER..(HEADER + size).min(data.len())];
        let body = if size == 0 { &data[HEADER..] } else { body };
        let mut raw = Vec::with_capacity(body.len());
        let mut i = 0;
        while i < body.len() {
            let b = body[i];
            i += 1;
            if b != 0 {
                raw.push(b as u32 * 8);
            } else if version == 0 {
                raw.push(V0_OVERFLOW_CYCLES);
            } else if i + 3 <= body.len() {
                let len = u32::from_le_bytes([body[i], body[i + 1], body[i + 2], 0]);
                i += 3;
                if len > 0 {
                    raw.push(len);
                }
            } else {
                // Truncated long pulse at the end of the file.
                break;
            }
        }
        let pulses = if version == 2 {
            raw.chunks(2).map(|c| c.iter().sum()).collect()
        } else {
            raw
        };
        Ok(Tap {
            version,
            machine: data[13],
            video: data[14],
            pulses,
        })
    }

    /// Serialize as version 1 (version-2 sources are written as full waves too).
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut body = Vec::with_capacity(self.pulses.len());
        for &p in &self.pulses {
            let short = (p + 4) / 8;
            if (1..=255).contains(&short) {
                body.push(short as u8);
            } else {
                body.push(0);
                // 24-bit lengths; longer pauses split into several entries.
                let mut left = p;
                loop {
                    let part = left.min(0xFF_FFFF);
                    body.extend_from_slice(&part.to_le_bytes()[..3]);
                    left -= part;
                    if left == 0 {
                        break;
                    }
                    body.push(0);
                }
            }
        }
        let mut out = Vec::with_capacity(HEADER + body.len());
        out.extend_from_slice(MAGIC);
        out.push(1);
        out.push(self.machine);
        out.push(self.video);
        out.push(0);
        out.extend_from_slice(&(body.len() as u32).to_le_bytes());
        out.extend_from_slice(&body);
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn image(version: u8, video: u8, body: &[u8]) -> Vec<u8> {
        let mut v = MAGIC.to_vec();
        v.extend_from_slice(&[version, 0, video, 0]);
        v.extend_from_slice(&(body.len() as u32).to_le_bytes());
        v.extend_from_slice(body);
        v
    }

    #[test]
    fn parses_v0_v1_v2() {
        let t = Tap::parse(&image(0, 0, &[0x30, 0, 0x2F])).unwrap();
        assert_eq!(t.pulses, vec![0x180, V0_OVERFLOW_CYCLES, 0x178]);
        let t = Tap::parse(&image(1, 0, &[0x30, 0, 0x10, 0x27, 0x00, 0x2F])).unwrap();
        assert_eq!(t.pulses, vec![0x180, 10_000, 0x178]);
        let t = Tap::parse(&image(2, 0, &[0x10, 0x20, 0x08, 0x08])).unwrap();
        assert_eq!(t.pulses, vec![0x180, 0x80]);
        assert!(Tap::parse(b"C64-TAPE-RAX\x01\0\0\0\0\0\0\0").is_err());
    }

    #[test]
    fn ntsc_clock() {
        let t = Tap::parse(&image(1, 1, &[0x30])).unwrap();
        assert_eq!(t.clock_hz(), NTSC_HZ);
    }

    #[test]
    fn v1_round_trip() {
        let t = Tap {
            version: 1,
            machine: 0,
            video: 0,
            pulses: vec![0x100, 0x7F8, 2_000_000, 0x40_000_000, 0x1A0],
        };
        let back = Tap::parse(&t.to_bytes()).unwrap();
        // The 0x40000000 pause is split into 24-bit parts.
        assert_eq!(back.pulses[..3], [0x100, 0x7F8, 2_000_000]);
        assert_eq!(back.cycles(), t.cycles());
        assert_eq!(*back.pulses.last().unwrap(), 0x1A0);
    }

    #[test]
    fn short_odd_pulses_are_rounded() {
        let t = Tap {
            version: 1,
            machine: 0,
            video: 0,
            pulses: vec![0x103, 0x105],
        };
        let back = Tap::parse(&t.to_bytes()).unwrap();
        assert_eq!(back.pulses, vec![0x100, 0x108]);
    }
}
