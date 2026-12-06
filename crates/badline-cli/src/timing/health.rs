//! Runtime check of the running strategy and telemetry.
//!
//! [`Health`] watches the display's timestamps (VSyncs for fixed rates, presentation
//! times with VRR) over a sliding window and reports when the strategy stopped
//! holding: the refresh rate changed, a lock misses VSyncs, or VRR is not really
//! active (the display snaps to its fixed grid). The caller then adds the fact
//! ([`Facts::refresh`] / [`Facts::failed`]) and re-runs [`super::decide`] –
//! downgrade at once, upgrade only after a new check.

use std::collections::VecDeque;

use super::pacer::Pacer;
use super::{Decision, Facts, Kind, Strategy, Target};

/// Sliding window length (s) and the minimum span before judging.
const WINDOW: f64 = 2.0;
const MIN_SPAN: f64 = 1.0;
/// A median refresh period this far off the expected one means a rate change.
const RATE_CHANGE: f64 = 0.005;
/// Separate stalls (one or more missed VSyncs each) a lock tolerates per window.
/// A single stall – a screen capture, a camera starting, the compositor busy for a
/// moment – is no reason to give up the lock (blending would not show it better);
/// a lock that cannot keep up misses again and again (M13 S2c: a 30 ms hiccup when
/// a webcam started dropped a fullscreen lock2 to blend).
const MAX_STALLS: usize = 2;
/// At high refresh rates the window holds many refreshes and a missed one costs
/// only part of a C64 frame: tolerate stalls up to this share of the window's
/// refreshes (headless 200 Hz output on llvmpipe: ~1 compositor stall per
/// second with the frames on time – M13 S5a).
const MAX_STALL_SHARE: f64 = 0.01;
/// VRR: present intervals further off than this count as not followed …
const VRR_DEV: f64 = 0.0015;
/// … and more than this share of them fails VRR.
const VRR_MAX_OFF: f64 = 0.1;
/// With flip times from the display clock: an interval within this of a multiple
/// of the fixed refresh period sits on the grid; VRR fails only when nearly all of
/// them do. Our presents can queue (8.33/10.9 ms flips at 120 Hz for 2 × 9.98 ms)
/// while the display still follows the frames – the deviation test above
/// rejected that (M13 S2c).
const GRID_TOL: f64 = 0.00003;
const VRR_MAX_ON_GRID: f64 = 0.9;
/// VRR: the displayed frame rate may differ this much from the presented one …
const VRR_RATE_DEV: f64 = 0.001;
/// … for this long without a break (s). While VRR settles after a mode switch in
/// fullscreen the presents ran 0.13 % fast for a second or two (M13 S2c); a snap
/// to a fixed grid is off in every window.
const VRR_RATE_PERSIST: f64 = 3.0;

/// Why the strategy has to change.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Verdict {
    /// The display runs at a different rate now (Hz).
    RefreshChanged(f64),
    /// The strategy does not hold in this environment.
    Failed(Kind, &'static str),
}

impl Verdict {
    /// Fold the verdict into the facts for the next [`super::decide`].
    pub fn apply(self, f: &mut Facts) {
        match self {
            Verdict::RefreshChanged(hz) => f.refresh = Some(hz),
            Verdict::Failed(k, _) => {
                if !f.failed.contains(&k) {
                    f.failed.push(k);
                }
            }
        }
    }
}

/// Interval statistics of a timestamp series.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Stats {
    pub mean: f64,
    /// Standard deviation of the intervals (s).
    pub jitter: f64,
    pub count: usize,
}

impl Stats {
    pub fn of(intervals: impl Iterator<Item = f64>) -> Stats {
        let v: Vec<f64> = intervals.collect();
        if v.is_empty() {
            return Stats::default();
        }
        let n = v.len() as f64;
        let mean = v.iter().sum::<f64>() / n;
        let var = v.iter().map(|x| (x - mean).powi(2)).sum::<f64>() / n;
        Stats {
            mean,
            jitter: var.sqrt(),
            count: v.len(),
        }
    }
}

#[derive(Clone, Debug)]
pub struct Health {
    decision: Decision,
    target: Target,
    /// Nominal fixed refresh (lock/fallback) or the VRR grid (mode maximum).
    refresh: Option<f64>,
    times: VecDeque<f64>,
    /// VRR: since when the rate has been off without a break.
    rate_off_since: Option<f64>,
    /// The timestamps are flips from the display clock (presentation feedback).
    precise: bool,
}

