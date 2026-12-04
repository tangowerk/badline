//! SID filter (M6c): two-integrator state-variable filter run every φ2 cycle in fixed
//! point. The parameters are fitted to noise sweeps of a real 6581 (U64 socket 1,
//! `cargo xtask u64-filter`, SPEC "6581 filter model"); the raw measurements stay local.
//!
//! The chip's outputs are not those of an ideal SVF: its band- and high-pass outputs
//! keep a floor below the cutoff, as from lossy integrators w/(s + a). Measured
//! magnitudes fit
//!   LP = f0²/D, BP = f0 (s + a)/D, HP = (s + a)²/D, D = s² + s f0/Q + f0²,
//! which is an ideal SVF (f0, Q) with the outputs mixed:
//!   BP = bp + k lp, HP = hp + 2k bp + k² lp, k = a/f0.
//! Each selected output then has its own gain into the mixer; BP enters inverted
//! against LP/HP, and LP/HP are inverted against the unfiltered voices (DC level
//! measurements, M6c S2a).

use super::sid::{CLOCK_HZ, ClockHz};

/// Fixed-point scale of the integrator coefficient and the damping (Q24).
const ONE: i64 = 1 << 24;
/// Filter input units per U (`sid_output::UNIT`).
const UNIT_IN: f64 = (1u64 << 20) as f64;

/// Fitted filter profile of one chip (SPEC "6581 filter model").
#[derive(Clone, Copy, Debug)]
pub struct FilterProfile {
    /// Cutoff (Hz): l = span · width · ln(1 + exp((dac − knee) / width)),
    /// f0 = base + l / (1 + l / sat) – flat at the low end, exponential through the
    /// knee, nearly linear above it, bending over at the top.
    pub base: f64,
    pub span: f64,
    pub knee: f64,
    pub width: f64,
    pub sat: f64,
    /// FC DAC weight errors of bits 6-9 (relative; bit 10 is the reference, bits 0-5
    /// are taken as ideal – not identifiable from the sweep grid).
    pub bits: [f64; 4],
    /// ln f0 correction over FC and RES (the resonance pulls the cutoff up in the knee).
    pub f0_fc: Smooth,
    /// Q per resonance setting (before the FC factor).
    pub q: [f64; 16],
    /// FC dependence of ln Q, of the loss k = a/f0, and of the LP/BP/HP output gains
    /// (dB, relative to the unfiltered path) – see `Smooth`.
    pub q_fc: Smooth,
    pub loss_fc: Smooth,
    pub gl_fc: Smooth,
    pub gb_fc: Smooth,
    pub gh_fc: Smooth,
    /// Level/DC dependence (M6c S2b), relative to the operating point of the sweeps
    /// the static profile was fitted to.
    pub level: Level,
}

/// Operating-point dependence of the filter (M6c S2b, SPEC "6581 filter, level and DC").
/// The filter input is tracked as a smoothed mean μ and standard deviation σ (U); the
/// static profile holds at (`mu_ref`, `sigma_ref`) – one noise voice at sustain 8.
#[derive(Clone, Copy, Debug)]
pub struct Level {
    pub mu_ref: f64,
    pub sigma_ref: f64,
    /// DC per routed voice beyond the first that the voice-level accounting misses (U).
    pub route_dc: f64,
    /// Cutoff knee: shifted up by `knee_shift` · Δμ (DAC units), its width is
    /// width · sqrt(floor + (1 − floor) (σ/σref)²) widened by `knee_widen` · Δμ.
    pub knee_shift: f64,
    pub knee_widen: f64,
    pub width_floor: f64,
    /// ln Q += q_dc · Δμ · exp(−((dac − q_at)/q_width)²).
    pub q_dc: f64,
    pub q_at: f64,
    pub q_width: f64,
    /// LP/HP output gain (dB) per U of Δμ and of Δσ.
    pub gl_dc: f64,
    pub gl_sigma: f64,
    pub gh_dc: f64,
    pub gh_sigma: f64,
}

