//! Disk images (no file I/O): D64, G64, SCP, P64 and NIB/NBZ parsing into a flux-level [`Disk`].
//!
//! A [`Disk`] holds one [`FluxTrack`] per half-track position (index 0 = track 1,
//! index 1 = track 1.5, …, index 83 = track 42.5): the flux transitions of one
//! revolution as angles. Images are bit-cell streams ([`Track`]): D64 sectors are
//! GCR-encoded with the standard 1541 format layout, G64 tracks taken verbatim, and
//! both are converted to flux on insert (one transition at the start of each 1 cell).

use std::sync::Arc;

pub mod crt;
pub mod d64;
pub mod g64;
pub mod gcr;
pub mod nib;
pub mod p64;
pub mod scp;
pub mod t64;
pub mod tap;

/// Half-track positions on a disk (tracks 1..=42.5).
pub const HALF_TRACKS: usize = 84;

/// Angle units per revolution: 16 MHz ticks at the nominal 300 RPM (200 ms).
pub const REV: u32 = 3_200_000;

/// Angle where bit cell `k` of a `bits`-cell track starts (cells split the
/// revolution as evenly as integer angles allow).
#[inline]
pub fn cell_start(k: u32, bits: u32) -> u32 {
    (k as u64 * REV as u64).div_ceil(bits as u64) as u32
}

/// One GCR track: a circular bit stream, MSB of `data[0]` first.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Track {
    pub data: Vec<u8>,
    /// Bits in the stream (≤ `data.len() * 8`); 0 = unformatted (no flux at all).
    pub bits: u32,
}

impl Track {
    pub fn from_bytes(data: Vec<u8>) -> Self {
        let bits = (data.len() * 8) as u32;
        Track { data, bits }
    }

    /// Bit `i` of the stream (`i < bits`).
    #[inline]
    pub fn bit(&self, i: u32) -> bool {
        self.data[(i >> 3) as usize] & (0x80 >> (i & 7)) != 0
    }
}

/// One revolution of a half-track as flux transitions.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FluxTrack {
    /// Transition angles, strictly increasing, each `< REV`. Shared between copies of
    /// a machine (run-ahead, rewind) until one of them writes the track.
    pub flux: Arc<Vec<u32>>,
    /// Bit cells per revolution of the image this track came from (0 = none); the
    /// grid [`FluxTrack::to_cells`] uses for export.
    pub cells: u32,
}

impl FluxTrack {
    /// A transition at the start of every 1 cell of `t`.
    pub fn from_cells(t: &Track) -> Self {
        let flux = (0..t.bits)
            .filter(|&k| t.bit(k))
            .map(|k| cell_start(k, t.bits))
            .collect::<Vec<u32>>();
        FluxTrack {
            flux: Arc::new(flux),
            cells: t.bits,
        }
    }

    /// One revolution from transition times measured from the index pulse, in any
    /// unit with `rev` units per revolution (times ≥ `rev` are dropped). Angles are
    /// `round(t · REV / rev)`; transitions that round onto the previous one are
    /// merged. The cell grid is the standard grid of `zone`.
    pub fn from_times(times: impl IntoIterator<Item = u64>, rev: u64, zone: u8) -> Self {
        let rev = rev.max(1) as u128;
        let mut flux = Vec::new();
        for t in times {
            let a = (t as u128 * REV as u128 * 2 + rev) / (2 * rev);
            if a >= REV as u128 {
                break;
            }
            let a = a as u32;
            if flux.last().is_none_or(|&l| a > l) {
                flux.push(a);
            }
        }
        FluxTrack {
            flux: Arc::new(flux),
            cells: REV / (4 * (16 - zone as u32)),
        }
    }

    /// Speed zone of the cell grid (`cells` = REV / (4 · (16 − zone))).
    pub fn zone(&self) -> u8 {
        if self.cells == 0 {
            return 0;
        }
        let cells = self.cells as u64;
        let period = ((REV as u64 + 2 * cells) / (4 * cells)).clamp(13, 16);
        16 - period as u8
    }

    /// Replace the transitions in `start..end` (`end ≤ REV`) by `new` (sorted, inside
    /// the range) – what the head leaves behind after writing over that arc.
    pub fn replace(&mut self, start: u32, end: u32, new: &[u32]) {
        let a = self.flux.partition_point(|&x| x < start);
        let b = self.flux.partition_point(|&x| x < end);
        Arc::make_mut(&mut self.flux).splice(a..b, new.iter().copied());
    }

