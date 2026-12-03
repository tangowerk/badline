//! NIB / NBZ: raw 1541 track reads as made by MNIB/nibtools.
//!
//! Layout: 256-byte header – "MNIB-1541-RAW", version (3), two reserved bytes, then
//! from offset $10 pairs of (half-track number, density) ending at a zero half-track
//! (half-track 2 = track 1). The density byte holds the speed zone in bits 0-1; bit 6
//! marks a track without sync and bit 7 a "killer" track of sync only (hints only –
//! the importer looks at the data). Each listed track follows as $2000 bytes from
//! offset $100 in table order: what the drive's GCR shift register delivered, byte by
//! byte, for more than one revolution. Bytes are aligned to the end of each sync, as
//! the 1541 aligns them, so a sync is stored as whole $FF bytes.
//!
//! Import finds the revolution: the byte period with the best self-match (bit period
//! for tracks without sync, where the drive never realigns), then cuts one revolution
//! that starts at buffer offset 0 – the dump's own angle, which keeps track-to-track
//! alignment if the dumper preserved it. Bytes before the first sync (possibly read
//! before the shift register was aligned) are taken from the second revolution.
//! The revolution becomes one bit cell per bit, evenly spread over a turn.
//!
//! NBZ is a NIB compressed with Marcus Geelnard's LZ77 scheme (from the Basic
//! Compression Library, zlib licence – format: first byte = marker; marker + 0 =
//! literal marker; marker + length + offset (7-bit groups, MSB first, high bit =
//! more) = copy). No header of its own.

use super::{Disk, FluxTrack, HALF_TRACKS, Track, track_bytes};

pub const SIGNATURE: &[u8] = b"MNIB-1541-RAW";

const HEADER: usize = 0x100;
const TRACK_LEN: usize = 0x2000;
const TABLE: usize = 0x10;
const VERSION: u8 = 3;
/// Most bytes a NIB can decompress to (header + 120 table entries).
const MAX_NIB: usize = HEADER + (HEADER - TABLE) / 2 * TRACK_LEN;

/// Parse a NIB image.
pub fn parse(data: &[u8]) -> Result<Disk, String> {
    if !data.starts_with(SIGNATURE) || data.len() < HEADER {
        return Err("not a NIB image".into());
    }
    let mut disk = Disk::blank();
    for (i, &[ht, dens]) in data[TABLE..HEADER].as_chunks::<2>().0.iter().enumerate() {
        let ht = ht as usize;
        if ht == 0 {
            break;
        }
        if !(2..HALF_TRACKS + 2).contains(&ht) {
            continue;
        }
        let off = HEADER + i * TRACK_LEN;
        let raw = data
            .get(off..off + TRACK_LEN)
            .ok_or_else(|| format!("NIB truncated at half-track {ht}"))?;
        disk.tracks[ht - 2] = FluxTrack::from_cells(&revolution(raw, dens));
    }
    Ok(disk)
}

/// Decompress an NBZ and parse the NIB inside.
pub fn parse_nbz(data: &[u8]) -> Result<Disk, String> {
    let nib = unlz(data).ok_or("not an NBZ image")?;
    parse(&nib)
}

/// True if `data` decompresses to something starting with the NIB signature.
pub fn is_nbz(data: &[u8]) -> bool {
    unlz_limit(data, SIGNATURE.len()).is_some_and(|d| d.starts_with(SIGNATURE))
}