impl Level {
    /// No dependence (the static profile everywhere).
    pub const NONE: Level = Level {
        mu_ref: 0.0,
        sigma_ref: 1.0,
        route_dc: 0.0,
        knee_shift: 0.0,
        knee_widen: 0.0,
        width_floor: 1.0,
        q_dc: 0.0,
        q_at: 0.0,
        q_width: 1.0,
        gl_dc: 0.0,
        gl_sigma: 0.0,
        gh_dc: 0.0,
        gh_sigma: 0.0,
    };
}

impl FilterProfile {
    /// The FC DAC output in ideal-LSB units.
    pub fn dac(&self, fc: u16) -> f64 {
        let mut v = (fc & 63) as f64 + ((fc >> 10) & 1) as f64 * 1024.0;
        for (k, e) in self.bits.iter().enumerate() {
            let i = k + 6;
            v += ((fc >> i) & 1) as f64 * (1u32 << i) as f64 * (1.0 + e);
        }
        v
    }

    /// Cutoff (Hz) at the reference operating point.
    pub fn cutoff(&self, fc: u16, res: u8) -> f64 {
        self.cutoff_at(fc, res, self.level.mu_ref, self.level.sigma_ref)
    }

    /// Cutoff (Hz) with the filter input at mean `mu` and deviation `sigma` (U, `mu`
    /// including `route_dc`).
    pub fn cutoff_at(&self, fc: u16, res: u8, mu: f64, sigma: f64) -> f64 {
        let r = (res & 15) as f64 / 15.0;
        let dac = self.dac(fc);
        self.cutoff_base(dac, mu, sigma) * self.f0_fc.eval(dac, r).exp()
    }

    fn cutoff_base(&self, dac: f64, mu: f64, sigma: f64) -> f64 {
        let lv = &self.level;
        let dm = mu - lv.mu_ref;
        let s = sigma / lv.sigma_ref;
        let wf = lv.width_floor;
        let width = (self.width * self.width * (wf + (1.0 - wf) * s * s)
            + (lv.knee_widen * dm).powi(2))
        .sqrt();
        let x = (dac - self.knee - lv.knee_shift * dm) / width;
        // softplus without overflow for large x
        let sp = if x > 30.0 { x } else { x.exp().ln_1p() };
        let l = self.span * width * sp;
        self.base + l / (1.0 + l / self.sat)
    }

    pub fn resonance(&self, fc: u16, res: u8) -> f64 {
        let r = (res & 15) as f64 / 15.0;
        self.q[res as usize & 15] * self.q_fc.eval(self.dac(fc), r).exp()
    }

    /// Integrator loss k = a/f0.
    pub fn loss(&self, fc: u16, res: u8) -> f64 {
        self.loss_fc.eval(self.dac(fc), (res & 15) as f64 / 15.0)
    }

    /// Linear LP/BP/HP output gains.
    pub fn gains(&self, fc: u16, res: u8) -> [f64; 3] {
        let (x, r) = (self.dac(fc), (res & 15) as f64 / 15.0);
        [&self.gl_fc, &self.gb_fc, &self.gh_fc].map(|s| 10f64.powf(s.eval(x, r) / 20.0))
    }
}

/// Smooth correction over the FC DAC value x and the resonance r = RES/15:
/// a + b·r + (c + d·r)·exp(−((x − mu)/sigma)²) + e / (1 + exp(−(x − xs)/ws)).
#[derive(Clone, Copy, Debug)]
pub struct Smooth(pub [f64; 9]);

impl Smooth {
    pub fn eval(&self, x: f64, r: f64) -> f64 {
        let [a, b, c, d, mu, sigma, e, xs, ws] = self.0;
        let z = (x - mu) / sigma;
        let t = ((x - xs) / ws).clamp(-50.0, 50.0);
        a + b * r + (c + d * r) * (-z * z).exp() + e / (1.0 + (-t).exp())
    }
}

