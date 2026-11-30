//! G64: raw GCR half-tracks ("GCR-1541", version 0).

use super::{Disk, FluxTrack, HALF_TRACKS, Track};

pub const SIGNATURE: &[u8] = b"GCR-1541";

fn u32_at(d: &[u8], o: usize) -> Result<u32, String> {
    d.get(o..o + 4)
        .map(|b| u32::from_le_bytes(b.try_into().unwrap()))
        .ok_or_else(|| "G64 truncated".to_string())
}

/// Parse a G64 image. Per-track speed zones are ignored: the bit stream length per
/// revolution is all the read logic needs (the drive picks its own density).
pub fn parse(data: &[u8]) -> Result<Disk, String> {
    if !data.starts_with(SIGNATURE) || data.len() < 12 {
        return Err("not a G64 image".into());
    }
    let n = (data[9] as usize).min(HALF_TRACKS);
    let mut disk = Disk::blank();
    for (i, slot) in disk.tracks.iter_mut().enumerate().take(n) {
        let off = u32_at(data, 12 + 4 * i)? as usize;
        if off == 0 {
            continue;
        }
        let len = data
            .get(off..off + 2)
            .map(|b| u16::from_le_bytes([b[0], b[1]]) as usize)
            .ok_or("G64 track offset out of range")?;
        let bytes = data
            .get(off + 2..off + 2 + len)
            .ok_or("G64 track data out of range")?;
        *slot = FluxTrack::from_cells(&Track::from_bytes(bytes.to_vec()));
    }
    Ok(disk)
}
