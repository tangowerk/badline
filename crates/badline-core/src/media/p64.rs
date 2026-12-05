//! P64 flux pulse images (format specification by Benjamin 'BeRo' Rosseaux).
//!
//! Layout: header "P64-1541", version (u32 = 0), flags (bit 0 write protect, bit 1
//! double sided), size and CRC32 of the chunk stream; chunks are signature (4 bytes),
//! size, CRC32 of the chunk data. `HTPx` (x = half-track index, bit 7 = side; track
//! 18 = half-track 36) holds the pulse count, the size of the range-coded data and the
//! data; `DONE` ends the file.
//!
//! The pulse data is an FPAQ0-style carry-less range coder with adaptive 12-bit
//! probabilities (shift 4, start 2048): positions (0..3 199 999, 16 MHz at 300 RPM –
//! exactly badline's angle unit) and strengths are delta-coded, each as a flag bit
//! ("changed") plus, if set, a 32-bit value coded byte by byte (little-endian),
//! MSB first, with the previous byte of the same model as context. Every `HTPx`
//! chunk starts with fresh models and a fresh coder.
//!
//! Strength: 0xFFFFFFFF always triggers, 0 never. Import keeps every pulse with a
//! non-zero strength as a full transition (weak pulses are not modelled; verify
//! with images that use them). Export writes strength 0xFFFFFFFF.

use super::{Disk, FluxTrack, HALF_TRACKS, REV, speed_zone};

pub const SIGNATURE: &[u8] = b"P64-1541";

const FLAG_WRITE_PROTECT: u32 = 1;
const FLAG_DOUBLE_SIDED: u32 = 2;

/// CRC-32 (IEEE 802.3, reflected, init/xorout 0xFFFFFFFF).
fn crc32(data: &[u8]) -> u32 {
    let mut crc = !0u32;
    for &b in data {
        crc ^= b as u32;
        for _ in 0..8 {
            crc = (crc >> 1) ^ (0xEDB8_8320 & (crc & 1).wrapping_neg());
        }
    }
    !crc
}

fn u32_at(d: &[u8], o: usize) -> Result<u32, String> {
    d.get(o..o + 4)
        .map(|b| u32::from_le_bytes(b.try_into().unwrap()))
        .ok_or_else(|| "P64 truncated".to_string())
}

/// Model indices: 4 byte models each for position and strength, two flag models.
const M_POS: usize = 0;
const M_STR: usize = 4;
const M_POS_FLAG: usize = 8;
const M_STR_FLAG: usize = 9;
const MODELS: usize = 10;

/// Adaptive probabilities + per-model state (previous byte / previous flag).
struct Models {
    prob: Vec<Vec<u16>>,
    state: [u32; MODELS],
}

impl Models {
    fn new() -> Self {
        let prob = (0..MODELS)
            .map(|m| vec![2048; if m < M_POS_FLAG { 65536 } else { 2 }])
            .collect();
        Models {
            prob,
            state: [0; MODELS],
        }
    }
}

/// Probability update shared by encoder and decoder (shift 4).
#[inline]
fn adapt(p: &mut u16, bit: bool) {
    if bit {
        *p += (0xFFF - *p) >> 4;
    } else {
        *p -= *p >> 4;
    }
}

struct Decoder<'a> {
    data: &'a [u8],
    pos: usize,
    low: u32,
    high: u32,
    code: u32,
}

impl<'a> Decoder<'a> {
    fn new(data: &'a [u8]) -> Self {
        let mut d = Decoder {
            data,
            pos: 0,
            low: 0,
            high: !0,
            code: 0,
        };
        for _ in 0..4 {
            d.code = (d.code << 8) | d.byte() as u32;
        }
        d
    }

    fn byte(&mut self) -> u8 {
        let b = self.data.get(self.pos).copied().unwrap_or(0);
        self.pos += 1;
        b
    }

    fn bit(&mut self, p: &mut u16) -> bool {
        let mid = self.low + ((self.high - self.low) >> 12) * *p as u32;
        let bit = self.code <= mid;
        adapt(p, bit);
        if bit {
            self.high = mid;
        } else {
            self.low = mid + 1;
        }
        while (self.low ^ self.high) & 0xFF00_0000 == 0 {
            self.low <<= 8;
            self.high = (self.high << 8) | 0xFF;
            self.code = (self.code << 8) | self.byte() as u32;
        }
        bit
    }

    fn flag(&mut self, m: &mut Models, model: usize) -> bool {
        let s = m.state[model] as usize;
        let b = self.bit(&mut m.prob[model][s]);
        m.state[model] = b as u32;
        b
    }