/// Our 6581 (U64 socket 1, warm), fitted 2026-12-01 (SPEC "6581 filter model").
pub const FILTER_6581: FilterProfile = FilterProfile {
    base: 258.77,
    span: 37.2159,
    knee: 1329.28,
    width: 133.60,
    sat: 79585.0,
    bits: [0.1093, 0.0981, 0.0488, 0.0355],
    q: [
        1.076, 1.101, 1.128, 1.159, 1.194, 1.233, 1.278, 1.328, 1.385, 1.451, 1.526, 1.614, 1.716,
        1.838, 1.983, 2.161,
    ],
    f0_fc: Smooth([
        0.029485, -0.04533, -0.092194, 0.16133, 1221.8, 239.51, -0.01189, 424.6, -0.53456,
    ]),
    q_fc: Smooth([
        0.0, 0.0, -0.34361, 0.08359, 1024.6, 336.46, -0.084024, 1572.2, -57.182,
    ]),
    loss_fc: Smooth([
        0.30234, 0.012052, 0.13665, 0.036019, 1016.4, 202.46, -0.071696, 868.17, 3.1029,
    ]),
    gl_fc: Smooth([
        -4.8584, 1.0819, -1.6526, 1.5851, 978.38, 244.57, -0.19961, 1016.9, -0.055075,
    ]),
    gb_fc: Smooth([
        -6.9416, 1.0969, 3.598, -0.1132, 1109.0, 340.13, -1.5919, 1867.1, 126.93,
    ]),
    gh_fc: Smooth([
        -7.493, -0.0097022, -0.11804, -0.08975, 977.79, 108.01, -1.1481, 2039.1, 81.216,
    ]), // Fitted 2026-12-01 to the level/DC sweeps lvl1s2, lvl3, dclo/dcmid/dchi and ctl8
    // (cutoff rms 14 % over all of them vs 40 % for the static profile). S2d: a routed
    // voice adds `OUTPUT_6581.filter_dc` = 0.45 U (was 0.25) to the input, so μref and
    // `route_dc` moved by 0.2 U – Δμ, and with it the fit, is unchanged.
    level: Level {
        mu_ref: 0.583,
        sigma_ref: 0.146,
        route_dc: 0.279,
        knee_shift: 77.0,
        knee_widen: 65.0,
        width_floor: 0.724,
        q_dc: -0.19,
        q_at: 1400.0,
        q_width: 200.0,
        gl_dc: -2.06,
        gl_sigma: -1.11,
        gh_dc: -1.13,
        gh_sigma: 3.32,
    },
};

/// Our 8580 (U64 socket 2, 22 nF, warm), fitted 2026-12-01 to the `f40` sweep (second run; M6d S1,
/// SPEC "8580 filter model"): cutoff nearly linear in FC (~6.1 Hz per step, FC 2047 →
/// 12.1 kHz), Q 0.74 … 2.09, outputs within ~±2 dB of the unfiltered path, small loss.
/// Smooth corrections are fitted with their bump/step amplitudes regularized.
pub const FILTER_8580: FilterProfile = FilterProfile {
    base: -38.43,
    span: 6.0957,
    knee: -6.16,
    width: 4.05,
    sat: 420956.0,
    bits: [-0.0077, -0.0065, 0.0101, 0.0146],
    q: [
        0.675, 0.728, 0.786, 0.850, 0.921, 1.000, 1.087, 1.183, 1.288, 1.403, 1.528, 1.662, 1.804,
        1.951, 2.101, 2.248,
    ],
    f0_fc: Smooth([
        0.046173, -0.092358, -0.053212, 0.10635, 1474.5, 1583.7, 0.0002352, 186277.7, -79510.3,
    ]),
    q_fc: Smooth([
        0.0, 0.0, -0.05713, -0.1726, 2073.2, 1471.9, -0.052032, 61.243, -0.045268,
    ]),
    // No integrator loss: the fitted k (~3-5 %) let BP pass DC, the chip's BP does not
    // (`dc1` mixed modes, routed $000/$FFF voice); the BP floor it modelled is ~30 dB
    // below the peak.
    loss_fc: Smooth([0.0, 0.0, 0.0, 0.0, 1000.0, 100.0, 0.0, 1000.0, 100.0]),
    gl_fc: Smooth([
        1.4069, 1.8102, -0.73085, -2.0296, 1234.6, 1509.1, -0.80193, 1771.2, 187.04,
    ]),
    gb_fc: Smooth([
        0.43446, 0.078952, 0.29718, -0.39492, 681.87, 406.73, -0.171, 1721.9, 416.59,
    ]),
    gh_fc: Smooth([
        -0.57409, 0.17273, 0.98913, -0.35346, 508.22, 488.65, 2.7232, 881.13, 317.92,
    ]),
    level: Level::NONE,
};

