//! VSync clock model: a straight line through the recent (refresh index, time)
//! observations. Gives the real refresh period (a "100 Hz" display may run at
//! 99.982 Hz), predicts future VSyncs and numbers them across missed observations
//! (a render stall skips callbacks, the display keeps counting).

use std::collections::VecDeque;

/// Observations in the fit (~2.4 s at 100 Hz).
const WINDOW: usize = 240;
/// An observation further than this many periods off the prediction is off the
/// grid: an outlier (a late render, a compositor hiccup – left out of the fit) or,
/// once [`RESTART_AFTER`] of them came in a row, a new refresh rate.
const RESTART_PERIODS: f64 = 0.4;
/// Off-grid observations (without two good ones in a row between them) that
/// restart the model. One late acquire followed by an early one used to restart it
/// with the early interval as the period – a sub-harmonic (3.8 ms for a 10 ms
/// display) that every later observation confirmed (M13 S2c).
const RESTART_AFTER: usize = 3;

#[derive(Clone, Debug)]
pub struct VsyncClock {
    /// Period estimate (s).
    period: f64,
    /// Fit: time = t0 + (index − i0) · period, through the window's centroid.
    t0: f64,
    i0: f64,
    samples: VecDeque<(i64, f64)>,
    /// Observations that restarted the model.
    restarts: u32,
    /// Observations since the first off-grid one (time, off-grid), until two good
    /// ones in a row clear them.
    pending: Vec<(f64, bool)>,
}

impl VsyncClock {
    /// `nominal`: the OS-reported (or assumed) refresh period, the first guess.
    pub fn new(nominal: f64) -> VsyncClock {
        VsyncClock {
            period: nominal,
            t0: 0.0,
            i0: 0.0,
            samples: VecDeque::with_capacity(WINDOW + 1),
            restarts: 0,
            pending: Vec::new(),
        }
    }

    pub fn period(&self) -> f64 {
        self.period
    }

    pub fn hz(&self) -> f64 {
        1.0 / self.period
    }

    /// Enough observations for a trustworthy period (≥ 1 s worth).
    pub fn settled(&self) -> bool {
        self.samples.len() as f64 * self.period >= 1.0
    }

    pub fn restarts(&self) -> u32 {
        self.restarts
    }

    /// Record a VSync at time `t` (s); returns its refresh index.
    pub fn observe(&mut self, t: f64) -> i64 {
        let Some(&(last_i, last_t)) = self.samples.back() else {
            self.push(0, t);
            return 0;
        };
        let n = ((t - last_t) / self.period).round().max(1.0);
        let idx = last_i + n as i64;
        let off = (t - self.predict(idx)) / self.period;
        let outlier = self.samples.len() >= 4 && off.abs() > RESTART_PERIODS;
        if !outlier {
            let good_before = self.pending.last().is_some_and(|p| !p.1);
            if good_before {
                self.pending.clear();
            } else if !self.pending.is_empty() {
                self.pending.push((t, false));
            }
            self.push(idx, t);
            return idx;
        }
        if self.pending.is_empty() {
            self.pending.push((last_t, false));
        }
        self.pending.push((t, true));
        if self.pending.iter().filter(|p| p.1).count() < RESTART_AFTER {
            // An outlier: not part of the fit.
            return idx;
        }
        // The display changed: start over from the median interval since the
        // last good observation (keep counting).
        self.restarts += 1;
        let mut iv: Vec<f64> = self.pending.windows(2).map(|w| w[1].0 - w[0].0).collect();
        iv.sort_by(f64::total_cmp);
        self.period = iv[iv.len() / 2];
        let pending = std::mem::take(&mut self.pending);
        self.samples.clear();
        let (mut i, mut prev) = (last_i, last_t);
        for &(pt, _) in &pending[1..] {
            i += ((pt - prev) / self.period).round().max(1.0) as i64;
            prev = pt;
            self.push(i, pt);
        }
        i
    }

