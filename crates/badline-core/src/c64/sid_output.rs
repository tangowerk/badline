//! SID analog output, static part (M6c S2a): waveform and envelope DACs, voice zero
//! level and DC, mixer DC and the load the filter outputs put on the mixer, volume
//! stage. Fitted to lock-in level measurements of a real 6581 (U64 socket 1,
//! `xtask/probes/sidlevels.py`, SPEC "6581 output stage, static part"); the raw
//! measurements stay local.
//!
//! Units: 1 U = the step of one voice from waveform output $000 to $FFF at envelope
//! $FF. Per cycle a voice contributes `E[env] · (W[x] − zero)` (integer, 2^20 per U)
//! plus a DC that depends on the path: the unrouted voices and the mixer together add
//! `direct_dc[n]` (n = number of unrouted voices), each routed voice adds `filter_dc`
//! to the filter input. The mixer sums the unrouted voices, their DC and the filter
//! output and divides by the load of the selected filter outputs; the volume stage is affine
//! per volume setting: `gain[vol] · u + offset[vol]`. Everything up to the volume
//! stage is linear, so it is summed per cycle and applied once per output sample.

/// Fixed-point scale of the per-cycle mixer values (1 U = 2^20).
pub const UNIT: f64 = (1u64 << 20) as f64;

/// Fitted output profile of one chip.
#[derive(Clone, Copy, Debug)]
pub struct OutputProfile {
    /// Waveform DAC: R-2R ladder with leg ratio `wave_ladder` (2R/R, no termination;
    /// 0 = exact binary weights), bent by `wave_curve` · d (1 − d).
    pub wave_ladder: f64,
    pub wave_curve: f64,
    /// Envelope DAC, same form.
    pub env_ladder: f64,
    pub env_curve: f64,
    /// Voice output level that the envelope does not change (fraction of the
    /// $000-$FFF span, measured from $000).
    pub zero: f64,
    /// Envelope-independent DC of the unrouted voices plus the mixer's own DC, by the
    /// number of unrouted voices (U). Not additive on the 6581: each voice taken out of
    /// the direct path removes more DC than the one before (M6c S2d, `digi1`).
    pub direct_dc: [f64; 4],
    /// DC a routed voice adds to the filter input (U) – larger than its share of the
    /// direct DC (`digi1`: LP DC ≈ 0.28 U per routed silent voice at every FC).
    pub filter_dc: f64,
    /// Load of each selected filter output (LP, BP, HP) on the mixer: everything into
    /// the mixer is divided by 1 + Σ load.
    pub load: [f64; 3],
    /// Volume stage: output = gain[vol] · u + offset[vol] (U).
    pub vol_gain: [f64; 16],
    pub vol_offset: [f64; 16],
    /// Mixer compression (M6c S2b): above `comp_knee` (U, mixer input after the load)
    /// the slope falls to `comp_slope`, over a hyperbolic knee of width `comp_width`.
    pub comp_knee: f64,
    pub comp_slope: f64,
    pub comp_width: f64,
    /// Mixer polynomial before the knee (M6d, 8580): u + poly[0] u² + poly[1] u³ – the
    /// 8580 expands slightly at high levels (`dac1` gain_hi: a voice step grows with two
    /// other voices at $FFF).
    pub poly: [f64; 2],
    /// Output level of the chip relative to the 6581 (same board path): the 8580 puts
    /// out ~3.5 dB less per voice step (`lvlt1` tones on the U64, M6d S1).
    pub out_gain: f64,
}

/// Our 6581 (U64 socket 1, warm), fitted 2026-12-01 (SPEC "6581 output stage, static
/// part"): waveform DAC rms 0.23 % of full scale, envelope DAC rms 1.2 %.
pub const OUTPUT_6581: OutputProfile = OutputProfile {
    wave_ladder: 2.040,
    wave_curve: 0.1733,
    env_ladder: 2.294,
    env_curve: -0.0187,
    zero: 0.266,
    // `digi1` (all voices silent, vol 15 vs 0, filter mode 0): 0.03 / 0.45 / 0.77 /
    // 0.99 U with 0-3 unrouted voices (run drift ~5 %, anchored at the S2a idle level).
    direct_dc: [0.072, 0.487, 0.797, 1.027],
    filter_dc: 0.45,
    load: [0.150, 0.160, 0.115],
    // Signal gain per volume (AC steps at low mixer DC), relative to volume 15.
    vol_gain: [
        0.0, 0.0790, 0.1541, 0.2267, 0.3004, 0.3709, 0.4425, 0.5100, 0.6045, 0.6673, 0.7299,
        0.7882, 0.8455, 0.8990, 0.9516, 1.0,
    ],
    // Chosen so that volume steps at the idle mixer DC (all voices silent, 1.0268 U)
    // match the measured steps exactly – the $D418 digi levels.
    vol_offset: [
        0.0, -0.0064, -0.0021, 0.0011, 0.0032, 0.0042, 0.0040, 0.0035, 0.0033, 0.0018, 0.0006,
        -0.0005, -0.0010, -0.0014, -0.0009, 0.0,
    ],
    // A voice step shrinks to ~0.76-0.84 with two other voices at $FFF (every volume),
    // the three-voice level at volume 15 is ~5 % low (`dac1`; S2b).
    comp_knee: 2.35,
    comp_slope: 0.78,
    comp_width: 0.2,
    poly: [0.0; 2],
    out_gain: 1.0,
};