#[derive(Clone, Debug)]
pub struct Filter {
    /// Boxed: keeps the hot state of `Filter`/`Sid` compact.
    pub profile: Box<FilterProfile>,
    /// Integrator states (voice-output units × 2^8).
    lp: i64,
    bp: i64,
    /// 2 sin(π f0 / clock), Q24.
    w: i64,
    /// Chip clock the coefficients are computed for.
    clock: ClockHz,
    /// 1/Q, Q24.
    d: i64,
    /// w + d, Q24.
    wd: i64,
    /// Output mix per state (lp, bp, hp), Q24, from mode bits, gains and loss.
    c: [i64; 3],
    /// Mixer-side scale per output (LP, BP, HP): undoes the own-mode mixer load that the
    /// fitted gains include (`Output::out_scale`).
    out_scale: [f64; 3],
    /// Per-cycle states summed since the last `take` (the output mix is linear, so it
    /// is applied once per output sample, and on coefficient changes).
    acc: [i64; 3],
    /// Mixed output of earlier coefficient periods since the last `take`.
    pending: i64,
    fc: u16,
    res: u8,
    mode: u8,
    /// Per-setting values (`update`) the operating point modulates (`apply`).
    set_dac: f64,
    set_f0_corr: f64,
    set_q: f64,
    set_k: f64,
    set_gains: [f64; 3],
    /// Operating point tracking: input sum and square sum of the current block,
    /// cycles left in it, smoothed mean and mean square (U, U²), routed voice count.
    sx: i64,
    sxx: i64,
    blk: u32,
    mu: f64,
    m2: f64,
    routed: u8,
    /// Operating point the coefficients were computed for (Δμ, σ).
    op: (f64, f64),
    /// The level corrections are measured on AC signals; the DC level through the
    /// filter follows the static gains (S2a level probes). `dc_corr` = static minus
    /// corrected lp coefficient (Q24), applied to the tracked DC of the lp state
    /// (`lp_dc`, state units) over the cycles since the last mix (`mark` = `blk` then).
    dc_corr: i64,
    lp_dc: i64,
    mark: u32,
}

/// Cycles per operating-point block and the smoothing per block (τ ≈ 8 blocks ≈ 8 ms).
const BLOCK: u32 = 1024;
const SMOOTH: f64 = 1.0 / 8.0;
/// Recompute the coefficients when Δμ or σ moved by more than this (U).
const OP_STEP: f64 = 0.01;

impl Filter {
    pub fn new(profile: FilterProfile) -> Filter {
        let mut f = Filter {
            profile: Box::new(profile),
            lp: 0,
            bp: 0,
            w: 0,
            clock: ClockHz(CLOCK_HZ),
            d: 0,
            wd: 0,
            c: [0; 3],
            out_scale: [1.0; 3],
            acc: [0; 3],
            pending: 0,
            fc: 0,
            res: 0,
            mode: 0,
            set_dac: 0.0,
            set_f0_corr: 1.0,
            set_q: 1.0,
            set_k: 0.0,
            set_gains: [0.0; 3],
            sx: 0,
            sxx: 0,
            blk: BLOCK,
            mu: 0.0,
            m2: 0.0,
            routed: 0,
            op: (0.0, 0.0),
            dc_corr: 0,
            lp_dc: 0,
            mark: BLOCK,
        };
        f.op = f.target_op();
        f.update();
        f
    }

    /// Registers changed: FC (11 bit), resonance (0-15), mode bits (LP=1, BP=2, HP=4).
    pub fn set(&mut self, fc: u16, res: u8, mode: u8) {
        if (fc, res, mode) != (self.fc, self.res, self.mode) {
            self.pending += self.mixed();
            (self.fc, self.res, self.mode) = (fc, res, mode);
            self.update();
        }
    }

    /// Mixer-side scale per output (see `out_scale`).
    pub fn set_out_scale(&mut self, scale: [f64; 3]) {
        if scale != self.out_scale {
            self.pending += self.mixed();
            self.out_scale = scale;
            self.update();
        }
    }

    /// Number of routed voices (the operating point's DC depends on it).
    pub fn set_routed(&mut self, n: u8) {
        if n != self.routed {
            self.routed = n;
            self.operate();
        }
    }

