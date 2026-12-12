//! SCP (SuperCard Pro) flux images: per track the flux transition times of one or
//! more revolutions in 25 ns ticks.
//!
//! Layout (SCP image specification): 16-byte header ("SCP", version, disk type,
//! revolutions, start/end track, flags, cell width, heads, resolution, checksum),
//! a table of 168 track offsets, then per track "TRK" + track number and per
//! revolution (index time, flux count, data offset), the flux data as big-endian
//! 16-bit gaps (0 = add 65536 to the next value). The checksum is the byte sum from
//! offset 0x10 to the end.
//!
//! Track numbering for the 1541: entries are interleaved by head (index = cylinder ·
//! 2 + head), side 0 only. With the 96 TPI flag a cylinder is a half-track (that is
//! how badline writes them: all 84 half-track positions), else a whole track –
//! unless the sector headers at cylinder 2 say track 3 (a 48 TPI drive captured
//! with the flag set, as `gw read --tracks c=0-83` does; checked with real
//! Greaseweazle captures, M54).
//!
//! Angles are 16 MHz ticks (62.5 ns) at 300 RPM, SCP ticks are 25 ns: export maps the
//! absolute angle `a` to `round(2.5·a)`, import maps back with `round(0.4·t)` scaled
//! by the revolution's index time, so badline → SCP → badline is lossless. Import
//! takes the first revolution of each track (verify for real captures: a later,
//! better one may be preferable).

use super::d64::read_sectors;
use super::{Disk, FluxTrack, HALF_TRACKS, speed_zone};

pub const SIGNATURE: &[u8] = b"SCP";

/// Track offset entries in the header.
const TRACKS: usize = 168;
const HEADER: usize = 0x10 + 4 * TRACKS;
const FLAG_INDEX: u8 = 0x01;
const FLAG_96TPI: u8 = 0x02;
/// 25 ns ticks per revolution at 300 RPM.
const TICKS_PER_REV: u64 = 8_000_000;

fn u32_at(d: &[u8], o: usize) -> Result<u32, String> {
    d.get(o..o + 4)
        .map(|b| u32::from_le_bytes(b.try_into().unwrap()))
        .ok_or_else(|| "SCP truncated".to_string())
}

/// Parse an SCP image (first revolution of each track).
pub fn parse(data: &[u8]) -> Result<Disk, String> {
    if !data.starts_with(SIGNATURE) || data.len() < HEADER {
        return Err("not an SCP image".into());
    }
    let flags = data[8];
    let cell_width = data[9];
    let heads = data[10];
    let resolution = data[11] as u64;
    if cell_width != 0 && cell_width != 16 {
        return Err(format!("SCP: {cell_width}-bit flux cells not supported"));
    }
    if heads == 2 {
        return Err("SCP image of side 1 only".into());
    }
    let ns_per_tick = 25 * (resolution + 1);
    let offsets: Vec<u32> = (0..TRACKS)
        .map(|i| u32_at(data, 0x10 + 4 * i))
        .collect::<Result<_, _>>()?;
    // Single-sided images are usually interleaved (odd entries empty); some tools
    // number them consecutively.
    let consecutive = heads == 1 && offsets.iter().skip(1).step_by(2).any(|&o| o != 0);
    // Revolutions per cylinder: (cylinder, transition times in ns, revolution in ns).
    let mut revs: Vec<(usize, Vec<u64>, u64)> = Vec::new();
    for (i, &off) in offsets.iter().enumerate() {
        if off == 0 {
            continue;
        }
        let cyl = if consecutive {
            i
        } else if i % 2 == 0 {
            i / 2
        } else {
            continue; // side 1
        };
        if cyl >= HALF_TRACKS {
            continue;
        }
        let off = off as usize;
        if data.get(off..off + 3) != Some(b"TRK") {
            return Err(format!("SCP: bad track header at {off:#x}"));
        }
        let index_time = u32_at(data, off + 4)? as u64;
        let count = u32_at(data, off + 8)? as usize;
        let start = off + u32_at(data, off + 12)? as usize;
        let cells = data
            .get(start..start + 2 * count)
            .ok_or("SCP: flux data out of range")?;
        let rev_ns = if index_time > 0 {
            index_time * ns_per_tick
        } else {
            TICKS_PER_REV * 25
        };
        let mut t: u64 = 0;
        let times = cells
            .as_chunks::<2>()
            .0
            .iter()
            .filter_map(|c| {
                let v = u16::from_be_bytes([c[0], c[1]]) as u64;
                if v == 0 {
                    t += 65536;
                    return None;
                }
                t += v;
                Some(t * ns_per_tick)
            })
            .collect();
        revs.push((cyl, times, rev_ns));
    }
    // The 96 TPI flag says what the capturing tool assumed, not what the drive did:
    // a capture of all cylinders on a 48 TPI drive is flagged 96 TPI but holds track
    // 3 at cylinder 2. Trust the sector headers there when they decode.
    let mut tpi96 = flags & FLAG_96TPI != 0;
    if tpi96 && let Some((_, times, rev)) = revs.iter().find(|r| r.0 == 2) {
        let t = FluxTrack::from_times(times.iter().copied(), *rev, speed_zone(2));
        let good = |track| read_sectors(&t, track).iter().flatten().count();
        if good(3) > good(2) {
            tpi96 = false;
        }
    }
    let mut disk = Disk::blank();
    for (cyl, times, rev) in revs {
        let half = if tpi96 { cyl } else { cyl * 2 };
        if half >= HALF_TRACKS {
            continue;
        }
        let zone = speed_zone((half / 2 + 1) as u8);
        disk.tracks[half] = FluxTrack::from_times(times, rev, zone);
    }
    Ok(disk)
}

