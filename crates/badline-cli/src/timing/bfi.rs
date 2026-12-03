//! Black frame insertion and rolling scan (M13 S5a): how bright each refresh of a
//! locked C64 frame is.
//!
//! In a lock every C64 frame stays `k` refreshes on screen (phase 0..k). BFI
//! lights the frame only on part of them, the rest is black – sharper motion
//! (less sample-and-hold blur) at the cost of brightness and flicker.
//!
//! - Plain BFI (k = 2, 3): phase 0 lit, the other `k − 1` refreshes black.
//! - Rolling scan (k ≥ [`SCAN_FROM_K`]): like a CRT beam, a band of the picture
//!   moves down once per frame. Row `y` (0 = top, 1 = bottom of the picture) is
//!   lit on the `lit` refreshes after the beam passed it. Rows near the bottom
//!   are still lit when the next frame starts at the top – they keep showing the
//!   previous frame, just as a CRT's phosphor still glows from the last pass. Each
//!   row is lit exactly `lit` of `k` refreshes; band edges are linear ramps
//!   [`SCAN_EDGE`] refreshes wide that add up to the same total, so no seam shows
//!   (except at the picture's top, where a new frame starts – hard edge there).
//!
//! The lost brightness (`lit / k`) is given back by a gain in linear light
//! ([`Light::gain`]), scaled by the user's compensation setting; the shader clips
//! it hue-preserving.

/// Refreshes per frame from which BFI runs as a rolling scan.
pub const SCAN_FROM_K: u32 = 4;
/// Width of a scan band's edge ramp, in refreshes.
pub const SCAN_EDGE: f32 = 0.25;

/// Lit refreshes per frame of a rolling scan with `k` refreshes (half, like a
/// CRT's short persistence without going too dark).
pub fn scan_lit(k: u32) -> u32 {
    (k / 2).max(1)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// Normal output.
    Full,
    /// Plain BFI: lit on phases `0..lit`, black after.
    Bfi,
    /// Rolling scan.
    Scan,
}

/// Lighting of one refresh.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Light {
    pub mode: Mode,
    /// Refresh within the frame (0..k).
    pub phase: u32,
    pub k: u32,
    /// Lit refreshes per frame (per row for the rolling scan).
    pub lit: u32,
}

impl Light {
    pub const FULL: Light = Light {
        mode: Mode::Full,
        phase: 0,
        k: 1,
        lit: 1,
    };

    /// Lighting of refresh `phase` of a frame for a lock with `k` refreshes per
    /// frame and `dark` unlit ones (`Decision::bfi_dark`).
    pub fn new(k: u32, dark: u32, scan: bool, phase: u32) -> Light {
        if dark == 0 || k < 2 {
            return Light::FULL;
        }
        Light {
            mode: if scan { Mode::Scan } else { Mode::Bfi },
            phase: phase % k,
            k,
            lit: k.saturating_sub(dark).max(1),
        }
    }

    /// The whole refresh is black (plain BFI's dark phases).
    pub fn dark(&self) -> bool {
        self.mode == Mode::Bfi && self.phase >= self.lit
    }

    /// Light gain for the lit parts: `k / lit` at `compensation` 1; up to 2 for
    /// slow panels that lose part of the lit refresh (VA: 25 % instead of 50 %
    /// light at 100 Hz, measured M13 S5).
    pub fn gain(&self, compensation: f32) -> f32 {
        if self.mode == Mode::Full {
            return 1.0;
        }
        let full = self.k as f32 / self.lit as f32;
        1.0 + compensation.clamp(0.0, 2.0) * (full - 1.0)
    }

    /// Present log label: `-`, or `b`/`d`/`s` (BFI lit, BFI dark, scan) with
    /// `phase/k`.
    pub fn label(&self) -> String {
        let c = match self.mode {
            Mode::Full => return "-".into(),
            Mode::Bfi if self.dark() => 'd',
            Mode::Bfi => 'b',
            Mode::Scan => 's',
        };
        format!("{c}{}/{}", self.phase, self.k)
    }

