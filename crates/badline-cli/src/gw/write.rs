//! Writing C64 disks on the Greaseweazle (M54 S3): an image onto a real disk, and
//! the track writer the live disk shares. Every position is written index to index
//! (the flux scaled to the drive's measured revolution, so a 360 rpm drive writes
//! the 300 rpm bit rate a 1541 expects), its seam turned into the track's largest
//! gap, and read back: standard sectors must come back with the same data.

use super::{Drive, Error, track_intervals};
use badline_core::media::{Disk, FluxTrack, HALF_TRACKS, d64, speed_zone};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;

/// "18" or "18.5" for a half-track position.
pub(super) fn track_name(half: usize) -> String {
    track_label(half)
}

/// Track number of a half-track position ("18", "18.5").
pub fn track_label(half: usize) -> String {
    format!("{}{}", half / 2 + 1, if half % 2 == 1 { ".5" } else { "" })
}

/// Standard sectors of whole track `half` decoded from `t` (0 for half tracks).
pub(super) fn sectors(t: &FluxTrack, half: usize) -> usize {
    std_sectors(t, half).iter().flatten().count()
}

fn std_sectors(t: &FluxTrack, half: usize) -> Vec<Option<Vec<u8>>> {
    if half % 2 == 1 || half / 2 + 1 > 42 {
        return Vec::new();
    }
    d64::read_sectors(t, (half / 2 + 1) as u8)
}

/// Angle of the middle of the longest stretch of a track that holds no sector part
/// (header: sync + 10 GCR bytes, data block: sync + 325) – where a write seam does
/// no harm. None without syncs (non-standard data: written as it is).
pub(super) fn splice_gap(t: &FluxTrack) -> Option<u32> {
    let bits = t.to_bits(0, false);
    let n = bits.bits as usize;
    if n < 1000 {
        return None;
    }
    let bit = |i: usize| bits.bit((i % n) as u32);
    // Start of a busy stretch (the sync's first 1) and its end, in bits.
    let mut busy: Vec<(usize, usize)> = Vec::new();
    // Start in a 0 so a sync crossing the end of the stream is seen whole.
    let z = (0..n).find(|&i| !bit(i))?;
    let mut ones = 0;
    for i in z + 1..=z + n {
        if bit(i) {
            ones += 1;
            continue;
        }
        if ones >= 10 {
            let first = (0..10).fold(0u32, |v, j| v << 1 | bit(i + j) as u32);
            // GCR of $08 (header) starts 01010 01001…, of $07 (data) 01010 10111.
            let len = if first >> 5 == 0b01010 && first & 31 == 0b01001 {
                10
            } else {
                325
            };
            busy.push((i - ones, i + len * 8));
        }
        ones = 0;
    }
    if busy.is_empty() {
        return None;
    }
    let mut best = (0usize, 0usize);
    for (k, &(_, end)) in busy.iter().enumerate() {
        let next = busy.get(k + 1).map_or(busy[0].0 + n, |b| b.0);
        if next > end && next - end > best.1 {
            best = (end, next - end);
        }
    }
    if best.1 == 0 {
        return None;
    }
    let mid = (best.0 + best.1 / 2) % n;
    Some((mid as u64 * badline_core::media::REV as u64 / n as u64) as u32)
}

/// `t` turned by `by` angle units (an angle a becomes a + by).
pub(super) fn rotate(t: &FluxTrack, by: u32) -> FluxTrack {
    let rev = badline_core::media::REV;
    let mut a: Vec<u32> = t.flux.iter().map(|&x| (x + by % rev) % rev).collect();
    a.sort_unstable();
    a.dedup();
    FluxTrack {
        flux: Arc::new(a),
        cells: t.cells,
    }
}

/// A track without data: no sync and transitions on fewer than 1/8 of the cells
/// (GCR has one on at least every third). What a reader picks up from an
/// unformatted or erased stretch – noise that no write reproduces (the read
/// amplifier makes new noise in the long gaps), so such tracks are erased.
pub fn no_data(t: &FluxTrack) -> bool {
    if t.flux.is_empty() {
        return true;
    }
    let cells = t.cells;
    if t.flux.len() as u32 * 8 >= cells {
        return false;
    }
    let bits = t.to_bits(0, false);
    let n = bits.bits;
    let mut ones = 0;
    for i in 0..n + 10 {
        if bits.bit(i % n.max(1)) {
            ones += 1;
            if ones >= 10 {
                return false;
            }
        } else {
            ones = 0;
        }
    }
    true
}