impl Health {
    pub fn new(decision: Decision, target: Target, refresh: Option<f64>) -> Health {
        let refresh = match decision.strategy {
            Strategy::Lock { refresh, .. }
            | Strategy::ModeSwitch {
                refresh,
                vrr: false,
                ..
            } => Some(refresh),
            _ => refresh,
        };
        Health {
            decision,
            target,
            refresh,
            times: VecDeque::new(),
            rate_off_since: None,
            precise: false,
        }
    }

    /// A flip time from the display clock (presentation feedback).
    pub fn observe_flip(&mut self, t: f64) {
        self.precise = true;
        self.observe(t);
    }

    /// A display timestamp: VSync (fixed rate) or presentation (VRR).
    pub fn observe(&mut self, t: f64) {
        self.times.push_back(t);
        while self.times.front().is_some_and(|&f| t - f > WINDOW) {
            self.times.pop_front();
        }
        if let Strategy::Vrr { .. } = self.decision.strategy
            && self.span() >= MIN_SPAN
            && let Some(want) = self.expected_interval()
        {
            let mean = self.span() / (self.times.len() - 1) as f64;
            if ((mean - want) / want).abs() > VRR_RATE_DEV {
                self.rate_off_since.get_or_insert(t);
            } else {
                self.rate_off_since = None;
            }
        }
    }

    fn span(&self) -> f64 {
        match (self.times.front(), self.times.back()) {
            (Some(a), Some(b)) => b - a,
            _ => 0.0,
        }
    }

    fn intervals(&self) -> impl Iterator<Item = f64> + '_ {
        self.times
            .iter()
            .zip(self.times.iter().skip(1))
            .map(|(a, b)| b - a)
    }

    /// Interval statistics of the window (missed VSyncs excluded for fixed rates).
    pub fn stats(&self) -> Stats {
        let expect = self.expected_interval();
        Stats::of(
            self.intervals()
                .filter(|&d| expect.is_none_or(|e| d < 1.5 * e)),
        )
    }

    /// The interval the display should show between two timestamps.
    fn expected_interval(&self) -> Option<f64> {
        match self.decision.strategy {
            Strategy::Vrr { repeat } => Some(self.target.period() / repeat as f64),
            _ => self.refresh.map(|r| 1.0 / r),
        }
    }

    /// Does the strategy still hold? `None` = yes (or not enough data yet).
    pub fn verdict(&self) -> Option<Verdict> {
        if self.span() < MIN_SPAN {
            return None;
        }
        let kind = self.decision.strategy.kind();
        let iv: Vec<f64> = self.intervals().collect();
        if let Strategy::Vrr { .. } = self.decision.strategy {
            let want = self.expected_interval()?;
            let fails = if let (true, Some(r)) = (self.precise, self.refresh) {
                let g = 1.0 / r;
                let on = iv
                    .iter()
                    .filter(|&&d| (d - (d / g).round() * g).abs() < GRID_TOL)
                    .count();
                on as f64 > VRR_MAX_ON_GRID * iv.len() as f64
            } else {
                let off = iv.iter().filter(|&&d| (d - want).abs() > VRR_DEV).count();
                off as f64 > VRR_MAX_OFF * iv.len() as f64
            };
            if fails {
                return Some(Verdict::Failed(kind, "display does not follow the frames"));
            }
            // Even intervals at another rate: snapped to a fixed grid (100 Hz grid:
            // 20.00 ms instead of 19.95 ms per frame) or paced by someone else.
            if let (Some(since), Some(&last)) = (self.rate_off_since, self.times.back())
                && last - since >= VRR_RATE_PERSIST
            {
                return Some(Verdict::Failed(
                    kind,
                    "display does not run at the frame rate",
                ));
            }
            return None;
        }
        let p = 1.0 / self.refresh?;
        let mut sorted: Vec<f64> = iv.iter().copied().filter(|&d| d < 1.5 * p).collect();
        if sorted.len() >= 8 {
            sorted.sort_by(f64::total_cmp);
            let median = sorted[sorted.len() / 2];
            if ((median - p) / p).abs() > RATE_CHANGE {
                return Some(Verdict::RefreshChanged(1.0 / median));
            }
        }
        // Also when (nearly) every interval is long: a display that takes only
        // every third picture (21 Hz on a 60 Hz panel) must not keep pacing the
        // emulation (KC 2026-12-06: 43 % speed, the host idle).
        if matches!(kind, Kind::Lock | Kind::ModeSwitch) {
            let stalls = iv.iter().filter(|&&d| (d / p).round() >= 2.0).count();
            let allowed = MAX_STALLS.max((iv.len() as f64 * MAX_STALL_SHARE) as usize);
            if stalls > allowed {
                return Some(Verdict::Failed(kind, "VSyncs missed"));
            }
        }
        None
    }
}

