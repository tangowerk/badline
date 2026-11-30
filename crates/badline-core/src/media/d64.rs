//! D64: 256-byte sectors of tracks 1..=35 (or 40/42), optional error-info bytes.
//! Converted to GCR on insert with the layout of a 1541 FORMAT (verify gap lengths).

use super::gcr::BitWriter;
use super::{Disk, FluxTrack, Track, speed_zone, track_bytes};

/// Sectors on a whole track (1-based).
pub fn sectors(track: u8) -> u8 {
    match track {
        0..=17 => 21,
        18..=24 => 19,
        25..=30 => 18,
        _ => 17,
    }
}

/// Offset of track/sector in a D64 image.
pub fn offset(track: u8, sector: u8) -> usize {
    let before: usize = (1..track).map(|t| sectors(t) as usize).sum();
    (before + sector as usize) * 256
}

fn total_sectors(tracks: u8) -> usize {
    (1..=tracks).map(|t| sectors(t) as usize).sum()
}

/// Sync mark and gap lengths in bytes.
const SYNC: usize = 5;
const HEADER_GAP: usize = 9;
/// Track-to-track skew of the converted format, in tenths of a revolution per track:
/// a DOS FORMAT starts each track wherever the head lands after the step, so real
/// disks are not aligned (VICE `drive/skew` expects that for D64). The real value
/// depends on the formatting drive's timing (verify).
const SKEW_TENTHS: usize = 3;

/// Parse a D64 image of 35, 40 or 42 tracks, with or without error bytes.
pub fn parse(data: &[u8]) -> Result<Disk, String> {
    let (tracks, errors) = [35u8, 40, 42]
        .iter()
        .find_map(|&t| {
            let n = total_sectors(t);
            if data.len() == n * 256 {
                Some((t, None))
            } else if data.len() == n * 257 {
                Some((t, Some(&data[n * 256..])))
            } else {
                None
            }
        })
        .ok_or_else(|| format!("not a D64 image ({} bytes)", data.len()))?;
    let bam = offset(18, 0);
    let (id1, id2) = (data[bam + 0xA2], data[bam + 0xA3]);
    let mut disk = Disk::blank();
    for t in 1..=tracks {
        let first = offset(t, 0) / 256;
        let err = |s: u8| errors.map_or(1, |e| e[first + s as usize]);
        let cells = encode_track(t, id1, id2, err, |s| {
            let o = offset(t, s);
            &data[o..o + 256]
        });
        disk.tracks[2 * (t as usize - 1)] = FluxTrack::from_cells(&cells);
    }
    Ok(disk)
}

/// GCR-encode one track. `err(sector)` is the D64 error code (0/1 = none, 2 = header
/// not found, 3 = no sync, 4 = data block missing, 5 = data checksum, 9 = header
/// checksum, 11 = ID mismatch).
pub fn encode_track<'a>(
    track: u8,
    id1: u8,
    id2: u8,
    err: impl Fn(u8) -> u8,
    sector: impl Fn(u8) -> &'a [u8],
) -> Track {
    let n = sectors(track);
    let len = track_bytes(speed_zone(track));
    let body = SYNC + 10 + HEADER_GAP + SYNC + 325;
    let gap = (len - n as usize * body) / n as usize;
    let mut w = BitWriter::default();
    for s in 0..n {
        let e = err(s);
        let sync = if e == 3 { 0x55 } else { 0xFF };
        let (i1, i2) = if e == 11 { (!id1, !id2) } else { (id1, id2) };
        let mut cks = s ^ track ^ i1 ^ i2;
        if e == 9 {
            cks ^= 0xFF;
        }
        let hid = if e == 2 { 0x00 } else { 0x08 };
        w.raw(sync, SYNC);
        w.gcr(&[hid, cks, s, track, i2, i1, 0x0F, 0x0F]);
        w.raw(0x55, HEADER_GAP);
        w.raw(sync, SYNC);
        let d = sector(s);
        let mut block = Vec::with_capacity(260);
        block.push(if e == 4 { 0x00 } else { 0x07 });
        block.extend_from_slice(d);
        let mut dcks = d.iter().fold(0, |a, b| a ^ b);
        if e == 5 {
            dcks ^= 0xFF;
        }
        block.extend_from_slice(&[dcks, 0, 0]);
        w.gcr(&block);
        w.raw(0x55, gap);
    }
    let rest = len - w.len();
    w.raw(0x55, rest);
    let mut data = w.data;
    data.rotate_right((track as usize - 1) * len * SKEW_TENTHS / 10 % len);
    Track::from_bytes(data)
}

