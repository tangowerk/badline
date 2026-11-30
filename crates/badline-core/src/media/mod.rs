//! Disk images (no file I/O): D64 and G64 parsing into a GCR bit-stream [`Disk`].
//!
//! A [`Disk`] holds one GCR track per half-track position (index 0 = track 1,
//! index 1 = track 1.5, …, index 83 = track 42.5). D64 sectors are GCR-encoded on
//! insert with the standard 1541 format layout; G64 tracks are taken verbatim.

pub mod d64;
pub mod g64;
pub mod gcr;

/// Half-track positions on a disk (tracks 1..=42.5).
pub const HALF_TRACKS: usize = 84;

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

/// A disk in GCR form.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Disk {
    pub tracks: Vec<Track>,
    /// Write-protect notch covered.
    pub write_protect: bool,
}

impl Disk {
    /// An unformatted disk.
    pub fn blank() -> Self {
        Disk {
            tracks: vec![Track::default(); HALF_TRACKS],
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