/// One revolution out of a raw track read.
fn revolution(raw: &[u8], dens: u8) -> Track {
    let cap = track_bytes(dens & 3);
    if raw.iter().all(|&b| b == 0) {
        return Track::default();
    }
    if raw.iter().all(|&b| b == raw[0]) {
        return Track::from_bytes(vec![raw[0]; cap]);
    }
    // Candidate periods; every candidate is scored on the same window (a window
    // that shrinks with the period lets long periods win by chance in a gap).
    let lo = cap * 85 / 100;
    let hi = (cap * 112 / 100).min(TRACK_LEN - 256);
    if let Some(s0) = first_sync(raw).filter(|&s0| s0 + hi + 128 <= TRACK_LEN) {
        let w = TRACK_LEN - hi - s0;
        let (p, score) = best_period(lo, hi, cap, |p| {
            let m = (s0..s0 + w).filter(|&i| raw[i] == raw[i + p]).count();
            (m, w)
        });
        if score >= 0.9 {
            let mut data: Vec<u8> = (0..p)
                .map(|i| if i < s0 { raw[i + p] } else { raw[i] })
                .collect();
            let at = longest_run(&data);
            data.rotate_left(at);
            let data = resize_syncs(&data, SYNC_LOSS as isize);
            return Track::from_bytes(data);
        }
    }
    // No sync (or no byte period): the shift register was never realigned, so the
    // period may be any number of bits.
    let bits = BitView(raw);
    let words = (TRACK_LEN - hi) * 8 / 64;
    let (p, _) = best_period(lo * 8, hi * 8, cap * 8, |p| {
        let m: u32 = (0..words)
            .map(|w| 64 - (bits.word(w * 64) ^ bits.word(w * 64 + p)).count_ones())
            .sum();
        (m as usize, words * 64)
    });
    let mut data = vec![0u8; p.div_ceil(8)];
    for i in 0..p {
        if bits.bit(i) {
            data[i >> 3] |= 0x80 >> (i & 7);
        }
    }
    Track {
        data,
        bits: p as u32,
    }
}

/// Start of the longest run of one byte value in a circular track. Equally long runs
/// are decided by the lexicographically smallest rotation, so the choice does not
/// depend on where the dump started (a NIB export re-imports to the same track).
fn longest_run(data: &[u8]) -> usize {
    let n = data.len();
    // Start scanning at a run boundary so no run is split by the wrap.
    let Some(b0) = (0..n).find(|&i| data[i] != data[(i + n - 1) % n]) else {
        return 0;
    };
    let mut runs = Vec::new();
    let (mut start, mut len) = (b0, 0);
    for k in 0..n {
        let i = (b0 + k) % n;
        if data[i] == data[start] {
            len += 1;
        } else {
            runs.push((start, len));
            (start, len) = (i, 1);
        }
    }
    runs.push((start, len));
    let max = runs.iter().map(|r| r.1).max().unwrap_or(0);
    let rot = |s: usize| data[s..].iter().chain(&data[..s]);
    runs.iter()
        .filter(|r| r.1 == max)
        .map(|r| r.0)
        .min_by(|&a, &b| rot(a).cmp(rot(b)))
        .unwrap_or(0)
}

/// Sync bytes a NIB dump shows fewer than the disk holds, per sync of two or more
/// $FF bytes: a DOS sync (5 bytes) is dumped as 2-3 $FF, and Color Me's sync-length
/// check (three syncs measured at 13-17, 23-27 and 33-37 byte times) only passes
/// with 4 more per sync than its dump shows (3 is one short on the longest). Import
/// adds them, export takes them off again (verify against real dumps).
const SYNC_LOSS: usize = 4;

/// Lengthen (`by` > 0) or shorten every run of two or more $FF bytes by `by` bytes;
/// shortening keeps at least two.
fn resize_syncs(data: &[u8], by: isize) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len() + 64);
    let mut i = 0;
    while i < data.len() {
        let j = i + data[i..].iter().take_while(|&&b| b == 0xFF).count();
        if j - i >= 2 {
            let n = ((j - i) as isize + by).max(2) as usize;
            out.extend(std::iter::repeat_n(0xFF, n));
            i = j;
        } else {
            out.push(data[i]);
            i += 1;
        }
    }
    out
}

/// Start of the first sync (two $FF bytes in a row).
fn first_sync(raw: &[u8]) -> Option<usize> {
    raw.windows(2).position(|w| w == [0xFF, 0xFF])
}