    fn push(&mut self, idx: i64, t: f64) {
        self.samples.push_back((idx, t));
        if self.samples.len() > WINDOW {
            self.samples.pop_front();
        }
        self.fit();
    }

    /// Least-squares line through the window (keeps the old period until there are
    /// a few observations).
    fn fit(&mut self) {
        let n = self.samples.len() as f64;
        let (si, st) = self
            .samples
            .iter()
            .fold((0.0, 0.0), |(a, b), &(i, t)| (a + i as f64, b + t));
        let (mi, mt) = (si / n, st / n);
        if self.samples.len() >= 8 {
            let (mut sxy, mut sxx) = (0.0, 0.0);
            for &(i, t) in &self.samples {
                let di = i as f64 - mi;
                sxy += di * (t - mt);
                sxx += di * di;
            }
            if sxx > 0.0 {
                self.period = sxy / sxx;
            }
        }
        (self.i0, self.t0) = (mi, mt);
    }

    /// Predicted time of refresh `idx`.
    pub fn predict(&self, idx: i64) -> f64 {
        self.t0 + (idx as f64 - self.i0) * self.period
    }

    /// First refresh index at or after `t`.
    pub fn index_after(&self, t: f64) -> i64 {
        (self.i0 + (t - self.t0) / self.period).ceil() as i64
    }

    /// Latest observation.
    pub fn last(&self) -> Option<(i64, f64)> {
        self.samples.back().copied()
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// Small deterministic noise source for the synthetic clocks.
    pub(crate) struct Lcg(pub u64);
    impl Lcg {
        /// Uniform in [-1, 1).
        pub fn next(&mut self) -> f64 {
            self.0 = self
                .0
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            (self.0 >> 11) as f64 / (1u64 << 52) as f64 - 1.0
        }
    }

    #[test]
    fn finds_the_real_period_through_jitter() {
        let real = 1.0 / 99.982;
        let mut c = VsyncClock::new(1.0 / 100.0);
        let mut rng = Lcg(1);
        for i in 0..1000 {
            let t = 3.0 + i as f64 * real + rng.next() * 0.0005;
            assert_eq!(c.observe(t), i);
        }
        assert!((c.hz() - 99.982).abs() < 0.005, "{}", c.hz());
        let p = c.predict(1100);
        assert!((p - (3.0 + 1100.0 * real)).abs() < 0.0003);
        assert_eq!(c.index_after(3.0 + 1100.0 * real - 0.001), 1100);
    }

    #[test]
    fn counts_through_missed_observations() {
        let real = 1.0 / 60.0;
        let mut c = VsyncClock::new(real);
        let mut idx = Vec::new();
        for i in (0..200).filter(|i| !(50..53).contains(i) && i % 17 != 5) {
            idx.push((i, c.observe(i as f64 * real)));
        }
        for (want, got) in idx {
            assert_eq!(want, got);
        }
        assert_eq!(c.restarts(), 0);
    }

    #[test]
    fn late_then_early_observation_is_no_rate_change() {
        // A render stall delays one acquire by 6 ms, the next comes early (the
        // swapchain image was already free): the clock keeps its period and grid.
        let real = 0.010;
        let mut c = VsyncClock::new(real);
        for i in 0..300 {
            let t = match i {
                200 => 200.6 * real,
                _ => i as f64 * real,
            };
            let idx = c.observe(t);
            if i != 200 {
                assert_eq!(idx, i);
            }
        }
        assert_eq!(c.restarts(), 0);
        assert!((c.hz() - 100.0).abs() < 0.01, "{}", c.hz());
        assert!(c.settled());
    }

    #[test]
    fn restarts_on_a_rate_change() {
        let mut c = VsyncClock::new(1.0 / 100.0);
        let mut t = 0.0;
        for _ in 0..300 {
            c.observe(t);
            t += 0.01;
        }
        for _ in 0..300 {
            t += 1.0 / 120.0;
            c.observe(t);
        }
        assert!(c.restarts() >= 1);
        assert!((c.hz() - 120.0).abs() < 0.01, "{}", c.hz());
    }
}