    /// Bit stream as a data separator sees it: each gap between transitions becomes
    /// `round(gap / cell)` cells (a 1 followed by 0s), with `cell = REV / cells`
    /// (`cells` = 0: the track's own grid); robust against a written cell rate that
    /// differs slightly from the grid. Cell 0 starts at angle 0. With `whole_bytes`
    /// the stream is padded to a multiple of 8 bits where it does no harm: extra 1s
    /// in the middle of the longest sync, else extra 0s in the longest 0 run.
    pub fn to_bits(&self, cells: u32, whole_bytes: bool) -> Track {
        let cells = if cells == 0 { self.cells } else { cells } as u64;
        let n = self.flux.len();
        if n == 0 || cells == 0 {
            return Track::default();
        }
        let rev = REV as u64;
        let cells_of = |gap: u32| ((gap as u64 * cells + rev / 2) / rev) as usize;
        let gaps: Vec<usize> = (0..n)
            .map(|i| {
                let next = self.flux.get(i + 1).copied().unwrap_or(self.flux[0] + REV);
                cells_of(next - self.flux[i])
            })
            .collect();
        let total: usize = gaps.iter().sum();
        let mut bits = vec![false; total];
        if total > 0 {
            let mut p = cells_of(self.flux[0]) % total;
            for &g in &gaps {
                bits[p] = true;
                p = (p + g) % total;
            }
        }
        let pad = (8 - total % 8) % 8;
        if whole_bytes && pad > 0 {
            let run = |want: bool| {
                let (mut best, mut cur) = ((0, 0), 0);
                for (i, &b) in bits.iter().enumerate() {
                    cur = if b == want { cur + 1 } else { 0 };
                    if cur > best.1 {
                        best = (i + 1 - cur, cur);
                    }
                }
                best
            };
            let (start, len) = run(true);
            let at = if len >= 10 {
                (start + len / 2, true)
            } else {
                let (start, len) = run(false);
                (start + len, false)
            };
            bits.splice(at.0..at.0, std::iter::repeat_n(at.1, pad));
        }
        let mut data = vec![0u8; bits.len().div_ceil(8)];
        for (i, _) in bits.iter().enumerate().filter(|(_, b)| **b) {
            data[i >> 3] |= 0x80 >> (i & 7);
        }
        Track {
            data,
            bits: bits.len() as u32,
        }
    }

    /// Sample onto a grid of `bits` cells: a cell is 1 if a transition falls into it.
    pub fn to_cells(&self, bits: u32) -> Track {
        let mut data = vec![0u8; (bits as usize).div_ceil(8)];
        let mut k = 0;
        for &a in self.flux.iter() {
            while cell_start(k + 1, bits) <= a {
                k += 1;
            }
            data[(k >> 3) as usize] |= 0x80 >> (k & 7);
        }
        Track { data, bits }
    }
}

/// Where the tracks of a live disk come from (a real disk in a host drive, #70):
/// the host implements it, the core asks for a track when the head first lands on
/// it. `fetch` may block (the emulation waits); it must return the same data on
/// every call for the same position, so the machine behaves exactly as if the whole
/// disk had been there from the start (determinism).
pub trait TrackSource: Send + Sync {
    /// The track at half-track position `half` (`None` = nothing readable there).
    fn fetch(&self, half: usize) -> Option<FluxTrack>;
}

/// Live link of a [`Disk`] to its [`TrackSource`]: positions not read yet and
/// positions written since the host last collected them. Host-side only – not part
/// of savestates (a loaded state has a plain disk with the tracks read so far).
#[derive(Clone)]
pub struct Live {
    pub source: Arc<dyn TrackSource>,
    /// Bit n: half-track n still has to be fetched.
    pub pending: u128,
    /// Bit n: half-track n was written (set when a written arc is spliced in).
    pub written: u128,
}

impl std::fmt::Debug for Live {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(
            f,
            "Live {{ pending: {:#x}, written: {:#x} }}",
            self.pending, self.written
        )
    }
}

impl PartialEq for Live {
    fn eq(&self, o: &Self) -> bool {
        Arc::ptr_eq(&self.source, &o.source)
            && self.pending == o.pending
            && self.written == o.written
    }
}

impl Eq for Live {}

/// A disk at flux level.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Disk {
    pub tracks: Vec<FluxTrack>,
    /// Write-protect notch covered.
    pub write_protect: bool,
    /// Written since insert (or since the flag was last cleared by the host).
    pub dirty: bool,
    /// Live link to a real disk (tracks fetched on demand, writes collected).
    pub live: Option<Live>,
}