/// The period in `lo..=hi` with the best match fraction (`score(p)` = matches,
/// compared); ties go to the period closest to the nominal `cap`.
fn best_period(
    lo: usize,
    hi: usize,
    cap: usize,
    score: impl Fn(usize) -> (usize, usize),
) -> (usize, f64) {
    let mut best = (cap.clamp(lo, hi), -1.0f64);
    for p in lo..=hi {
        let (m, n) = score(p);
        if n == 0 {
            continue;
        }
        let f = m as f64 / n as f64;
        let closer = p.abs_diff(cap) < best.0.abs_diff(cap);
        if f > best.1 + 1e-12 || ((f - best.1).abs() <= 1e-12 && closer) {
            best = (p, f);
        }
    }
    best
}

struct BitView<'a>(&'a [u8]);

impl BitView<'_> {
    fn bit(&self, i: usize) -> bool {
        self.0[i >> 3] & (0x80 >> (i & 7)) != 0
    }

    /// 64 bits from bit `i` on, MSB first (zeros past the end).
    fn word(&self, i: usize) -> u64 {
        let (b, s) = (i >> 3, i & 7);
        let mut w = 0u64;
        for k in 0..9 {
            w = (w << 8) | self.0.get(b + k).copied().unwrap_or(0) as u64;
        }
        // 72 bits loaded: drop the top `s` bits and the low 8 − s bits.
        ((w as u128) << s >> 8) as u64
    }
}

/// What a 1541 reading `t` from a sync on would deliver: bytes assembled from the
/// bit stream, realigned after every sync (≥ 10 one bits followed by a zero – the
/// partial byte before the zero is dropped), `n` bytes, wrapping around the track.
fn drive_read(t: &Track, n: usize) -> Vec<u8> {
    let bits = t.bits as usize;
    // Start at the first bit after a sync, if the track has one.
    let start = sync_ends(t).first().copied().unwrap_or(0);
    let mut out = Vec::with_capacity(n);
    let (mut sr, mut cnt, mut ones) = (0u8, 0u32, 0u32);
    let mut i = start;
    // A track of sync only never ends a sync: emit plain bytes.
    while out.len() < n {
        let b = t.bit((i % bits) as u32);
        i += 1;
        if !b && ones >= 10 {
            sr = 0;
            cnt = 0;
        }
        ones = if b { ones + 1 } else { 0 };
        sr = (sr << 1) | b as u8;
        cnt += 1;
        if cnt == 8 {
            out.push(sr);
            cnt = 0;
        }
    }
    out
}

/// Bit indices right after each sync (≥ 10 ones, then a zero) of a circular track.
fn sync_ends(t: &Track) -> Vec<usize> {
    let bits = t.bits as usize;
    // Count the ones that wrap into bit 0 so a sync across the end is seen.
    let mut ones = (0..bits).rev().take_while(|&i| t.bit(i as u32)).count();
    if ones == bits {
        return Vec::new();
    }
    let mut ends = Vec::new();
    for i in 0..bits {
        if t.bit(i as u32) {
            ones += 1;
        } else {
            if ones >= 10 {
                ends.push(i);
            }
            ones = 0;
        }
    }
    ends
}

/// Serialize as NIB (version 3): every half-track with flux, read like a 1541 would
/// from its own bit stream, $2000 bytes each.
pub fn write(disk: &Disk) -> Vec<u8> {
    let mut out = vec![0u8; HEADER];
    out[..SIGNATURE.len()].copy_from_slice(SIGNATURE);
    out[SIGNATURE.len()] = VERSION;
    let mut entry = 0;
    for (i, ft) in disk.tracks.iter().enumerate() {
        if ft.flux.is_empty() {
            continue;
        }
        let t = ft.to_bits(0, false);
        out[TABLE + 2 * entry] = (i + 2) as u8;
        let mut dens = ft.zone();
        if sync_ends(&t).is_empty() {
            dens |= if t.data.iter().all(|&b| b == 0xFF) {
                0x80
            } else {
                0x40
            };
        }
        out[TABLE + 2 * entry + 1] = dens;
        entry += 1;
        // Dumpers show syncs shorter than they are (see `SYNC_LOSS`).
        let mut bytes = resize_syncs(&drive_read(&t, 2 * TRACK_LEN), -(SYNC_LOSS as isize));
        bytes.truncate(TRACK_LEN);
        out.extend_from_slice(&bytes);
    }
    out
}

