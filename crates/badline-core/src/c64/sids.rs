//! More SID chips (dual/triple SID): a second or third chip in its own 32-byte window
//! – $D420-$D7E0 (inside the SID area) or $DE00-$DFE0 (I/O1/I/O2) – as the common
//! stereo SID adapters and PSID v3/v4 tunes use them. The first SID keeps the rest
//! of $D400-$D7FF.
//!
//! The chips' sample streams run in lockstep with the first SID (same rate, phase and
//! clock; [`ExtraSid::new`] copies the timing), so the host mixes them sample by
//! sample: mono = sum of all chips, stereo = first SID left, second right, a third in
//! the middle.

use super::sid::{Sid, SidModel};

/// A SID chip at `base` (32-byte window).
#[derive(Clone, Debug)]
pub struct ExtraSid {
    pub base: u16,
    pub sid: Sid,
}

crate::fields!(ExtraSid { base, sid });

impl crate::state::Blank for ExtraSid {
    fn blank() -> Self {
        ExtraSid {
            base: 0,
            sid: Sid::new(),
        }
    }
}

impl ExtraSid {
    /// A fresh `model` chip at `base`, its output stage and sample timing taken from
    /// `first` (the machine's first SID) so the streams line up sample for sample.
    pub fn new(base: u16, model: SidModel, first: &Sid) -> ExtraSid {
        let mut sid = Sid::new();
        sid.set_model(model);
        sid.set_clock(first.clock_hz());
        sid.set_board(first.board());
        sid.set_digiboost(first.digiboost());
        sid.set_mixer(first.mixer());
        sid.follow_timing(first);
        ExtraSid { base, sid }
    }
}

/// Is `base` an address a SID adapter can put a chip at? 32-byte steps in
/// $D420-$D7E0 or $DE00-$DFE0.
pub fn valid_base(base: u16) -> bool {
    base & 0x1F == 0 && ((0xD420..=0xD7E0).contains(&base) || (0xDE00..=0xDFE0).contains(&base))
}

/// Parse a SID address: `d420`, `$D420`, `0xd420`, `de00` …
pub fn parse_base(s: &str) -> Option<u16> {
    let t = s.trim();
    let t = t
        .strip_prefix('$')
        .or_else(|| t.strip_prefix("0x"))
        .or_else(|| t.strip_prefix("0X"))
        .unwrap_or(t);
    u16::from_str_radix(t, 16).ok().filter(|&b| valid_base(b))
}

/// Stereo position of chip `i` (0 = the first SID): left, right, middle.
fn position(i: usize) -> (f32, f32) {
    match i {
        0 => (1.0, 0.0),
        1 => (0.0, 1.0),
        _ => (1.0, 1.0),
    }
}

/// Mix the chips' streams (`(samples, side)` per chip, the first SID first; side
/// empty = mono chip) into the host's `(mid, side)` form (left = mid + side,
/// right = mid − side; side empty = mono). `stereo`: spread the chips (first left,
/// second right); otherwise every chip goes to both sides. Two chips keep their full
/// level (like summing adapters); three are scaled to 2/3 so a busy 3SID tune does
/// not clip.
pub fn mix(chips: &mut [(Vec<f32>, Vec<f32>)], stereo: bool) -> (Vec<f32>, Vec<f32>) {
    let n = chips[0].0.len();
    // The streams run in lockstep; guard against a stray sample anyway.
    for (s, side) in chips.iter_mut() {
        s.resize(n, s.last().copied().unwrap_or(0.0));
        if !side.is_empty() {
            side.resize(n, 0.0);
        }
    }
    let any_side = chips.iter().any(|(_, side)| !side.is_empty());
    let g = (2.0 / chips.len() as f32).min(1.0);
    if !stereo {
        let mut mid = vec![0.0; n];
        let mut side = if any_side { vec![0.0; n] } else { Vec::new() };
        for (s, sd) in chips.iter() {
            for (m, x) in mid.iter_mut().zip(s) {
                *m += g * x;
            }
            for (o, x) in side.iter_mut().zip(sd) {
                *o += g * x;
            }
        }
        return (mid, side);
    }
    let (mut mid, mut side) = (vec![0.0; n], vec![0.0; n]);
    for (i, (s, sd)) in chips.iter().enumerate() {
        let (gl, gr) = position(i);
        let (gl, gr) = (g * gl, g * gr);
        for k in 0..n {
            let d = sd.get(k).copied().unwrap_or(0.0);
            let (l, r) = (gl * (s[k] + d), gr * (s[k] - d));
            mid[k] += (l + r) * 0.5;
            side[k] += (l - r) * 0.5;
        }
    }
    (mid, side)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bases() {
        assert_eq!(parse_base("d420"), Some(0xD420));
        assert_eq!(parse_base("$DE00"), Some(0xDE00));
        assert_eq!(parse_base("0xd500"), Some(0xD500));
        assert_eq!(parse_base("d400"), None);
        assert_eq!(parse_base("d410"), None);
        assert_eq!(parse_base("d800"), None);
    }

    #[test]
    fn stereo_puts_first_left_second_right() {
        let mut chips = vec![(vec![0.5, 0.25], vec![]), (vec![0.1, 0.2], vec![])];
        let (mid, side) = mix(&mut chips, true);
        for k in 0..2 {
            let (l, r) = (mid[k] + side[k], mid[k] - side[k]);
            assert!((l - chips[0].0[k]).abs() < 1e-6);
            assert!((r - chips[1].0[k]).abs() < 1e-6);
        }
        let (mid, side) = mix(&mut chips, false);
        assert!(side.is_empty());
        assert!((mid[0] - 0.6).abs() < 1e-6);
    }
}
