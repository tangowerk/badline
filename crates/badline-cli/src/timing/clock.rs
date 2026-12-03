//! VSync clock model: a straight line through the recent (refresh index, time)
//! observations. Gives the real refresh period (a "100 Hz" display may run at
//! 99.982 Hz), predicts future VSyncs and numbers them across missed observations
//! (a render stall skips callbacks, the display keeps counting).

use std::collections::VecDeque;

/// Observations in the fit (~2.4 s at 100 Hz).
const WINDOW: usize = 240;
/// An observation further than this many periods off the prediction restarts the
/// model (refresh rate change, long stall with a mode switch …).
const RESTART_PERIODS: f64 = 0.4;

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
        let idx = match self.samples.back() {
            None => 0,
            Some(&(last_i, last_t)) => {
                let n = ((t - last_t) / self.period).round().max(1.0);
                let idx = last_i + n as i64;
                // Far off the grid: the display changed, start over (keep counting).
                let off = (t - self.predict(idx)) / self.period;
                if self.samples.len() >= 4 && off.abs() > RESTART_PERIODS {
                    self.restarts += 1;
                    self.period = (t - last_t) / n;
                    self.samples.clear();
                }
                idx
            }
        };
        self.samples.push_back((idx, t));
        if self.samples.len() > WINDOW {
            self.samples.pop_front();
        }
        self.fit();
        idx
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