/// Live numbers for the setup screen, OSD/status line, MCP and the test report.
#[derive(Clone, Debug, PartialEq)]
pub struct Telemetry {
    /// Strategy tag (`lock2`, `vrr2+…`).
    pub strategy: String,
    pub target_hz: f64,
    /// Measured display rate (VSync clock).
    pub display_hz: Option<f64>,
    pub vrr: bool,
    /// Mean display interval and its jitter (ms).
    pub interval_ms: f64,
    pub jitter_ms: f64,
    /// Audio buffer fill (samples).
    pub audio_fill: usize,
    /// Emulation speed deviation from nominal (0.0027 = +0.27 %).
    pub speed_dev: f64,
    pub margin_ms: f64,
    pub late: u32,
    pub slips: u32,
    /// Real flip times from presentation feedback (Wayland), if available.
    pub presented: Option<PresentStats>,
}

impl Telemetry {
    /// JSON for the MCP `display` tool (rounded for reading).
    pub fn to_json(&self) -> serde_json::Value {
        let r = |v: f64, d: i32| {
            let f = 10f64.powi(d);
            (v * f).round() / f
        };
        serde_json::json!({
            "strategy": self.strategy,
            "target_hz": r(self.target_hz, 4),
            "display_hz": self.display_hz.map(|h| r(h, 3)),
            "vrr": self.vrr,
            "interval_ms": r(self.interval_ms, 3),
            "jitter_ms": r(self.jitter_ms, 3),
            "speed_dev_percent": r(self.speed_dev * 100.0, 3),
            "audio_fill": self.audio_fill,
            "margin_ms": r(self.margin_ms, 2),
            "late": self.late,
            "slips": self.slips,
            "presented": self.presented.as_ref().map(|p| serde_json::json!({
                "hz": r(p.hz, 3),
                "interval_ms": r(p.interval_ms, 3),
                "jitter_ms": r(p.jitter_ms, 3),
                "vsync_share": r(p.vsync, 3),
                "hw_clock_share": r(p.hw_clock, 3),
                "reported_hz": p.reported_hz.map(|h| r(h, 3)),
                "discarded": p.discarded,
            })),
        })
    }

    /// Lines for the on-screen telemetry box.
    pub fn lines(&self) -> Vec<String> {
        let mut v = vec![
            format!("strategy  {}", self.strategy),
            match self.display_hz {
                Some(h) => format!("display   {h:.3} Hz  (C64 {:.4})", self.target_hz),
                None => format!("display   ? Hz  (C64 {:.4})", self.target_hz),
            },
            format!(
                "interval  {:.3} ms ± {:.3}{}",
                self.interval_ms,
                self.jitter_ms,
                if self.vrr { "  VRR" } else { "" }
            ),
        ];
        if let Some(p) = &self.presented {
            v.push(format!(
                "flips     {:.3} Hz ± {:.3} ms  vsync {:.0} %",
                p.hz,
                p.jitter_ms,
                p.vsync * 100.0
            ));
        }
        v.push(format!(
            "speed     {:+.3} %   audio {}",
            self.speed_dev * 100.0,
            self.audio_fill
        ));
        v.push(format!(
            "margin    {:.1} ms  late {}  slips {}",
            self.margin_ms, self.late, self.slips
        ));
        v
    }

