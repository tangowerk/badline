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

use super::sid::CLOCK_HZ;

/// Fixed-point scale of the integrator coefficient and the damping (Q24).
const ONE: i64 = 1 << 24;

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

    pub fn cutoff(&self, fc: u16, res: u8) -> f64 {
        let r = (res & 15) as f64 / 15.0;
        self.cutoff_base(fc) * self.f0_fc.eval(self.dac(fc), r).exp()
    }

    fn cutoff_base(&self, fc: u16) -> f64 {
        let x = (self.dac(fc) - self.knee) / self.width;
        // softplus without overflow for large x
        let sp = if x > 30.0 { x } else { x.exp().ln_1p() };
        let l = self.span * self.width * sp;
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
    ]),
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
}

impl Filter {
    pub fn new(profile: FilterProfile) -> Filter {
        let mut f = Filter {
            profile: Box::new(profile),
            lp: 0,
            bp: 0,
            w: 0,
            d: 0,
            wd: 0,
            c: [0; 3],
            out_scale: [1.0; 3],
            acc: [0; 3],
            pending: 0,
            fc: 0,
            res: 0,
            mode: 0,
        };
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

    fn update(&mut self) {
        let p = &self.profile;
        let f0 = p.cutoff(self.fc, self.res);
        let w = 2.0 * (std::f64::consts::PI * f0 / CLOCK_HZ as f64).sin();
        self.w = (w * ONE as f64).round() as i64;
        self.d = (ONE as f64 / p.resonance(self.fc, self.res)).round() as i64;
        self.wd = self.w + self.d;
        let k = p.loss(self.fc, self.res);
        let [gl, gb, gh] = p.gains(self.fc, self.res);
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
        // Chamberlin form (lp from the old bp, hp from the new lp, bp from hp) with
        // hp = x − (lp + w·bp) − d·bp folded into one product: shorter dependency chain
        // per cycle (the loop is latency-bound).
        let (lp, bp) = (self.lp, self.bp);
        let hp = ((x as i64) << 8) - lp - ((self.wd * bp) >> 24);
        self.lp = lp + ((self.w * bp) >> 24);
        self.bp = bp + ((self.w * hp) >> 24);
        self.acc[0] += self.lp;
        self.acc[1] += self.bp;
        self.acc[2] += hp;
    }

    /// Accumulated states mixed with the current coefficients (voice-output units).
    fn mixed(&mut self) -> i64 {
        let [l, b, h] = std::mem::take(&mut self.acc);
        let out = self.c[0] as i128 * l as i128
            + self.c[1] as i128 * b as i128
            + self.c[2] as i128 * h as i128;
        (out >> 32) as i64
    }

    /// Sum of the filter output over the cycles since the last call (voice-output units).
    pub fn take(&mut self) -> i64 {
        let m = self.mixed();
        std::mem::take(&mut self.pending) + m
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
        let p = FILTER_6581;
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
        let p = FILTER_6581;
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
        let p = FILTER_6581;
        assert!(p.cutoff(0, 0) > 150.0 && p.cutoff(0, 0) < 400.0);
        assert!(p.cutoff(2047, 0) > 15_000.0);
        assert!(p.cutoff(1536, 0) > p.cutoff(1024, 0));
    }
}
