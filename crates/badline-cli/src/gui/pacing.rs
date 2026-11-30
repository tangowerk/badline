//! Timing logic without I/O: audio drift control and frame blending.
//!
//! The emulation thread runs on the wall clock (PAL speed); the audio device runs on
//! its own crystal. The two drift apart by a few hundred ppm, so the SID's host sample
//! rate is nudged (±0.5 % at most) to keep the audio buffer near its target fill –
//! no second resampler. Video: the render thread shows the newest frames per VSync;
//! 50 Hz frames on a 60 Hz display are blended by their emulated time.

use std::time::Duration;

/// Largest rate deviation the controller may use (±0.5 %).
pub const MAX_NUDGE: f64 = 0.005;

/// Proportional controller on a smoothed buffer fill.
#[derive(Clone, Debug)]
pub struct RateControl {
    /// Nominal device rate (Hz).
    pub base: u32,
    /// Target fill of the audio buffer (samples).
    pub target: f64,
    /// Smoothed fill (exponential moving average).
    avg: f64,
}

impl RateControl {
    pub fn new(base: u32, target_samples: usize) -> Self {
        RateControl {
            base,
            target: target_samples as f64,
            avg: target_samples as f64,
        }
    }

    /// Forget the history (after warp, a load or a stall the buffer is refilled).
    pub fn reset(&mut self) {
        self.avg = self.target;
    }

    /// Feed one fill measurement (samples in the buffer), get the rate to use.
    /// An empty buffer asks for +0.5 % (more samples per emulated second), a buffer
    /// at twice the target for −0.5 %.
    pub fn update(&mut self, fill: usize) -> u32 {
        // ~0.3 s time constant at one measurement per millisecond.
        self.avg += (fill as f64 - self.avg) * 0.003;
        let err = ((self.target - self.avg) / self.target).clamp(-1.0, 1.0);
        let rate = self.base as f64 * (1.0 + err * MAX_NUDGE);
        rate.round() as u32
    }
}

/// Which of the recent frames to show at time `t` and the blend weight of the newer
/// one. `times` are the frames' completion times (oldest first); `t` is the display
/// time (now − one frame period, so a newer frame exists to blend towards).
/// Returns `(older index, newer index, weight of newer)`.
pub fn blend_pair(times: &[Duration], t: Duration) -> Option<(usize, usize, f32)> {
    let last = times.len().checked_sub(1)?;
    // The last frame completed at or before t.
    let Some(a) = times.iter().rposition(|&ft| ft <= t) else {
        return Some((0, 0, 0.0));
    };
    if a == last {
        return Some((last, last, 0.0));
    }
    let (ta, tb) = (times[a], times[a + 1]);
    let span = (tb - ta).as_secs_f64();
    let w = if span > 0.0 {
        ((t - ta).as_secs_f64() / span).clamp(0.0, 1.0) as f32
    } else {
        1.0
    };
    Some((a, a + 1, w))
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

    /// Simulate a device clock 300 ppm faster than the wall clock: the controller
    /// must settle the buffer without under- or overrunning it.
    #[test]
    fn controller_absorbs_clock_drift() {
        for ppm in [-3000.0, -300.0, 300.0, 3000.0] {
            let mut rc = RateControl::new(48_000, 960);
            let mut fill = 960.0f64;
            let mut rate = 48_000u32;
            let (mut lo, mut hi) = (f64::MAX, 0.0f64);
            // 1 ms steps for 60 s: produce rate/1000, consume 48 000·(1+ppm)/1000.
            for step in 0..60_000 {
                fill += rate as f64 / 1000.0 - 48.0 * (1.0 + ppm * 1e-6);
                rate = rc.update(fill.max(0.0) as usize);
                if step > 20_000 {
                    lo = lo.min(fill);
                    hi = hi.max(fill);
                }
            }
            assert!(
                lo > 200.0 && hi < 1800.0,
                "{ppm} ppm: fill {lo:.0}..{hi:.0}"
            );
        }
    }

    fn ms(v: u64) -> Duration {
        Duration::from_millis(v)
    }

    #[test]
    fn blend_between_bracketing_frames() {
        let times = [ms(0), ms(20), ms(40)];
        assert_eq!(blend_pair(&times, ms(10)), Some((0, 1, 0.5)));
        assert_eq!(blend_pair(&times, ms(20)), Some((1, 2, 0.0)));
        let (a, b, w) = blend_pair(&times, ms(35)).unwrap();
        assert_eq!((a, b), (1, 2));
        assert!((w - 0.75).abs() < 1e-6);
        // Past the newest frame: show it alone; before the oldest: the oldest.
        assert_eq!(blend_pair(&times, ms(50)), Some((2, 2, 0.0)));
        assert_eq!(
            blend_pair(&times, ms(0).saturating_sub(ms(5))),
            Some((0, 1, 0.0))
        );
        assert_eq!(blend_pair(&[], ms(5)), None);
    }

    /// 50.125 Hz frames shown at 60 Hz: every displayed weight is in range and the
    /// shown (blended) time advances monotonically.
    #[test]
    fn fifty_on_sixty_is_monotonic() {
        let period = 1.0 / 50.125;
        let times: Vec<Duration> = (0..60)
            .map(|i| Duration::from_secs_f64(i as f64 * period))
            .collect();
        let mut last = -1.0f64;
        for v in 1..60 {
            let t = Duration::from_secs_f64(v as f64 / 60.0);
            let (a, b, w) = blend_pair(&times, t).unwrap();
            assert!((0.0..=1.0).contains(&w));
            let shown = a as f64 + (b - a) as f64 * w as f64;
            assert!(shown > last, "display {v}: {shown} after {last}");
            last = shown;
        }
    }
}