/// Does `back` (read after writing `t`) hold what was written? Standard sectors:
/// every one `t` holds must decode with the same data; other data: the transition
/// count within 2 %. An empty `t` was an erase.
fn verify(t: &FluxTrack, back: &FluxTrack, half: usize) -> Result<(), String> {
    if t.flux.is_empty() {
        return Ok(());
    }
    let want = std_sectors(t, half);
    let n = want.iter().flatten().count();
    if n > 0 {
        let got = std_sectors(back, half);
        let same = want
            .iter()
            .zip(&got)
            .filter(|(w, g)| w.is_some() && w == g)
            .count();
        return if same == n {
            Ok(())
        } else {
            Err(format!(
                "verify failed on track {}: {same} of {n} sectors read back",
                track_name(half)
            ))
        };
    }
    let (a, b) = (t.flux.len() as i64, back.flux.len() as i64);
    if (a - b).abs() * 50 <= a.max(1) {
        Ok(())
    } else {
        Err(format!(
            "verify failed on track {}: {b} transitions read back, {a} written",
            track_name(half)
        ))
    }
}

/// Write position `half` (already at cylinder `cyl` or sought there) with one
/// revolution of `rev` sample ticks and read it back; an empty track is erased.
/// A write that does not read back is written again (dust, a weak spot passing
/// under the head) – twice more, then the verify error is returned (ack 0,
/// message "verify …"). Returns the track read back and its revolution length.
pub fn write_track(
    d: &mut Drive,
    cyl: i16,
    half: usize,
    rev: u64,
    t: &FluxTrack,
) -> Result<(FluxTrack, u64), Error> {
    d.seek(cyl, 0)?;
    // The write runs from the index pulse to the next one, so its seam (where the
    // write current goes off on what it wrote first) is at the index. A 1541 has no
    // index sensor and puts the sectors of a whole-track write anywhere – one of them
    // would be cut. So the track is turned to put the seam into its longest gap
    // between sectors (the 1541 does not see the absolute angle).
    let turned;
    let t = match splice_gap(t) {
        Some(mid) => {
            turned = rotate(t, badline_core::media::REV - mid);
            &turned
        }
        None => t,
    };
    let zone = speed_zone((half / 2 + 1).min(42) as u8);
    let empty = FluxTrack::default();
    let t = if no_data(t) { &empty } else { t };
    let mut tries = 0;
    loop {
        match track_intervals(t, rev) {
            Some(iv) => d.write_flux(&iv)?,
            None => d.erase((rev + rev / 10) as u32)?,
        }
        let flux = d.read_flux(1)?;
        let rev_now = flux.revolution(0).map_or(rev, |(_, r)| r);
        let back = flux.track(0, zone).unwrap_or_default();
        match verify(t, &back, half) {
            Ok(()) => return Ok((back, rev_now)),
            Err(msg) if tries >= 2 => return Err(Error { ack: 0, msg }),
            Err(_) => tries += 1,
        }
    }
}

/// Which positions writing `disk` touches on a drive with the given pitch.
#[derive(Clone, Debug, PartialEq)]
pub struct WritePlan {
    /// Positions written (data) or erased (no data in the image), in order.
    pub positions: Vec<usize>,
    /// Half tracks with data a 48 TPI drive cannot reach (their data is lost; the
    /// wide head's write of the neighbouring whole tracks covers them).
    pub lost: Vec<usize>,
}

/// The positions to write: track 1 up to the image's last track with data (at
/// least track 35, like a 1541 format); on a 96 TPI drive every half track in
/// between too, empty ones erased (old data there would be read by the 1541's wider
/// head), plus the half track after the last whole track.
pub fn plan(disk: &Disk, tpi96: bool) -> WritePlan {
    let has = |h: usize| !no_data(&disk.tracks[h]);
    let last = (0..HALF_TRACKS)
        .rev()
        .find(|&h| has(h))
        .unwrap_or(0)
        .max(68);
    let end = (last | 1).min(HALF_TRACKS - 1);
    let positions = (0..=end).filter(|h| tpi96 || h % 2 == 0).collect();
    let lost = if tpi96 {
        Vec::new()
    } else {
        (0..=end).filter(|&h| h % 2 == 1 && has(h)).collect()
    };
    WritePlan { positions, lost }
}

/// What happened to one position.
#[derive(Clone, Debug)]
pub enum Done {
    /// Written and read back; standard sectors (0 for other data).
    Written(usize),
    Erased,
    /// Did not read back after three tries.
    Failed(String),
}