/// Build a 35-track D64 with the given disk name/ID and PRG files (name, contents
/// incl. load address), allocated sequentially from track 1 (skipping 18).
pub fn build(name: &str, id: &[u8; 2], files: &[(&str, &[u8])]) -> Result<Vec<u8>, String> {
    let mut img = vec![0u8; total_sectors(35) * 256];
    let mut used = vec![false; total_sectors(35)];
    let mut next = (1u8, 0u8);
    let mut alloc = || -> Result<(u8, u8), String> {
        let mut t = next.0;
        let mut s = next.1;
        loop {
            if t > 35 {
                return Err("disk full".into());
            }
            if t == 18 || s >= sectors(t) {
                t += 1;
                s = 0;
                continue;
            }
            next = (t, s + 1);
            return Ok((t, s));
        }
    };
    let pad = |dst: &mut [u8], text: &str| {
        dst.fill(0xA0);
        for (d, c) in dst
            .iter_mut()
            .zip(crate::c64::kernal::ascii_to_petscii(text))
        {
            *d = c;
        }
    };
    let dir = offset(18, 1);
    img[dir + 1] = 0xFF;
    for (i, (fname, data)) in files.iter().enumerate() {
        if i >= 8 {
            return Err("only 8 files fit the first directory sector".into());
        }
        let chunks: Vec<&[u8]> = data.chunks(254).collect();
        let mut ts = Vec::new();
        for _ in 0..chunks.len().max(1) {
            ts.push(alloc()?);
        }
        for (k, chunk) in chunks.iter().enumerate() {
            let (t, s) = ts[k];
            used[offset(t, s) / 256] = true;
            let o = offset(t, s);
            if let Some(&(nt, ns)) = ts.get(k + 1) {
                img[o] = nt;
                img[o + 1] = ns;
            } else {
                img[o + 1] = chunk.len() as u8 + 1;
            }
            img[o + 2..o + 2 + chunk.len()].copy_from_slice(chunk);
        }
        let e = dir + 32 * i;
        img[e + 2] = 0x82;
        img[e + 3] = ts[0].0;
        img[e + 4] = ts[0].1;
        pad(&mut img[e + 5..e + 0x15], fname);
        img[e + 0x1E] = ts.len() as u8;
        img[e + 0x1F] = (ts.len() >> 8) as u8;
    }
    used[offset(18, 0) / 256] = true;
    used[offset(18, 1) / 256] = true;
    let bam = offset(18, 0);
    img[bam] = 18;
    img[bam + 1] = 1;
    img[bam + 2] = 0x41;
    for t in 1..=35u8 {
        let e = bam + 4 * t as usize;
        let mut free = 0;
        for s in 0..sectors(t) {
            if !used[offset(t, s) / 256] {
                free += 1;
                img[e + 1 + (s / 8) as usize] |= 1 << (s % 8);
            }
        }
        img[e] = free;
    }
    pad(&mut img[bam + 0x90..bam + 0xAB], name);
    img[bam + 0xA2] = id[0];
    img[bam + 0xA3] = id[1];
    img[bam + 0xA4] = 0xA0;
    img[bam + 0xA5] = b'2';
    img[bam + 0xA6] = b'A';
    Ok(img)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::media::gcr::decode;

    #[test]
    fn layout_and_header() {
        assert_eq!(offset(18, 0), 0x16500);
        let mut img = vec![0u8; 174_848];
        img[0x16500 + 0xA2] = b'A';
        img[0x16500 + 0xA3] = b'B';
        img[offset(1, 0)] = 0x12;
        let disk = parse(&img).unwrap();
        assert_eq!(disk.tracks[0].cells, 7692 * 8);
        let t = disk.tracks[0].to_cells(7692 * 8);
        assert!(disk.tracks[1].flux.is_empty(), "half track empty");
        assert_eq!(&t.data[..5], &[0xFF; 5], "track 1 unskewed");
        let h = decode(&t.data[5..15]).unwrap();
        assert_eq!(h, vec![0x08, 1 ^ b'A' ^ b'B', 0, 1, b'B', b'A', 0x0F, 0x0F]);
        let d = decode(&t.data[5 + 10 + 9 + 5..][..325]).unwrap();
        assert_eq!(&d[..2], &[0x07, 0x12]);
        assert_eq!(d[257], 0x12, "checksum");
        assert_eq!(disk.tracks[2 * 34].cells, 6250 * 8);
        static ZERO: [u8; 256] = [0; 256];
        let t35 = encode_track(35, b'A', b'B', |_| 1, |_| &ZERO[..]);
        assert_eq!(
            disk.tracks[2 * 34].to_cells(t35.bits),
            t35,
            "flux round trip"
        );
    }
}