    pub fn new(pacer: &Pacer, health: &Health, audio_fill: usize) -> Telemetry {
        let d = pacer.decision();
        let s = health.stats();
        Telemetry {
            strategy: d.to_string(),
            target_hz: health.target.hz,
            display_hz: pacer.clock().settled().then(|| pacer.clock().hz()),
            vrr: d.strategy.kind() == Kind::Vrr,
            interval_ms: s.mean * 1e3,
            jitter_ms: s.jitter * 1e3,
            audio_fill,
            speed_dev: pacer.speed() - 1.0,
            margin_ms: pacer.margin * 1e3,
            late: pacer.late(),
            slips: pacer.slips(),
            presented: None,
        }
    }
}

/// Presentation feedback summary over the last [`WINDOW`] seconds.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct PresentStats {
    pub interval_ms: f64,
    pub jitter_ms: f64,
    /// Rate from the mean interval (Hz).
    pub hz: f64,
    /// Share of flips on a VSync / with a hardware timestamp (0..1).
    pub vsync: f64,
    pub hw_clock: f64,
    /// Refresh rate the compositor reports for the output (`None` = VRR/unknown).
    pub reported_hz: Option<f64>,
    /// Images discarded in the window.
    pub discarded: u32,
}

/// Flip times as the compositor reports them (M13 S2b) – the truth for VRR checks.
#[derive(Clone, Debug, Default)]
pub struct Presentations {
    /// (time, vsync, hw clock); `None` = discarded.
    times: VecDeque<(f64, Option<(bool, bool)>)>,
    reported: Option<f64>,
}

impl Presentations {
    pub fn presented(&mut self, t: f64, refresh: Option<f64>, vsync: bool, hw_clock: bool) {
        self.reported = refresh.map(|p| 1.0 / p);
        self.push(t, Some((vsync, hw_clock)));
    }

    /// `now` = arrival time (discards carry no timestamp).
    pub fn discarded(&mut self, now: f64) {
        self.push(now, None);
    }

    fn push(&mut self, t: f64, what: Option<(bool, bool)>) {
        self.times.push_back((t, what));
        while self.times.front().is_some_and(|&(f, _)| t - f > WINDOW) {
            self.times.pop_front();
        }
    }