impl Disk {
    /// An unformatted disk.
    pub fn blank() -> Self {
        Disk {
            tracks: vec![FluxTrack::default(); HALF_TRACKS],
            write_protect: false,
            dirty: false,
            live: None,
        }
    }

    /// A live disk: every position in `pending` comes from `source` when the head
    /// first lands on it.
    pub fn live(source: Arc<dyn TrackSource>, pending: u128, write_protect: bool) -> Self {
        Disk {
            write_protect,
            live: Some(Live {
                source,
                pending,
                written: 0,
            }),
            ..Disk::blank()
        }
    }

    /// Fetch half-track `half` from the live source if it has not been yet.
    #[cold]
    pub fn fetch(&mut self, half: usize) {
        let Some(live) = self.live.as_mut() else {
            return;
        };
        if half >= HALF_TRACKS || live.pending >> half & 1 == 0 {
            return;
        }
        live.pending &= !(1u128 << half);
        if let Some(t) = live.source.fetch(half) {
            self.tracks[half] = t;
        }
    }

    /// Whether half-track `half` still waits for its live fetch.
    #[inline]
    pub fn pending(&self, half: usize) -> bool {
        self.live
            .as_ref()
            .is_some_and(|l| l.pending >> half & 1 != 0)
    }

    /// Fetch every position still pending (before export, or to finish a live disk).
    pub fn fetch_all(&mut self) {
        for half in 0..HALF_TRACKS {
            self.fetch(half);
        }
    }

    /// Serialize as G64, SCP/P64 (lossless flux), NIB/NBZ (raw track reads) or D64 by
    /// extension (D64 fails unless every sector decodes cleanly).
    pub fn to_image(&self, ext: &str) -> Result<Vec<u8>, String> {
        match ext.to_ascii_lowercase().as_str() {
            "d64" => d64::write(self),
            "g64" => Ok(g64::write(self)),
            "scp" => Ok(scp::write(self)),
            "p64" => Ok(p64::write(self)),
            "nib" => Ok(nib::write(self)),
            "nbz" => Ok(nib::write_nbz(self)),
            e => Err(format!(
                "cannot save disks as .{e} (d64, g64, scp, p64, nib, nbz)"
            )),
        }
    }

    /// Parse a D64, G64, SCP, P64, NIB or NBZ image (detected by signature or by an NBZ
    /// that decompresses to a NIB, else D64 by size).
    pub fn from_image(data: &[u8]) -> Result<Self, String> {
        if data.starts_with(g64::SIGNATURE) {
            g64::parse(data)
        } else if data.starts_with(scp::SIGNATURE) {
            scp::parse(data)
        } else if data.starts_with(p64::SIGNATURE) {
            p64::parse(data)
        } else if data.starts_with(nib::SIGNATURE) {
            nib::parse(data)
        } else if nib::is_nbz(data) {
            nib::parse_nbz(data)
        } else {
            d64::parse(data)
        }
    }
}

/// Speed zone (density, 0..=3) of a whole track (1-based) in the standard format.
pub fn speed_zone(track: u8) -> u8 {
    match track {
        0..=17 => 3,
        18..=24 => 2,
        25..=30 => 1,
        _ => 0,
    }
}

/// Track length in bytes at 300 RPM for a speed zone (16 MHz / (16 − zone) / 4 bit cells,
/// 200 ms per revolution).
pub fn track_bytes(zone: u8) -> usize {
    [6250, 6666, 7142, 7692][zone as usize & 3]
}

crate::fields!(FluxTrack { flux, cells });

impl crate::state::Blank for FluxTrack {
    fn blank() -> Self {
        FluxTrack::default()
    }
}

// Hand-written: the live link is host state and never saved (a loaded disk is
// plain), so the layout stays the one of `fields!(Disk { tracks, write_protect,
// dirty })`.
impl crate::state::Field for Disk {
    fn field(&mut self, s: &mut crate::state::Snap) {
        let Disk {
            tracks,
            write_protect,
            dirty,
            live,
        } = self;
        crate::state::Field::field(tracks, s);
        crate::state::Field::field(write_protect, s);
        crate::state::Field::field(dirty, s);
        if s.loading() {
            *live = None;
        }
    }
}

impl crate::state::Blank for Disk {
    fn blank() -> Self {
        Disk {
            tracks: Vec::new(),
            write_protect: false,
            dirty: false,
            live: None,
        }
    }
}