/// Progress of [`write_disk`]: position, its outcome, and positions done/total.
pub struct TrackWrite<'a> {
    pub half: usize,
    pub done: &'a Done,
    pub n: usize,
    pub total: usize,
}

/// Write `disk` onto the disk in the drive. `tpi96` is the drive's pitch from the
/// user's setting – never guessed: a disk written at the wrong pitch reads back
/// fine at the same wrong places (M54 lesson). A target disk that already holds a
/// 1541 layout is checked against it first (`force` skips that check). Returns the
/// outcome of every position of the [`plan`].
pub fn write_disk(
    d: &mut Drive,
    disk: &Disk,
    tpi96: bool,
    force: bool,
    mut progress: impl FnMut(TrackWrite),
) -> Result<Vec<(usize, Done)>, String> {
    if d.write_protected()? {
        return Err("the disk is write protected".into());
    }
    // The head may be anywhere (another program, lost steps): find track 0 first.
    d.recalibrate()?;
    if !force
        && let Some(layout) = super::detect_tpi(d)?
        && layout != tpi96
    {
        return Err(format!(
            "the disk in the drive is laid out for a {} TPI drive, the setting says {} TPI \
             – check the drive type (writing at the wrong pitch scrambles the disk)",
            if layout { 96 } else { 48 },
            if tpi96 { 96 } else { 48 },
        ));
    }
    let plan = plan(disk, tpi96);
    d.seek(0, 0)?;
    let mut rev = d
        .read_flux(1)?
        .revolution(0)
        .map(|(_, r)| r)
        .ok_or("no index pulse (no disk in the drive?)")?;
    let total = plan.positions.len();
    let mut out = Vec::with_capacity(total);
    for (n, &half) in plan.positions.iter().enumerate() {
        let cyl = if tpi96 { half } else { half / 2 } as i16;
        let t = &disk.tracks[half];
        let done = match write_track(d, cyl, half, rev, t) {
            Ok((back, r)) => {
                rev = r;
                if no_data(t) {
                    Done::Erased
                } else {
                    Done::Written(sectors(&back, half))
                }
            }
            Err(e) if e.ack == 0 && e.msg.starts_with("verify") => Done::Failed(e.msg),
            Err(e) => return Err(format!("track {}: {e}", track_name(half))),
        };
        progress(TrackWrite {
            half,
            done: &done,
            n: n + 1,
            total,
        });
        out.push((half, done));
    }
    d.seek(0, 0)?;
    Ok(out)
}

/// Progress of a [`spawn`]ed write, for a UI.
#[derive(Clone, Debug, Default)]
pub struct Progress {
    /// What is written (image name).
    pub name: String,
    pub done: usize,
    pub total: usize,
    /// Positions that did not read back.
    pub failed: Vec<String>,
    /// The write stopped (no unit, write protected, wrong pitch …).
    pub error: Option<String>,
    pub finished: bool,
}