    pub fn stats(&self) -> Option<PresentStats> {
        let shown: Vec<(f64, bool, bool)> = self
            .times
            .iter()
            .filter_map(|&(t, w)| w.map(|(v, h)| (t, v, h)))
            .collect();
        if shown.len() < 2 {
            return None;
        }
        let s = Stats::of(shown.windows(2).map(|w| w[1].0 - w[0].0));
        let n = shown.len() as f64;
        Some(PresentStats {
            interval_ms: s.mean * 1e3,
            jitter_ms: s.jitter * 1e3,
            hz: if s.mean > 0.0 { 1.0 / s.mean } else { 0.0 },
            vsync: shown.iter().filter(|x| x.1).count() as f64 / n,
            hw_clock: shown.iter().filter(|x| x.2).count() as f64 / n,
            reported_hz: self.reported,
            discarded: self.times.iter().filter(|x| x.1.is_none()).count() as u32,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::super::clock::tests::Lcg;
    use super::super::{Prefs, VrrRange, decide};
    use super::*;

    fn facts(target: Target, refresh: f64, vrr: Option<(f64, f64)>) -> Facts {
        let mut f = Facts::new(target);
        f.refresh = Some(refresh);
        f.vrr = vrr.map(|(min, max)| VrrRange { min, max });
        f
    }

    fn feed(h: &mut Health, times: impl Iterator<Item = f64>) -> Option<Verdict> {
        let mut v = None;
        for t in times {
            h.observe(t);
            v = v.or(h.verdict());
        }
        v
    }

    #[test]
    fn steady_lock_stays_healthy() {
        let f = facts(Target::PAL, 100.0, None);
        let d = decide(&f, &Prefs::default());
        let mut h = Health::new(d, Target::PAL, f.refresh);
        let mut rng = Lcg(3);
        let v = feed(
            &mut h,
            (0..3000).map(|i| i as f64 / 99.982 + rng.next() * 3e-4),
        );
        assert_eq!(v, None);
        let s = h.stats();
        assert!((s.mean - 1.0 / 99.982).abs() < 1e-5);
        assert!(s.jitter < 3e-4);
    }

    #[test]
    fn refresh_change_downgrades_the_lock() {
        let mut f = facts(Target::PAL, 100.0, None);
        let d = decide(&f, &Prefs::default());
        assert_eq!(d.to_string(), "lock2");
        let mut h = Health::new(d, Target::PAL, f.refresh);
        feed(&mut h, (0..300).map(|i| i as f64 / 100.0));
        let v = feed(&mut h, (1..400).map(|i| 3.0 + i as f64 / 120.0)).unwrap();
        let Verdict::RefreshChanged(hz) = v else {
            panic!("{v:?}")
        };
        assert!((hz - 120.0).abs() < 0.5, "{hz}");
        v.apply(&mut f);
        assert_eq!(decide(&f, &Prefs::default()).to_string(), "blend");
    }

    #[test]
    fn missed_vsyncs_fail_the_lock() {
        let f = facts(Target::PAL, 100.0, None);
        let d = decide(&f, &Prefs::default());
        let mut h = Health::new(d, Target::PAL, f.refresh);
        // Every 20th refresh missed (5 %).
        let v = feed(
            &mut h,
            (0..400).filter(|i| i % 20 != 7).map(|i| i as f64 / 100.0),
        );
        assert_eq!(v, Some(Verdict::Failed(Kind::Lock, "VSyncs missed")));
        let mut f = f;
        v.unwrap().apply(&mut f);
        assert_eq!(decide(&f, &Prefs::default()).to_string(), "blend");
    }

    #[test]
    fn a_display_taking_every_third_picture_fails_the_lock() {
        // 60 Hz panel locked, but acquires come at 21.44 Hz only: no interval
        // is short, the rate check has nothing to judge – the stall rule must.
        let f = facts(Target::PAL, 50.0, None);
        let d = decide(&f, &Prefs::default());
        assert_eq!(d.strategy.kind(), Kind::Lock);
        let mut h = Health::new(d, Target::PAL, f.refresh);
        let v = feed(&mut h, (0..120).map(|i| i as f64 / 21.44));
        assert_eq!(v, Some(Verdict::Failed(Kind::Lock, "VSyncs missed")));
    }

    #[test]
    fn one_stall_keeps_the_lock() {
        let f = facts(Target::PAL, 100.0, None);
        let d = decide(&f, &Prefs::default());
        let mut h = Health::new(d, Target::PAL, f.refresh);
        // A 50 ms stall (4 refreshes lost) once.
        let v = feed(
            &mut h,
            (0..400)
                .filter(|i| !(200..204).contains(i))
                .map(|i| i as f64 / 100.0),
        );
        assert_eq!(v, None);
    }

    #[test]
    fn vrr_that_does_not_follow_fails() {
        // Window VRR claimed (55-120), but the display runs fixed at 120 Hz: the
        // 2 × 9.98 ms presents land on the 8.33 ms grid (8.33 / 16.67 ms intervals).
        let f = facts(Target::PAL, 120.0, Some((55.0, 120.0)));
        let d = decide(&f, &Prefs::default());
        assert_eq!(d.to_string(), "vrr2");
        let mut h = Health::new(d, Target::PAL, f.refresh);
        let step = Target::PAL.period() / 2.0;
        let grid = 1.0 / 120.0;
        let v = feed(
            &mut h,
            (0..400).map(|j| ((j as f64 * step) / grid).ceil() * grid),
        );
        assert!(matches!(v, Some(Verdict::Failed(Kind::Vrr, _))), "{v:?}");
        let mut f = f;
        v.unwrap().apply(&mut f);
        assert_eq!(decide(&f, &Prefs::default()).to_string(), "blend");
    }

    #[test]
    fn vrr_snapped_to_a_100hz_grid_fails() {
        // 19.95 ms presents on a fixed 100 Hz display: even 20 ms intervals (one
        // 10 ms hiccup every 8 s) – only the rate gives it away (after 3 s).
        let f = facts(Target::PAL, 100.0, Some((48.0, 100.0)));
        let d = decide(&f, &Prefs::default());
        assert_eq!(d.to_string(), "vrr1");
        let mut h = Health::new(d, Target::PAL, f.refresh);
        let step = Target::PAL.period();
        let v = feed(
            &mut h,
            (0..400).map(|j| ((j as f64 * step) / 0.01).ceil() * 0.01),
        );
        assert_eq!(
            v,
            Some(Verdict::Failed(
                Kind::Vrr,
                "display does not run at the frame rate"
            ))
        );
    }

    #[test]
    fn vrr_settling_after_a_mode_switch_stays() {
        // The first second after VRR came on the flips lag the frames by up to
        // 2 ms more than later (measured on the ultrawide, M13 S2c): the presents
        // run 0.13 % fast over 2 s, but not over the long window.
        let f = facts(Target::PAL, 120.0, Some((55.0, 120.0)));
        let d = decide(&f, &Prefs::default());
        let mut h = Health::new(d, Target::PAL, f.refresh);
        let step = Target::PAL.period() / 2.0;
        let lag = |j: f64| 0.002 * (1.0 - j / 200.0).max(0.0);
        assert_eq!(
            feed(&mut h, (0..1000).map(|j| j as f64 * step + lag(j as f64))),
            None
        );
    }

    #[test]
    fn vrr_with_queued_presents_stays() {
        // Flips from the display clock in the queued pattern seen on the
        // ultrawide: 8.33 / 10.82 / 10.78 ms – far from 9.98 ms, but off the
        // fixed 120 Hz grid, so the display follows.
        let f = facts(Target::PAL, 120.0, Some((55.0, 120.0)));
        let d = decide(&f, &Prefs::default());
        let mut h = Health::new(d, Target::PAL, f.refresh);
        let pattern = [1.0 / 120.0, 0.010_82, 0.010_775_4];
        let mut t = 0.0;
        let mut v = None;
        for j in 0..900 {
            t += pattern[j % 3];
            h.observe_flip(t);
            v = v.or(h.verdict());
        }
        assert_eq!(v, None);
        // The same display fixed at 120 Hz: every flip on the grid.
        let mut h = Health::new(d, Target::PAL, f.refresh);
        let step = Target::PAL.period() / 2.0;
        let grid = 1.0 / 120.0;
        let mut v = None;
        for j in 0..400 {
            h.observe_flip(((j as f64 * step) / grid).ceil() * grid);
            v = v.or(h.verdict());
        }
        assert!(matches!(v, Some(Verdict::Failed(Kind::Vrr, _))), "{v:?}");
    }

    #[test]
    fn vrr1_below_a_100hz_maximum_stays() {
        // 19.95 ms flips on a display whose maximum is 100 Hz: 0.05 ms off the
        // grid – only flip times can tell it from a snap.
        let f = facts(Target::PAL, 100.0, Some((48.0, 100.0)));
        let d = decide(&f, &Prefs::default());
        assert_eq!(d.to_string(), "vrr1");
        let mut h = Health::new(d, Target::PAL, f.refresh);
        let mut rng = Lcg(9);
        let mut v = None;
        for j in 0..400 {
            h.observe_flip(j as f64 * Target::PAL.period() + rng.next() * 2e-6);
            v = v.or(h.verdict());
        }
        assert_eq!(v, None);
    }

    #[test]
    fn vrr_that_follows_stays() {
        let f = facts(Target::PAL, 120.0, Some((55.0, 120.0)));
        let d = decide(&f, &Prefs::default());
        let mut h = Health::new(d, Target::PAL, f.refresh);
        let step = Target::PAL.period() / 2.0;
        let mut rng = Lcg(5);
        assert_eq!(
            feed(
                &mut h,
                (0..400).map(|j| j as f64 * step + rng.next() * 2e-4)
            ),
            None
        );
    }

    #[test]
    fn telemetry_reports_the_lock() {
        let f = facts(Target::PAL, 100.0, None);
        let d = decide(&f, &Prefs::default());
        let mut p = Pacer::new(d, Target::PAL, f.refresh, 0.0, 0);
        let mut h = Health::new(d, Target::PAL, f.refresh);
        for i in 0..300 {
            let t = i as f64 / 99.982;
            p.on_vsync(t);
            h.observe(t);
        }
        let t = Telemetry::new(&p, &h, 960);
        assert_eq!(t.strategy, "lock2");
        assert!((t.display_hz.unwrap() - 99.982).abs() < 0.01);
        assert!((t.speed_dev + 0.0027).abs() < 0.0002, "{}", t.speed_dev);
        assert!((t.interval_ms - 10.0).abs() < 0.01);
        assert!(!t.vrr);
    }
}