/// Serialize as NBZ (LZ77-compressed NIB).
pub fn write_nbz(disk: &Disk) -> Vec<u8> {
    lz(&write(disk))
}

/// LZ77 decompression (see the module docs); `None` on malformed input.
pub fn unlz(data: &[u8]) -> Option<Vec<u8>> {
    unlz_limit(data, MAX_NIB)
}

/// Decompress at most `limit` bytes (stops early once reached).
fn unlz_limit(data: &[u8], limit: usize) -> Option<Vec<u8>> {
    let (&marker, mut rest) = data.split_first()?;
    let mut out = Vec::new();
    fn var(rest: &mut &[u8]) -> Option<usize> {
        let mut y = 0usize;
        loop {
            let (&b, r) = rest.split_first()?;
            *rest = r;
            y = y.checked_mul(128)? | (b & 0x7F) as usize;
            if b & 0x80 == 0 {
                return Some(y);
            }
        }
    }
    while let Some((&s, r)) = rest.split_first() {
        rest = r;
        if s != marker {
            out.push(s);
        } else if rest.first() == Some(&0) {
            out.push(marker);
            rest = &rest[1..];
        } else {
            let len = var(&mut rest)?;
            let off = var(&mut rest)?;
            if off == 0 || off > out.len() || out.len() + len > MAX_NIB {
                return None;
            }
            for _ in 0..len {
                out.push(out[out.len() - off]);
            }
        }
        if out.len() >= limit {
            break;
        }
    }
    Some(out)
}

