//! Disk images (no file I/O): D64 and G64 parsing into a flux-level [`Disk`].
//!
//! A [`Disk`] holds one [`FluxTrack`] per half-track position (index 0 = track 1,
//! index 1 = track 1.5, …, index 83 = track 42.5): the flux transitions of one
//! revolution as angles. Images are bit-cell streams ([`Track`]): D64 sectors are
//! GCR-encoded with the standard 1541 format layout, G64 tracks taken verbatim, and
//! both are converted to flux on insert (one transition at the start of each 1 cell).

pub mod d64;
pub mod g64;
pub mod gcr;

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
    /// Transition angles, strictly increasing, each `< REV`.
    pub flux: Vec<u32>,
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
            .collect();
        FluxTrack {
            flux,
            cells: t.bits,
        }
    }

    /// Sample onto a grid of `bits` cells: a cell is 1 if a transition falls into it.
    pub fn to_cells(&self, bits: u32) -> Track {
        let mut data = vec![0u8; (bits as usize).div_ceil(8)];
        let mut k = 0;
        for &a in &self.flux {
            while cell_start(k + 1, bits) <= a {
                k += 1;
            }
            data[(k >> 3) as usize] |= 0x80 >> (k & 7);
        }
        Track { data, bits }
    }
}

/// A disk at flux level.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Disk {
    pub tracks: Vec<FluxTrack>,
    /// Write-protect notch covered.
    pub write_protect: bool,
}

impl Disk {
    /// An unformatted disk.
    pub fn blank() -> Self {
        Disk {
            tracks: vec![FluxTrack::default(); HALF_TRACKS],
            write_protect: false,
        }
    }

    /// Parse a D64 or G64 image (detected by the G64 signature, else by D64 size).
    pub fn from_image(data: &[u8]) -> Result<Self, String> {
        if data.starts_with(g64::SIGNATURE) {
            g64::parse(data)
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