    /// Per-setting values, then the coefficients at the current operating point.
    fn update(&mut self) {
        let p = &self.profile;
        let r = (self.res & 15) as f64 / 15.0;
        self.set_dac = p.dac(self.fc);
        self.set_f0_corr = p.f0_fc.eval(self.set_dac, r).exp();
        self.set_q = p.resonance(self.fc, self.res);
        self.set_k = p.loss(self.fc, self.res);
        self.set_gains = p.gains(self.fc, self.res);
        self.apply();
    }

    /// Operating point (Δμ, σ) from the smoothed input statistics.
    fn target_op(&self) -> (f64, f64) {
        let lv = &self.profile.level;
        let extra = self.routed.saturating_sub(1) as f64 * lv.route_dc;
        let sigma = (self.m2 - self.mu * self.mu).max(0.0).sqrt();
        (self.mu + extra - lv.mu_ref, sigma)
    }

    /// End of a tracking block: fold it into the smoothed statistics and recompute the
    /// coefficients if the operating point moved.
    #[cold]
    #[inline(never)]
    fn block(&mut self) {
        let n = BLOCK as f64;
        let m = self.sx as f64 / (n * UNIT_IN);
        let q = self.sxx as f64 / (n * UNIT_IN * UNIT_IN);
        // cycles of this block so far go with the old DC estimate
        self.pending += self.mixed();
        (self.sx, self.sxx, self.blk) = (0, 0, BLOCK);
        self.mark = BLOCK;
        self.mu += SMOOTH * (m - self.mu);
        self.lp_dc = (self.mu * UNIT_IN * 256.0).round() as i64;
        self.m2 += SMOOTH * (q - self.m2);
        self.operate();
    }

    fn operate(&mut self) {
        let t = self.target_op();
        if (t.0 - self.op.0).abs() > OP_STEP || (t.1 - self.op.1).abs() > OP_STEP {
            self.pending += self.mixed();
            self.op = t;
            self.apply();
        }
    }

    /// Set the chip clock (Hz): the coefficients keep the cutoff in Hz.
    pub fn set_clock(&mut self, hz: u64) {
        if self.clock.0 != hz {
            self.clock = ClockHz(hz);
            self.apply();
        }
    }

    /// Chip clock the coefficients are computed for (Hz).
    pub fn clock_hz(&self) -> u64 {
        self.clock.0
    }

    /// Coefficients from the per-setting values and the operating point.
    fn apply(&mut self) {
        let p = &self.profile;
        let lv = &p.level;
        let (dm, sigma) = self.op;
        let mu = dm + lv.mu_ref;
        let ds = sigma - lv.sigma_ref;
        let f0 = p.cutoff_base(self.set_dac, mu, sigma) * self.set_f0_corr;
        let w = 2.0 * (std::f64::consts::PI * f0 / self.clock.0 as f64).sin();
        self.w = (w * ONE as f64).round() as i64;
        let z = (self.set_dac - lv.q_at) / lv.q_width;
        let q = self.set_q * (lv.q_dc * dm * (-z * z).exp()).exp();
        self.d = (ONE as f64 / q).round() as i64;
        self.wd = self.w + self.d;
        let k = self.set_k;
        let [gl, gb, gh] = self.set_gains;
        let gl = gl * 10f64.powf((lv.gl_dc * dm + lv.gl_sigma * ds) / 20.0);
        let gh = gh * 10f64.powf((lv.gh_dc * dm + lv.gh_sigma * ds) / 20.0);
        let (l, b, h) = (
            (self.mode & 1) as f64 * self.out_scale[0],
            ((self.mode >> 1) & 1) as f64 * self.out_scale[1],
            ((self.mode >> 2) & 1) as f64 * self.out_scale[2],
        );
        // The chip's band-pass output is inverted against LP and HP (mixed modes:
        // LP+BP+HP 3.9 → 2.2 dB rms against the sweeps), and LP/HP are inverted against
        // the unfiltered voices (a routed $FFF voice lowers the LP-mode DC level).
        let c = [
            -(gl * l - gb * k * b + gh * k * k * h),
            -(-gb * b + 2.0 * gh * k * h),
            -(gh * h),
        ];
        self.c = c.map(|x| (x * ONE as f64).round() as i64);
        let [sl, sb, sh] = self.set_gains;
        let c0 = -(sl * l - sb * k * b + sh * k * k * h);
        self.dc_corr = (c0 * ONE as f64).round() as i64 - self.c[0];
    }

