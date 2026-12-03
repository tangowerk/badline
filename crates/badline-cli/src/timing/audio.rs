//! Audio dynamic rate control: the audio follows the emulation speed by resampling
//! (pitch shifts with the speed, ≤ ±1 % in a lock) and absorbs the audio crystal's
//! drift against the display/wall clock.
//!
//! The SID produces `rate` samples per *emulated* second. At speed `s` that is
//! `rate · s` samples per real second, and the device consumes `device` per second –
//! so the nominal SID rate is `device / s`. A proportional controller on the smoothed
//! buffer fill nudges it by ≤ ±[`MAX_NUDGE`] around that (crystals differ by a few
//! hundred ppm) – no second resampler.

/// Largest drift correction (±0.5 %) on top of the speed factor.
pub const MAX_NUDGE: f64 = 0.005;

/// Proportional controller on a smoothed buffer fill.
#[derive(Clone, Debug)]
pub struct RateControl {
    /// Nominal device rate (Hz).
    pub base: u32,
    /// Target fill of the audio buffer (samples).
    pub target: f64,
    /// Emulation speed factor (1.0 = nominal).
    speed: f64,
    /// Smoothed fill (exponential moving average).
    avg: f64,
}

impl RateControl {
    pub fn new(base: u32, target_samples: usize) -> Self {
        RateControl {
            base,
            target: target_samples as f64,
            speed: 1.0,
            avg: target_samples as f64,
        }
    }

    /// Forget the history (after warp, a load or a stall the buffer is refilled).
    pub fn reset(&mut self) {
        self.avg = self.target;
    }

    /// Follow a new emulation speed (a lock to 99.982 Hz runs at 0.9973).
    pub fn set_speed(&mut self, speed: f64) {
        self.speed = speed;
    }

    pub fn speed(&self) -> f64 {
        self.speed
    }

    /// Feed one fill measurement (samples in the buffer), get the SID rate to use.
    /// An empty buffer asks for +0.5 % (more samples per emulated second), a buffer
    /// at twice the target for −0.5 %.
    pub fn update(&mut self, fill: usize) -> u32 {
        // ~0.3 s time constant at one measurement per millisecond.
        self.avg += (fill as f64 - self.avg) * 0.003;
        let err = ((self.target - self.avg) / self.target).clamp(-1.0, 1.0);
        let rate = self.base as f64 / self.speed * (1.0 + err * MAX_NUDGE);
        rate.round() as u32
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rate_stays_nominal_at_target() {
        let mut rc = RateControl::new(48_000, 960);
        for _ in 0..5000 {
            assert_eq!(rc.update(960), 48_000);
        }
    }

    #[test]
    fn rate_nudges_within_half_a_percent() {
        let mut rc = RateControl::new(48_000, 960);
        let mut r = 0;
        for _ in 0..5000 {
            r = rc.update(0);
        }
        assert_eq!(r, 48_240, "empty buffer → +0.5 %");
        rc.reset();
        for _ in 0..5000 {
            r = rc.update(100_000);
        }
        assert_eq!(r, 47_760, "overfull buffer → −0.5 % (clamped)");
    }

    /// Device clock off by ±300/3000 ppm and the emulation at lock speeds: the
    /// controller settles the buffer without under- or overrunning it.
    #[test]
    fn controller_absorbs_clock_drift_and_speed() {
        for speed in [0.9975, 1.0, 1.0029, 0.99, 1.01] {
            for ppm in [-3000.0, -300.0, 300.0, 3000.0] {
                let mut rc = RateControl::new(48_000, 960);
                rc.set_speed(speed);
                let mut fill = 960.0f64;
                let mut rate = rc.update(960);
                let (mut lo, mut hi) = (f64::MAX, 0.0f64);
                // 1 ms steps for 60 s: the emulation advances `speed` ms of C64 time
                // and produces rate/1000 samples per C64 ms; the device consumes
                // 48 000·(1+ppm)/1000.
                for step in 0..60_000 {
                    fill += rate as f64 * speed / 1000.0 - 48.0 * (1.0 + ppm * 1e-6);
                    rate = rc.update(fill.max(0.0) as usize);
                    if step > 20_000 {
                        lo = lo.min(fill);
                        hi = hi.max(fill);
                    }
                }
                assert!(
                    lo > 200.0 && hi < 1800.0,
                    "speed {speed} {ppm} ppm: fill {lo:.0}..{hi:.0}"
                );
            }
        }
    }
}