    /// Inverse of [`label`](Self::label) (`lit` is not part of the label: the
    /// plain BFI default of one lit refresh, half for the scan).
    pub fn parse(s: &str) -> Option<Light> {
        if s == "-" {
            return Some(Light::FULL);
        }
        let mut ch = s.chars();
        let c = ch.next()?;
        let (p, k) = ch.as_str().split_once('/')?;
        let (phase, k): (u32, u32) = (p.parse().ok()?, k.parse().ok()?);
        let (mode, lit) = match c {
            'b' | 'd' => (Mode::Bfi, 1),
            's' => (Mode::Scan, scan_lit(k)),
            _ => return None,
        };
        (phase < k).then_some(Light {
            mode,
            phase,
            k,
            lit,
        })
    }
}

/// Linear ramp from 0 (well before `edge`) to 1 (well after it), [`SCAN_EDGE`]
/// wide.
fn ramp(s: f32, edge: f32) -> f32 {
    ((s - edge) / SCAN_EDGE + 0.5).clamp(0.0, 1.0)
}

/// Rolling scan weights of picture row `y` (0..1) on refresh `phase`: (current
/// frame, previous frame). Mirrors `shader.wgsl`.
pub fn scan_weights(y: f32, phase: u32, k: u32, lit: u32) -> (f32, f32) {
    // Row position in refreshes since the frame's start; the beam is at row
    // `s` during refresh `floor(s)`. Rows drawn in refreshes phase−lit+1..=phase
    // are lit.
    let s = y * k as f32;
    let (a, b) = (phase as f32 - lit as f32 + 1.0, phase as f32 + 1.0);
    let band = |s: f32| ramp(s, a) - ramp(s, b);
    // The band's top edge at the picture's top row is hard: a ramp there would
    // need the next frame (its other half belongs to the previous refresh).
    let top = if a == 0.0 { 1.0 } else { ramp(s, a) };
    // The previous frame's pass: its rows are k refreshes further back, i.e. at
    // `s − k` in this frame's refreshes.
    (top - ramp(s, b), band(s - k as f32))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_bfi_lights_the_first_refresh() {
        let l: Vec<String> = (0..3).map(|p| Light::new(3, 2, false, p).label()).collect();
        assert_eq!(l, ["b0/3", "d1/3", "d2/3"]);
        assert!((Light::new(2, 1, false, 0).gain(1.0) - 2.0).abs() < 1e-6);
        assert!((Light::new(2, 1, false, 0).gain(0.5) - 1.5).abs() < 1e-6);
        assert_eq!(Light::new(2, 0, false, 1), Light::FULL);
        assert!(!Light::FULL.dark());
        for s in ["-", "b0/2", "d1/2", "s3/4"] {
            assert_eq!(Light::parse(s).unwrap().label(), s);
        }
        assert_eq!(Light::parse("s4/4"), None);
    }

    /// Every row is lit exactly `lit` refreshes per frame (summed over the
    /// current and the previous frame's pass), edges included.
    #[test]
    fn scan_lights_every_row_equally() {
        for k in [4, 5, 6] {
            let lit = scan_lit(k);
            for i in 0..=400 {
                let y = i as f32 / 400.0;
                let total: f32 = (0..k)
                    .map(|p| {
                        let (a, b) = scan_weights(y, p, k, lit);
                        a + b
                    })
                    .sum();
                assert!((total - lit as f32).abs() < 1e-4, "k {k} y {y}: {total}");
            }
        }
    }

    #[test]
    fn scan_band_moves_down_and_wraps_to_the_previous_frame() {
        let (k, lit) = (4, 2);
        // Refresh 0: the top quarter shows the new frame, the bottom quarter
        // still the previous one, the middle is dark.
        assert_eq!(scan_weights(0.1, 0, k, lit), (1.0, 0.0));
        assert_eq!(scan_weights(0.5, 0, k, lit), (0.0, 0.0));
        assert_eq!(scan_weights(0.9, 0, k, lit), (0.0, 1.0));
        // Refresh 2: rows of quarters 2 and 3 (y 0.25..0.75).
        assert_eq!(scan_weights(0.1, 2, k, lit), (0.0, 0.0));
        assert_eq!(scan_weights(0.4, 2, k, lit), (1.0, 0.0));
        assert_eq!(scan_weights(0.7, 2, k, lit), (1.0, 0.0));
        // Never both frames on one row.
        for p in 0..k {
            for i in 0..=100 {
                let (a, b) = scan_weights(i as f32 / 100.0, p, k, lit);
                assert!(a == 0.0 || b == 0.0);
            }
        }
    }
}