    /// States have decayed to (near) zero: with no input the filter can be skipped.
    #[inline(always)]
    pub fn idle(&self) -> bool {
        self.lp.abs() < 256 && self.bp.abs() < 256
    }

    /// Drop the state (input gone and decayed).
    #[inline(always)]
    pub fn clear(&mut self) {
        self.lp = 0;
        self.bp = 0;
    }

    /// One cycle with input `x` (voice-output units).
    #[inline(always)]
    pub fn clock(&mut self, x: i32) {
        self.clock_free(x);
        self.advance(1);
    }

    /// Cycles left until the next operating-point block.
    #[inline(always)]
    pub fn block_left(&self) -> u32 {
        self.blk
    }

    /// Count `k` cycles clocked with `clock_free` (at most `block_left`).
    #[inline(always)]
    pub fn advance(&mut self, k: u32) {
        self.blk -= k;
        if self.blk == 0 {
            self.block();
        }
    }

    /// One cycle without the block count – the caller counts the cycles with
    /// `advance`, so the block boundary is never crossed inside a run.
    #[inline(always)]
    pub fn clock_free(&mut self, x: i32) {
        let xi = x as i64;
        // Chamberlin form (lp from the old bp, hp from the new lp, bp from hp) with
        // hp = x − (lp + w·bp) − d·bp folded into one product: shorter dependency chain
        // per cycle (the loop is latency-bound).
        let (lp, bp) = (self.lp, self.bp);
        let hp = (xi << 8) - lp - ((self.wd * bp) >> 24);
        self.lp = lp + ((self.w * bp) >> 24);
        self.bp = bp + ((self.w * hp) >> 24);
        self.acc[0] += self.lp;
        self.acc[1] += self.bp;
        self.acc[2] += hp;
        self.sx += xi;
        self.sxx += xi * xi;
    }

    /// Accumulated states mixed with the current coefficients (voice-output units).
    fn mixed(&mut self) -> i64 {
        let [l, b, h] = std::mem::take(&mut self.acc);
        // cycles since the last mix (a mix happens at least once per block)
        let n = (self.mark - self.blk) as i128;
        self.mark = self.blk;
        let out = self.c[0] as i128 * l as i128
            + self.c[1] as i128 * b as i128
            + self.c[2] as i128 * h as i128
            + self.dc_corr as i128 * self.lp_dc as i128 * n;
        (out >> 32) as i64
    }

    /// Sum of the filter output over the cycles since the last call (voice-output units).
    pub fn take(&mut self) -> i64 {
        let m = self.mixed();
        std::mem::take(&mut self.pending) + m
    }
}

crate::fields!(FilterProfile {
    base,
    span,
    knee,
    width,
    sat,
    bits,
    f0_fc,
    q,
    q_fc,
    loss_fc,
    gl_fc,
    gb_fc,
    gh_fc,
    level,
});

crate::fields!(Level {
    mu_ref,
    sigma_ref,
    route_dc,
    knee_shift,
    knee_widen,
    width_floor,
    q_dc,
    q_at,
    q_width,
    gl_dc,
    gl_sigma,
    gh_dc,
    gh_sigma,
});

impl crate::state::Field for Smooth {
    fn field(&mut self, s: &mut crate::state::Snap) {
        self.0.field(s);
    }
}

crate::fields!(Filter {
    profile,
    lp,
    bp,
    w,
    clock,
    d,
    wd,
    c,
    out_scale,
    acc,
    pending,
    fc,
    res,
    mode,
    set_dac,
    set_f0_corr,
    set_q,
    set_k,
    set_gains,
    sx,
    sxx,
    blk,
    mu,
    m2,
    routed,
    op,
    dc_corr,
    lp_dc,
    mark,
});

#[cfg(test)]
mod tests {
    use super::*;

    /// The static profile (no level/DC dependence).
    fn stat() -> FilterProfile {
        FilterProfile {
            level: Level::NONE,
            ..FILTER_6581
        }
    }