    fn dword(&mut self, m: &mut Models, model: usize) -> u32 {
        let mut v = 0u32;
        for i in 0..4 {
            let mut ctx = 1u32;
            for _ in 0..8 {
                let idx = (((m.state[model + i] << 8) | ctx) & 0xFFFF) as usize;
                ctx = (ctx << 1) | self.bit(&mut m.prob[model + i][idx]) as u32;
            }
            let byte = ctx & 0xFF;
            m.state[model + i] = byte;
            v |= byte << (8 * i);
        }
        v
    }
}

struct Encoder {
    out: Vec<u8>,
    low: u32,
    high: u32,
}

impl Encoder {
    fn bit(&mut self, p: &mut u16, bit: bool) {
        let mid = self.low + ((self.high - self.low) >> 12) * *p as u32;
        adapt(p, bit);
        if bit {
            self.high = mid;
        } else {
            self.low = mid + 1;
        }
        while (self.low ^ self.high) & 0xFF00_0000 == 0 {
            self.out.push((self.high >> 24) as u8);
            self.low <<= 8;
            self.high = (self.high << 8) | 0xFF;
        }
    }

    fn flag(&mut self, m: &mut Models, model: usize, b: bool) {
        let s = m.state[model] as usize;
        self.bit(&mut m.prob[model][s], b);
        m.state[model] = b as u32;
    }

    fn dword(&mut self, m: &mut Models, model: usize, v: u32) {
        for i in 0..4 {
            let byte = (v >> (8 * i)) & 0xFF;
            let mut ctx = 1u32;
            for k in (0..8).rev() {
                let b = (byte >> k) & 1 != 0;
                let idx = (((m.state[model + i] << 8) | ctx) & 0xFFFF) as usize;
                self.bit(&mut m.prob[model + i][idx], b);
                ctx = (ctx << 1) | b as u32;
            }
            m.state[model + i] = byte;
        }
    }

    fn flush(mut self) -> Vec<u8> {
        for _ in 0..4 {
            self.out.push((self.high >> 24) as u8);
            self.high <<= 8;
        }
        self.out
    }
}

/// Decode `count` pulses (position, strength) of one `HTPx` chunk.
fn decode_pulses(data: &[u8], count: usize) -> Vec<(u32, u32)> {
    let mut m = Models::new();
    let mut d = Decoder::new(data);
    let (mut last_pos, mut delta, mut strength) = (0u32, 0u32, 0u32);
    let mut out = Vec::with_capacity(count);
    for _ in 0..count {
        if d.flag(&mut m, M_POS_FLAG) {
            delta = d.dword(&mut m, M_POS);
            if delta == 0 {
                break; // end marker
            }
        }
        last_pos = last_pos.wrapping_add(delta);
        if d.flag(&mut m, M_STR_FLAG) {
            strength = strength.wrapping_add(d.dword(&mut m, M_STR));
        }
        out.push((last_pos, strength));
    }
    out
}

/// Encode pulses (strictly increasing positions) including the end marker.
fn encode_pulses(pulses: &[(u32, u32)]) -> Vec<u8> {
    let mut m = Models::new();
    let mut e = Encoder {
        out: Vec::new(),
        low: 0,
        high: !0,
    };
    let (mut last_pos, mut prev_delta, mut last_str) = (0u32, 0u32, 0u32);
    for &(pos, strength) in pulses {
        let delta = pos.wrapping_sub(last_pos);
        if delta != prev_delta {
            prev_delta = delta;
            e.flag(&mut m, M_POS_FLAG, true);
            e.dword(&mut m, M_POS, delta);
        } else {
            e.flag(&mut m, M_POS_FLAG, false);
        }
        last_pos = pos;
        if strength != last_str {
            e.flag(&mut m, M_STR_FLAG, true);
            e.dword(&mut m, M_STR, strength.wrapping_sub(last_str));
        } else {
            e.flag(&mut m, M_STR_FLAG, false);
        }
        last_str = strength;
    }
    e.flag(&mut m, M_POS_FLAG, true);
    e.dword(&mut m, M_POS, 0);
    e.flush()
}