/// Our 8580 (U64 socket 2, warm), fitted 2026-12-01 to the lock-in runs `dc1` + `dac1`
/// (M6d S1, SPEC "8580 output stage"): 6.6 mU rms over all segments. Nearly ideal
/// ladders, voice zero at 0.58 of the span, small negative mixer DC (quiet $D418
/// digis), no mixer load, almost linear volume, slight expansion at high levels.
pub const OUTPUT_8580: OutputProfile = OutputProfile {
    wave_ladder: 1.9555,
    wave_curve: -0.0818,
    env_ladder: 2.4074,
    env_curve: 0.0,
    zero: 0.5816,
    // `digi1` (silent voices, vol 15 vs 0): additive on the 8580 – each voice carries
    // −0.0453 U of DC on either path (mixer DC +0.0087 U); routed, it comes out of LP
    // inverted (+0.049 U per voice at the output), BP/HP pass no DC.
    direct_dc: [0.0087, -0.0366, -0.0819, -0.1272],
    filter_dc: -0.042,
    load: [0.0; 3],
    vol_gain: [
        0.0084, 0.0663, 0.1324, 0.1974, 0.2701, 0.3351, 0.4012, 0.4664, 0.5344, 0.5996, 0.6661,
        0.7315, 0.8048, 0.8704, 0.9373, 1.0,
    ],
    vol_offset: [
        0.0149, 0.0139, 0.0119, 0.0100, 0.0083, 0.0067, 0.0054, 0.0042, 0.0030, 0.0021, 0.0013,
        0.0006, 0.0000, -0.0004, -0.0006, 0.0,
    ],
    comp_knee: 0.0,
    comp_slope: 1.0,
    comp_width: 0.0,
    // The lock-in steps suggested an expansion (u + 0.0012 u² + 0.087 u³: a voice step
    // grows with two other voices at $FFF), but at music levels it overshoots – three
    // coherent full-scale voices come out 1.2-1.7 dB too loud against the chip
    // (`lvlt1`). Left out (verify with a level model that fits both).
    poly: [0.0; 2],
    out_gain: 0.668,
};

/// The placeholder linear model (the 8580 before M6d; tests): ideal (binary) DACs, zero level at $B80, a
/// mixer DC of a quarter of a voice step, linear volume.
pub const OUTPUT_LINEAR: OutputProfile = OutputProfile {
    wave_ladder: 0.0,
    wave_curve: 0.0,
    env_ladder: 0.0,
    env_curve: 0.0,
    zero: 0xB80 as f64 / 4095.0,
    direct_dc: [0.2510; 4],
    filter_dc: 0.0,
    load: [0.0; 3],
    vol_gain: [
        0.0,
        1.0 / 15.0,
        2.0 / 15.0,
        3.0 / 15.0,
        4.0 / 15.0,
        5.0 / 15.0,
        6.0 / 15.0,
        7.0 / 15.0,
        8.0 / 15.0,
        9.0 / 15.0,
        10.0 / 15.0,
        11.0 / 15.0,
        12.0 / 15.0,
        13.0 / 15.0,
        14.0 / 15.0,
        1.0,
    ],
    vol_offset: [0.0; 16],
    comp_knee: 0.0,
    comp_slope: 1.0,
    comp_width: 0.0,
    poly: [0.0; 2],
    out_gain: 1.0,
};

/// Bit weights of an n-bit R-2R ladder (LSB first, summing to 1) with leg ratio `r`
/// (2R/R) and the MSB node as output, no termination at the LSB end. Nodal analysis
/// with superposition; Gaussian elimination keeps it to + − × ÷ (deterministic).
/// `r` = 0: exact binary weights.
pub fn ladder_weights(n: usize, r: f64) -> Vec<f64> {
    if r <= 0.0 {
        let full = ((1u32 << n) - 1) as f64;
        return (0..n).map(|i| (1u32 << i) as f64 / full).collect();
    }
    let mut w = Vec::with_capacity(n);
    for k in 0..n {
        // Tridiagonal system G v = b: node i has conductance 1/r to its bit and 1 to
        // each neighbour.
        let mut diag: Vec<f64> = (0..n)
            .map(|i| 1.0 / r + if i > 0 { 1.0 } else { 0.0 } + if i < n - 1 { 1.0 } else { 0.0 })
            .collect();
        let mut rhs: Vec<f64> = (0..n).map(|i| if i == k { 1.0 / r } else { 0.0 }).collect();
        // Thomas algorithm (off-diagonals are −1).
        for i in 1..n {
            let m = 1.0 / diag[i - 1];
            diag[i] -= m;
            rhs[i] += m * rhs[i - 1];
        }
        let mut v = vec![0.0; n];
        v[n - 1] = rhs[n - 1] / diag[n - 1];
        for i in (0..n - 1).rev() {
            v[i] = (rhs[i] + v[i + 1]) / diag[i];
        }
        w.push(v[n - 1]);
    }
    let sum: f64 = w.iter().sum();
    w.iter().map(|x| x / sum).collect()
}