/// Serialize as SCP: one revolution per half-track at 300 RPM, 25 ns resolution,
/// 96 TPI (cylinder = half-track), side 0, index-aligned.
pub fn write(disk: &Disk) -> Vec<u8> {
    let mut out = vec![0u8; HEADER];
    out[..3].copy_from_slice(SIGNATURE);
    out[3] = 0x24; // version 2.4
    out[4] = 0x00; // Commodore 64
    out[5] = 1; // revolutions
    out[6] = 0;
    out[7] = (2 * (HALF_TRACKS - 1)) as u8;
    out[8] = FLAG_INDEX | FLAG_96TPI;
    out[9] = 0; // 16-bit cells
    out[10] = 1; // side 0 only
    out[11] = 0; // 25 ns
    for (half, t) in disk.tracks.iter().enumerate() {
        if t.flux.is_empty() {
            continue;
        }
        let entry = 2 * half;
        let off = out.len();
        out[0x10 + 4 * entry..][..4].copy_from_slice(&(off as u32).to_le_bytes());
        out.extend_from_slice(b"TRK");
        out.push(entry as u8);
        let mut cells: Vec<u8> = Vec::with_capacity(2 * t.flux.len());
        let mut last = 0u64;
        for &a in t.flux.iter() {
            // round(2.5·a), halves up; a transition right at the index (gap 0 would
            // mean overflow) moves 1 tick later, which still rounds back to angle 0.
            let tick = (5 * a as u64).div_ceil(2).max(last + 1);
            let mut gap = tick - last;
            last = tick;
            while gap >= 65536 {
                cells.extend_from_slice(&[0, 0]);
                gap -= 65536;
            }
            cells.extend_from_slice(&(gap as u16).to_be_bytes());
        }
        let count = cells.len() / 2;
        out.extend_from_slice(&(TICKS_PER_REV as u32).to_le_bytes());
        out.extend_from_slice(&(count as u32).to_le_bytes());
        out.extend_from_slice(&16u32.to_le_bytes());
        out.extend_from_slice(&cells);
    }
    let sum = out[0x10..]
        .iter()
        .fold(0u32, |s, &b| s.wrapping_add(b as u32));
    out[0x0C..0x10].copy_from_slice(&sum.to_le_bytes());
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::media::REV;

    #[test]
    fn round_trip_is_lossless() {
        let mut d = Disk::blank();
        d.tracks[0].flux = vec![0, 1, 2, 3, 64, 1000, 70_000, REV - 1].into();
        d.tracks[0].cells = REV / 64;
        d.tracks[35].flux = (0..40_000)
            .map(|k| k * 79 + 13)
            .collect::<Vec<u32>>()
            .into();
        d.tracks[35].cells = REV / 56;
        let back = parse(&write(&d)).unwrap();
        // Angle 0 cannot be stored (gap 0 means overflow): it moves 1 tick, which
        // still rounds back to angle 0.
        assert_eq!(back.tracks[0].flux, d.tracks[0].flux);
        assert_eq!(back.tracks[35].flux, d.tracks[35].flux);
        assert!(
            back.tracks
                .iter()
                .enumerate()
                .all(|(i, t)| (i == 0 || i == 35) != t.flux.is_empty())
        );
    }

    #[test]
    fn flag_96tpi_from_a_48tpi_drive_is_corrected() {
        let d64 = crate::media::d64::build("TPI", b"42", &[("A", &[1, 8, 0])]).unwrap();
        let disk = Disk::from_image(&d64).unwrap();
        // What a 48 TPI drive captures cylinder by cylinder, flagged 96 TPI.
        let mut capture = Disk::blank();
        for cyl in 0..HALF_TRACKS / 2 {
            capture.tracks[cyl] = disk.tracks[cyl * 2].clone();
        }
        let back = parse(&write(&capture)).unwrap();
        for half in (0..70).step_by(2) {
            let track = (half / 2 + 1) as u8;
            let n = read_sectors(&back.tracks[half], track)
                .iter()
                .flatten()
                .count();
            assert_eq!(
                n,
                crate::media::d64::sectors(track) as usize,
                "track {track}"
            );
            assert!(back.tracks[half + 1].flux.is_empty());
        }
        // badline's own 96 TPI export keeps its half-track layout.
        let own = parse(&write(&disk)).unwrap();
        assert_eq!(read_sectors(&own.tracks[2], 2).iter().flatten().count(), 21);
    }
}