/// Write `disk` in a background thread (after `after` – a live disk still
/// writing back – ended). The handle ends when the unit is free again.
pub fn spawn(
    disk: Disk,
    name: String,
    sel: super::DriveSel,
    tpi96: bool,
    after: Option<JoinHandle<()>>,
) -> (Arc<Mutex<Progress>>, Option<JoinHandle<()>>) {
    let p = Arc::new(Mutex::new(Progress {
        name,
        total: plan(&disk, tpi96).positions.len(),
        ..Progress::default()
    }));
    let q = p.clone();
    let thread = std::thread::Builder::new()
        .name("greaseweazle-write".into())
        .spawn(move || {
            if let Some(t) = after {
                let _ = t.join();
            }
            let r = (|| {
                let mut unit = super::Unit::open(None)?;
                let mut d = unit.drive(sel).map_err(String::from)?;
                write_disk(&mut d, &disk, tpi96, false, |w| {
                    let mut p = q.lock().unwrap_or_else(|e| e.into_inner());
                    p.done = w.n;
                    p.total = w.total;
                    if let Done::Failed(e) = w.done {
                        p.failed.push(e.clone());
                    }
                })
            })();
            let mut p = q.lock().unwrap_or_else(|e| e.into_inner());
            if let Err(e) = r {
                p.error = Some(e);
            }
            p.finished = true;
        })
        .ok();
    if thread.is_none() {
        let mut g = p.lock().unwrap_or_else(|e| e.into_inner());
        g.error = Some("cannot start the Greaseweazle thread".into());
        g.finished = true;
    }
    (p, thread)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A whole-track write from index to index damages what lies at the index (the
    /// seam): `splice_gap` turns every sector away from it, at any start angle.
    #[test]
    fn write_seam_lands_between_sectors() {
        let payload: Vec<u8> = (0..9000u32).map(|i| (i * 13 % 253) as u8).collect();
        let img = d64::build("SEAM", b"01", &[("DATA", &payload)]).unwrap();
        let disk = badline_core::media::Disk::from_image(&img).unwrap();
        let rev = badline_core::media::REV;
        // The seam: no flux within ±40 µs of angle 0 (write current off/on).
        let seam = |t: &FluxTrack| FluxTrack {
            flux: Arc::new(
                t.flux
                    .iter()
                    .copied()
                    .filter(|&a| a > 640 && a < rev - 640)
                    .collect(),
            ),
            cells: t.cells,
        };
        for half in [0usize, 34, 48, 68] {
            let track = (half / 2 + 1) as u8;
            let full = d64::sectors(track) as usize;
            let mut cut_without = 0;
            for k in 0..24u32 {
                let t = rotate(&disk.tracks[half], k * (rev / 24));
                let ok = |t: &FluxTrack| {
                    d64::read_sectors(t, track)
                        .iter()
                        .filter(|s| s.is_some())
                        .count()
                };
                assert_eq!(ok(&t), full);
                if ok(&seam(&t)) < full {
                    cut_without += 1;
                }
                let mid = splice_gap(&t).expect("a standard track has gaps");
                let turned = rotate(&t, rev - mid);
                assert_eq!(ok(&seam(&turned)), full, "track {track}, start {k}/24");
            }
            assert!(cut_without > 12, "the seam should usually hit a sector");
        }
    }

    fn disk_with(halves: &[usize]) -> Disk {
        let mut d = Disk::blank();
        for &h in halves {
            // Dense: a transition on every cell.
            d.tracks[h] = FluxTrack {
                flux: Arc::new((0..badline_core::media::REV / 64).map(|i| i * 64).collect()),
                cells: badline_core::media::REV / 64,
            };
        }
        d
    }

    #[test]
    fn plan_covers_a_1541_format_and_erases_half_tracks_on_96_tpi() {
        let img = d64::build("PLAN", b"01", &[]).unwrap();
        let disk = Disk::from_image(&img).unwrap();
        let p48 = plan(&disk, false);
        assert_eq!(p48.positions, (0..=68).step_by(2).collect::<Vec<_>>());
        assert!(p48.lost.is_empty());
        let p96 = plan(&disk, true);
        assert_eq!(p96.positions, (0..=69).collect::<Vec<_>>());
    }

    #[test]
    fn plan_reaches_the_last_track_with_flux_and_names_lost_half_tracks() {
        let disk = disk_with(&[0, 35, 80]);
        let p = plan(&disk, false);
        assert_eq!(*p.positions.last().unwrap(), 80);
        assert_eq!(p.lost, vec![35]);
        assert_eq!(*plan(&disk, true).positions.last().unwrap(), 81);
    }

    #[test]
    fn verify_wants_the_same_sector_data() {
        let payload: Vec<u8> = (0..3000u32).map(|i| (i * 7 % 251) as u8).collect();
        let a = Disk::from_image(&d64::build("A", b"01", &[("X", &payload)]).unwrap()).unwrap();
        let b = Disk::from_image(&d64::build("A", b"01", &[("Y", &payload)]).unwrap()).unwrap();
        // Track 17 = half 32: same layout, different data (file name in the directory
        // is on 18, the data starts on 17).
        assert!(verify(&a.tracks[32], &a.tracks[32], 32).is_ok());
        assert!(verify(&a.tracks[34], &b.tracks[34], 34).is_err());
        assert!(verify(&FluxTrack::default(), &a.tracks[0], 0).is_ok());
    }

    #[test]
    fn sparse_tracks_without_syncs_count_as_no_data() {
        let a = Disk::from_image(&d64::build("A", b"01", &[]).unwrap()).unwrap();
        assert!(!no_data(&a.tracks[0]));
        // ~1200 scattered transitions on track 36 (what an unformatted track reads as).
        let noise = FluxTrack {
            flux: Arc::new(
                (0..1200u32)
                    .map(|i| i * 9973 % badline_core::media::REV)
                    .collect::<std::collections::BTreeSet<_>>()
                    .into_iter()
                    .collect(),
            ),
            cells: 50000,
        };
        assert!(no_data(&noise));
        assert!(no_data(&FluxTrack::default()));
    }
}
