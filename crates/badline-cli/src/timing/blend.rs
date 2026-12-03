//! Frame blending (fallback D below [`super::CADENCE_FROM_HZ`]): 50 Hz frames on
//! other refresh rates are blended by their emulated time.

use std::time::Duration;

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