    /// Run a sine of `hz` through the filter; returns the output/input amplitude ratio.
    fn gain(f: &mut Filter, hz: f64) -> f64 {
        let n = (CLOCK_HZ as f64 / hz * 40.0) as usize;
        let mut peak = 0i32;
        for i in 0..n {
            let x = (100_000.0
                * (2.0 * std::f64::consts::PI * hz * i as f64 / CLOCK_HZ as f64).sin())
                as i32;
            f.clock(x);
            let y = f.take() as i32;
            if i > n / 2 {
                peak = peak.max(y.abs());
            }
        }
        peak as f64 / 100_000.0
    }

    #[test]
    fn modes_follow_the_fitted_profile() {
        let p = stat();
        let fc = 1400;
        let f0 = p.cutoff(fc, 0);
        let g = p.gains(fc, 0);
        let k = p.loss(fc, 0);
        let mut f = Filter::new(p);
        f.set(fc, 0, 1);
        // LP: passband gain, stopband falls 12 dB/octave
        assert!((gain(&mut f, f0 / 20.0) / g[0] - 1.0).abs() < 0.05);
        assert!(gain(&mut f, f0 * 8.0) < g[0] / 40.0);
        // HP: the reverse
        f.set(fc, 0, 4);
        assert!((gain(&mut f, f0 * 10.0) / g[2] - 1.0).abs() < 0.1);
        // BP: keeps the loss floor k below the cutoff
        f.set(fc, 0, 2);
        let floor = gain(&mut f, f0 / 30.0) / g[1];
        assert!((floor / k - 1.0).abs() < 0.15, "BP floor {floor}");
    }

    #[test]
    fn resonance_raises_the_peak() {
        let p = stat();
        let fc = 1600;
        let f0 = p.cutoff(fc, 0);
        let mut f = Filter::new(p);
        f.set(fc, 0, 1);
        let low = gain(&mut f, f0);
        f.set(fc, 15, 1);
        let high = gain(&mut f, f0);
        let want =
            p.resonance(fc, 15) * p.gains(fc, 15)[0] / (p.resonance(fc, 0) * p.gains(fc, 0)[0]);
        assert!((high / low / want - 1.0).abs() < 0.1, "{low} {high} {want}");
    }

    #[test]
    fn cutoff_is_monotonic_where_measured() {
        let p = stat();
        assert!(p.cutoff(0, 0) > 150.0 && p.cutoff(0, 0) < 400.0);
        assert!(p.cutoff(2047, 0) > 15_000.0);
        assert!(p.cutoff(1536, 0) > p.cutoff(1024, 0));
    }
}

#[cfg(test)]
mod level_tests {
    use super::*;

    #[test]
    fn level_and_dc_move_the_cutoff_like_the_chip() {
        let p = FILTER_6581;
        let lv = p.level;
        let f = |fc, mu, s| p.cutoff_at(fc, 0, mu, s);
        // reference point = static profile
        assert_eq!(f(1024, lv.mu_ref, lv.sigma_ref), p.cutoff(1024, 0));
        // small signals: knee sharper, lower cutoff (lvl1s2: 572 Hz vs 750 Hz)
        assert!(f(1024, 0.486, 0.04) < 0.85 * f(1024, lv.mu_ref, lv.sigma_ref));
        // DC lowers the cutoff above the knee (dchi FC 1536: 5.8-6.4 kHz vs 8.6 kHz)
        let hi = f(1536, lv.mu_ref + 0.984 + lv.route_dc, 0.146);
        assert!(hi < 0.8 * f(1536, lv.mu_ref, lv.sigma_ref), "{hi}");
        // loud input opens the knee (lvl3 FC 1024: 2.2 kHz)
        assert!(f(1024, lv.mu_ref + 1.15 + 2.0 * lv.route_dc, 0.5) > 1500.0);
    }

    #[test]
    fn operating_point_follows_the_input() {
        let mut f = Filter::new(FILTER_6581);
        f.set_routed(1);
        f.set(1536, 0, 1);
        let w_quiet = f.w;
        // a large DC input lowers the cutoff once the tracker has caught up
        for _ in 0..200_000 {
            f.clock((1.4 * UNIT_IN) as i32);
        }
        assert!(f.w < w_quiet * 9 / 10, "{} {}", f.w, w_quiet);
    }
}