fn dac(value: u32, weights: &[f64], curve: f64) -> f64 {
    let d: f64 = weights
        .iter()
        .enumerate()
        .filter(|(i, _)| value >> i & 1 != 0)
        .map(|(_, w)| w)
        .sum();
    d + curve * d * (1.0 - d)
}

/// Tables and constants derived from a profile.
#[derive(Clone, Debug)]
pub struct Output {
    pub profile: OutputProfile,
    /// Waveform DAC minus the zero level, 2^12 per U-span (`W[x]`). `i16` keeps the
    /// table at 8 KiB (per-cycle lookups, L1 pressure next to the waveform tables).
    pub wave: Box<[i16; 4096]>,
    /// Envelope DAC, 2^8 at $FF.
    pub env: [i16; 256],
    /// Direct-path DC by unrouted voice count and DC per routed voice (2^20 per U).
    pub direct_dc: [i32; 4],
    pub filter_dc: i32,
}

impl Output {
    pub fn new(profile: OutputProfile) -> Output {
        let ww = ladder_weights(12, profile.wave_ladder);
        let lo = dac(0, &ww, profile.wave_curve);
        let span = dac(4095, &ww, profile.wave_curve) - lo;
        let mut wave = Box::new([0i16; 4096]);
        for (x, w) in wave.iter_mut().enumerate() {
            let v = (dac(x as u32, &ww, profile.wave_curve) - lo) / span - profile.zero;
            *w = i16::try_from((v * 4096.0).round() as i32).expect("wave DAC fits i16");
        }
        let we = ladder_weights(8, profile.env_ladder);
        let top = dac(255, &we, profile.env_curve);
        let mut env = [0i16; 256];
        for (e, v) in env.iter_mut().enumerate() {
            *v = (dac(e as u32, &we, profile.env_curve) / top * 256.0).round() as i16;
        }
        Output {
            profile,
            wave,
            env,
            direct_dc: profile.direct_dc.map(|d| (d * UNIT).round() as i32),
            filter_dc: (profile.filter_dc * UNIT).round() as i32,
        }
    }

    /// 1 / (1 + Σ load) for the selected filter outputs (mode bits LP=1, BP=2, HP=4).
    pub fn inv_load(&self, mode: u8) -> f64 {
        let l: f64 = (0..3)
            .filter(|i| mode >> i & 1 != 0)
            .map(|i| self.profile.load[i])
            .sum();
        1.0 / (1.0 + l)
    }

    /// Mixer compression of a mixer input level `u` (U, after the load).
    #[inline]
    pub fn compress(&self, u: f64) -> f64 {
        let p = &self.profile;
        let u = u + u * u * (p.poly[0] + p.poly[1] * u);
        if p.comp_slope == 1.0 {
            return u;
        }
        let d = u - p.comp_knee;
        u - (1.0 - p.comp_slope) * 0.5 * (d + (d * d + p.comp_width * p.comp_width).sqrt())
    }

    /// Scale of filter output `i` in the mixer relative to its single-mode gain (the
    /// fitted filter gains already include their own load).
    pub fn out_scale(&self, i: usize) -> f64 {
        1.0 + self.profile.load[i]
    }
}

crate::fields!(OutputProfile {
    wave_ladder,
    wave_curve,
    env_ladder,
    env_curve,
    zero,
    direct_dc,
    filter_dc,
    load,
    vol_gain,
    vol_offset,
    comp_knee,
    comp_slope,
    comp_width,
    poly,
    out_gain,
});

crate::fields!(Output {
    profile,
    wave,
    env,
    direct_dc,
    filter_dc
});

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ladder_with_ideal_ratio_is_nearly_binary() {
        let w = ladder_weights(8, 2.0);
        for (i, x) in w.iter().enumerate() {
            let want = (1u32 << i) as f64 / 255.0;
            // No termination: the LSB end is off by one LSB's share.
            assert!((x - want).abs() < 0.01, "bit {i}: {x} vs {want}");
        }
    }

    #[test]
    fn wave_dac_of_the_6581_is_not_monotonic_at_the_msb() {
        let o = Output::new(OUTPUT_6581);
        // Measured: $7FC 0.548 > $800 0.533 (U).
        assert!(o.wave[0x7FC] > o.wave[0x800]);
        assert_eq!(o.wave[4095] - o.wave[0], 4096);
        assert_eq!(o.env[255], 256);
        assert_eq!(o.env[0], 0);
    }

    #[test]
    fn linear_profile_is_linear() {
        let o = Output::new(OUTPUT_LINEAR);
        for x in [0usize, 1, 0x7FF, 0x800, 4095] {
            let want = ((x as f64 / 4095.0 - OUTPUT_LINEAR.zero) * 4096.0).round() as i32;
            assert!((o.wave[x] as i32 - want).abs() <= 1, "{x}");
        }
        assert!((o.env[128] - 128).abs() <= 1);
    }
}