/// Parse a P64 image (side 0).
pub fn parse(data: &[u8]) -> Result<Disk, String> {
    if !data.starts_with(SIGNATURE) || data.len() < 24 {
        return Err("not a P64 image".into());
    }
    let version = u32_at(data, 8)?;
    if version != 0 {
        return Err(format!("P64 version {version} not supported"));
    }
    let flags = u32_at(data, 12)?;
    let size = u32_at(data, 16)? as usize;
    let stream = data.get(24..24 + size).ok_or("P64 truncated")?;
    if crc32(stream) != u32_at(data, 20)? {
        return Err("P64 checksum mismatch".into());
    }
    let mut disk = Disk::blank();
    disk.write_protect = flags & FLAG_WRITE_PROTECT != 0;
    let mut o = 0;
    while o + 12 <= stream.len() {
        let sig = &stream[o..o + 4];
        let len = u32_at(stream, o + 4)? as usize;
        let chunk = stream
            .get(o + 12..o + 12 + len)
            .ok_or("P64 chunk out of range")?;
        if crc32(chunk) != u32_at(stream, o + 8)? {
            return Err(format!(
                "P64 chunk {} checksum mismatch",
                String::from_utf8_lossy(sig)
            ));
        }
        o += 12 + len;
        if sig == b"DONE" {
            break;
        }
        if &sig[..3] != b"HTP" || sig[3] & 0x80 != 0 {
            continue; // unknown chunk or side 1
        }
        // Our index 0 = track 1 = P64 half-track 2.
        let Some(half) = (sig[3] as usize).checked_sub(2) else {
            continue;
        };
        if half >= HALF_TRACKS {
            continue;
        }
        let count = u32_at(chunk, 0)? as usize;
        let coded_len = u32_at(chunk, 4)? as usize;
        let coded = chunk
            .get(8..8 + coded_len)
            .ok_or("P64 track data truncated")?;
        let mut flux: Vec<u32> = decode_pulses(coded, count)
            .into_iter()
            .filter(|&(_, s)| s != 0)
            .map(|(p, _)| p % REV)
            .collect();
        flux.sort_unstable();
        flux.dedup();
        let zone = speed_zone((half / 2 + 1) as u8);
        disk.tracks[half] = FluxTrack {
            flux: flux.into(),
            cells: REV / (4 * (16 - zone as u32)),
        };
    }
    Ok(disk)
}

/// Serialize as P64 (side 0, every non-empty half-track, full-strength pulses).
pub fn write(disk: &Disk) -> Vec<u8> {
    let mut stream = Vec::new();
    let mut chunk = |sig: [u8; 4], body: &[u8]| {
        stream.extend_from_slice(&sig);
        stream.extend_from_slice(&(body.len() as u32).to_le_bytes());
        stream.extend_from_slice(&crc32(body).to_le_bytes());
        stream.extend_from_slice(body);
    };
    for (half, t) in disk.tracks.iter().enumerate() {
        if t.flux.is_empty() {
            continue;
        }
        let pulses: Vec<(u32, u32)> = t.flux.iter().map(|&a| (a, !0)).collect();
        let coded = encode_pulses(&pulses);
        let mut body = Vec::with_capacity(8 + coded.len());
        body.extend_from_slice(&(pulses.len() as u32).to_le_bytes());
        body.extend_from_slice(&(coded.len() as u32).to_le_bytes());
        body.extend_from_slice(&coded);
        chunk([b'H', b'T', b'P', (half + 2) as u8], &body);
    }
    chunk(*b"DONE", &[]);
    let mut out = SIGNATURE.to_vec();
    out.extend_from_slice(&0u32.to_le_bytes());
    let flags = if disk.write_protect {
        FLAG_WRITE_PROTECT
    } else {
        0
    };
    debug_assert_eq!(flags & FLAG_DOUBLE_SIDED, 0);
    out.extend_from_slice(&flags.to_le_bytes());
    out.extend_from_slice(&(stream.len() as u32).to_le_bytes());
    out.extend_from_slice(&crc32(&stream).to_le_bytes());
    out.extend_from_slice(&stream);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crc32_check_value() {
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
    }

    #[test]
    fn pulses_round_trip() {
        let mut pulses = Vec::new();
        let mut a = 17u32;
        let mut s = 0x1234_5678u32;
        for i in 0..5000u32 {
            a += 50 + (i * 7919) % 300;
            if i % 13 == 0 {
                s = s.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            }
            pulses.push((a, s));
        }
        let coded = encode_pulses(&pulses);
        assert_eq!(decode_pulses(&coded, pulses.len()), pulses);
    }

    #[test]
    fn disk_round_trip() {
        let d64 = crate::media::d64::build("P64", b"64", &[("A", &[1, 8, 42])]).unwrap();
        let mut disk = crate::media::d64::parse(&d64).unwrap();
        disk.write_protect = true;
        let back = parse(&write(&disk)).unwrap();
        for (a, b) in disk.tracks.iter().zip(&back.tracks) {
            assert_eq!(a.flux, b.flux);
        }
        assert!(back.write_protect);
    }
}