/// LZ77 compression in the same format (greedy, hash chains of 3-byte prefixes).
pub fn lz(data: &[u8]) -> Vec<u8> {
    let mut hist = [0usize; 256];
    for &b in data {
        hist[b as usize] += 1;
    }
    let marker = (0..256).min_by_key(|&b| hist[b]).unwrap() as u8;
    let mut out = vec![marker];
    fn put_var(out: &mut Vec<u8>, x: usize) {
        let mut groups = vec![(x & 0x7F) as u8];
        let mut y = x >> 7;
        while y > 0 {
            groups.push((y & 0x7F) as u8 | 0x80);
            y >>= 7;
        }
        out.extend(groups.iter().rev());
    }
    const WINDOW: usize = 1 << 16;
    const CHAIN: usize = 64;
    let mut head = vec![usize::MAX; 1 << 16];
    let mut prev = vec![usize::MAX; data.len()];
    let hash = |i: usize| {
        ((data[i] as usize) << 8 ^ (data[i + 1] as usize) << 4 ^ data[i + 2] as usize) & 0xFFFF
    };
    let mut i = 0;
    let insert = |i: usize, head: &mut Vec<usize>, prev: &mut Vec<usize>| {
        if i + 2 < data.len() {
            let h = hash(i);
            prev[i] = head[h];
            head[h] = i;
        }
    };
    while i < data.len() {
        let (mut best_len, mut best_off) = (0, 0);
        if i + 2 < data.len() {
            let mut j = head[hash(i)];
            let mut steps = 0;
            while j != usize::MAX && i - j <= WINDOW && steps < CHAIN {
                let l = data[i..]
                    .iter()
                    .zip(&data[j..])
                    .take_while(|(a, b)| a == b)
                    .count();
                if l > best_len {
                    (best_len, best_off) = (l, i - j);
                }
                j = prev[j];
                steps += 1;
            }
        }
        let var_len = |x: usize| (usize::BITS - x.max(1).leading_zeros()).div_ceil(7) as usize;
        if best_len > 1 + var_len(best_len) + var_len(best_off) {
            out.push(marker);
            put_var(&mut out, best_len);
            put_var(&mut out, best_off);
            for k in i..i + best_len {
                insert(k, &mut head, &mut prev);
            }
            i += best_len;
        } else {
            out.push(data[i]);
            if data[i] == marker {
                out.push(0);
            }
            insert(i, &mut head, &mut prev);
            i += 1;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::media::d64;

    #[test]
    fn lz_round_trip() {
        let mut data: Vec<u8> = (0..5000u32).map(|i| (i * 7 % 13) as u8).collect();
        data.extend(std::iter::repeat_n(0xFF, 300));
        data.extend((0..3000u32).map(|i| (i.wrapping_mul(2654435761) >> 24) as u8));
        let c = lz(&data);
        assert!(c.len() < data.len());
        assert_eq!(unlz(&c).unwrap(), data);
        assert_eq!(unlz(&lz(&[])).unwrap(), Vec::<u8>::new());
    }

    #[test]
    fn malformed_nbz_is_rejected() {
        assert!(unlz(&[1, 1, 5, 9]).is_none());
        assert!(!is_nbz(&[0u8; 174848]));
    }

    fn standard_disk() -> Disk {
        let img = d64::build("NIB", b"NB", &[("TEST", &[1, 2, 3, 4][..])]).unwrap();
        Disk::from_image(&img).unwrap()
    }

    #[test]
    fn nib_round_trip_keeps_sectors() {
        let disk = standard_disk();
        let nib = write(&disk);
        assert_eq!(nib.len(), HEADER + 35 * TRACK_LEN);
        let back = parse(&nib).unwrap();
        assert_eq!(d64::write(&back).unwrap(), d64::write(&disk).unwrap());
        // A second pass is stable: same revolutions, same cells.
        assert_eq!(parse(&write(&back)).unwrap(), back);
        let nbz = write_nbz(&disk);
        assert!(is_nbz(&nbz));
        assert_eq!(Disk::from_image(&nbz).unwrap(), back);
    }

    #[test]
    fn syncs_get_back_what_the_dump_lost() {
        let dump = [
            &[0x55u8, 0xFF, 0x52][..],
            &[0xFF; 13],
            &[0x6C],
            &[0xFF; 31],
            &[0x4D],
        ]
        .concat();
        let disk = resize_syncs(&dump, SYNC_LOSS as isize);
        // A lone $FF is data, not a sync.
        let runs: Vec<usize> = disk
            .split(|&b| b != 0xFF)
            .map(<[u8]>::len)
            .filter(|&n| n > 0)
            .collect();
        assert_eq!(runs, [1, 13 + SYNC_LOSS, 31 + SYNC_LOSS]);
        assert_eq!(resize_syncs(&disk, -(SYNC_LOSS as isize)), dump);
    }

    #[test]
    fn period_of_a_track_without_sync() {
        // 6301 bits of pseudo-random data without any sync, read for $2000 bytes.
        let bits = 6301 * 8 + 3;
        let mut t = Track {
            data: vec![0; (bits as usize).div_ceil(8)],
            bits,
        };
        let mut x = 0x1234_5678u32;
        for i in 0..bits {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            // No run of ten ones: force a 0 every 8 bits.
            if x & 1 == 1 && i % 8 != 7 && i != bits - 1 {
                t.data[(i >> 3) as usize] |= 0x80 >> (i & 7);
            }
        }
        let raw = drive_read(&t, TRACK_LEN);
        let rev = revolution(&raw, 0);
        assert_eq!(rev.bits, bits);
        assert_eq!(rev, t);
    }
}
