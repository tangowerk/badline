//! Pacing engine: when each C64 frame must be finished and which frame a refresh
//! shows, for the chosen [`Decision`].
//!
//! - Lock (B, C): frame n is shown on refreshes `anchor + (n − frame0)·k …` + k − 1;
//!   its deadline is the predicted VSync of its first refresh minus `margin` (just in
//!   time – the latency knob). The emulation follows the display's real period.
//! - VRR (A) and the fallbacks (D): the emulation runs on the wall clock at speed 1;
//!   with VRR each frame is presented when done (and `repeat − 1` more times, evenly
//!   spaced, below the VRR floor).
//!
//! A late frame raises `margin` by [`MARGIN_STEP`]; a frame that misses its refresh
//! slips the schedule by one frame (one repeated frame) instead of racing.

use super::clock::VsyncClock;
use super::{Decision, Strategy, Target};

/// Default margin between a frame's deadline and its VSync (emulation finishes in
/// ~1 ms chunks, rendering and presenting take the rest).
pub const DEFAULT_MARGIN: f64 = 0.004;
/// Margin increase per late frame.
pub const MARGIN_STEP: f64 = 0.001;
/// A frame finished later than this before its VSync counts as late.
const LATE_GUARD: f64 = 0.0005;

/// What a refresh shows (lock strategies).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Show {
    Frame(u64),
    /// BFI: a black refresh after frame `n`.
    Dark(u64),
}

impl Show {
    pub fn frame(self) -> u64 {
        match self {
            Show::Frame(n) | Show::Dark(n) => n,
        }
    }
}

#[derive(Clone, Debug)]
pub struct Pacer {
    decision: Decision,
    target: Target,
    /// First frame of the current schedule and its deadline (free-running) or its
    /// first refresh index (lock, once anchored).
    frame0: u64,
    t0: f64,
    anchor: Option<i64>,
    clock_restarts: u32,
    /// Deadline margin before the VSync (s).
    pub margin: f64,
    /// Upper bound for `margin` (one refresh).
    pub max_margin: f64,
    clock: VsyncClock,
    last_done: Option<(u64, f64)>,
    late: u32,
    slips: u32,
}

impl Pacer {
    /// Start a schedule: frame `next` (the one being emulated) is due one frame
    /// period after `now`. `refresh` = the OS/measured refresh rate (first guess for
    /// the VSync clock).
    pub fn new(
        decision: Decision,
        target: Target,
        refresh: Option<f64>,
        now: f64,
        next: u64,
    ) -> Pacer {
        let nominal = match decision.strategy {
            Strategy::Lock { refresh, .. } | Strategy::ModeSwitch { refresh, .. } => refresh,
            _ => refresh.unwrap_or(target.hz),
        };
        Pacer {
            decision,
            target,
            frame0: next,
            t0: now + target.period() / decision.speed,
            anchor: None,
            clock_restarts: 0,
            margin: DEFAULT_MARGIN,
            max_margin: 1.0 / nominal,
            clock: VsyncClock::new(1.0 / nominal),
            last_done: None,
            late: 0,
            slips: 0,
        }
    }

    pub fn decision(&self) -> Decision {
        self.decision
    }

    pub fn clock(&self) -> &VsyncClock {
        &self.clock
    }

    fn lock_k(&self) -> Option<i64> {
        self.decision.strategy.lock_k().map(i64::from)
    }

    /// Frames that finished close to or after their VSync, and schedule slips.
    pub fn late(&self) -> u32 {
        self.late
    }

    pub fn slips(&self) -> u32 {
        self.slips
    }

    /// Current emulation speed factor: the real display period in a lock (once
    /// measured), else the decision's.
    pub fn speed(&self) -> f64 {
        match self.lock_k() {
            Some(k) if self.clock.settled() => {
                1.0 / (self.target.hz * k as f64 * self.clock.period())
            }
            _ => self.decision.speed,
        }
    }

    /// Restart the schedule (after a pause, warp, a stall): frame `next` is due one
    /// frame period after `now`; a lock re-anchors at the next VSync.
    pub fn rebase(&mut self, now: f64, next: u64) {
        self.frame0 = next;
        self.t0 = now + self.target.period() / self.decision.speed;
        self.anchor = None;
        self.last_done = None;
    }

    /// The render thread saw a VSync at `t`; returns its refresh index.
    pub fn on_vsync(&mut self, t: f64) -> i64 {
        let idx = self.clock.observe(t);
        if self.clock.restarts() != self.clock_restarts {
            self.clock_restarts = self.clock.restarts();
            // Free-running schedules don't depend on the VSync grid (re-basing them
            // from a frame that finished early would speed the emulation up).
            if self.lock_k().is_none() {
                return idx;
            }
            // The display's rate changed: the old grid is meaningless; run free from
            // the last finished frame until re-anchored.
            self.anchor = None;
            if let Some((n, t_done)) = self.last_done {
                self.frame0 = n + 1;
                self.t0 = t_done + self.target.period() / self.decision.speed;
            }
        }
        if self.lock_k().is_some() && self.anchor.is_none() {
            // Anchor the frame being emulated where it would finish at speed 1.
            let (next, start) = match self.last_done {
                Some((n, t_done)) => (n + 1, t_done),
                None => (self.frame0, t),
            };
            let want = start.max(t) + self.target.period() + self.margin;
            self.frame0 = next;
            self.t0 = start.max(t) + self.target.period() / self.decision.speed;
            self.anchor = Some(self.clock.index_after(want).max(idx + 1));
        }
        idx
    }

    /// Refresh index on which frame `n` is first shown (lock, anchored).
    fn refresh_of(&self, n: u64) -> Option<i64> {
        let (k, a) = (self.lock_k()?, self.anchor?);
        Some(a + (n as i64 - self.frame0 as i64) * k)
    }

    /// Lock, once anchored: the deadline of frame `n` on the VSync grid.
    pub fn lock_due(&self, n: u64) -> Option<f64> {
        self.refresh_of(n)
            .map(|idx| self.clock.predict(idx) - self.margin)
    }

    /// Deadline (s) by which frame `n` must be finished.
    pub fn due(&self, n: u64) -> f64 {
        if let Some(idx) = self.refresh_of(n) {
            return self.clock.predict(idx) - self.margin;
        }
        let period = self.target.period() / self.decision.speed;
        self.t0 + (n as f64 - self.frame0 as f64) * period
    }

    /// Deadline of the point `frac` (0..1) into frame `n` (the emulation paces its
    /// ~1 ms chunks along this).
    pub fn due_at(&self, n: u64, frac: f64) -> f64 {
        let (a, b) = (self.due(n.saturating_sub(1)), self.due(n));
        if n == 0 {
            return b - (1.0 - frac) * self.target.period();
        }
        a + (b - a) * frac
    }

    /// Frame `n` was finished at `t`. Late frames raise the margin; a frame that
    /// missed its refresh slips the schedule by one frame. Returns true if late.
    pub fn completed(&mut self, n: u64, t: f64) -> bool {
        self.last_done = Some((n, t));
        let Some(idx) = self.refresh_of(n) else {
            return false;
        };
        let vsync = self.clock.predict(idx);
        if t <= vsync - LATE_GUARD {
            return false;
        }
        self.late += 1;
        self.margin = (self.margin + MARGIN_STEP).min(self.max_margin);
        if t > vsync {
            self.slips += 1;
            let k = self.lock_k().unwrap_or(1);
            self.anchor = self.anchor.map(|a| a + k);
        }
        true
    }

    /// Lock: what refresh `idx` shows (the frame scheduled for it; the caller shows
    /// the newest finished one if that is not ready). `None` outside a lock.
    pub fn show(&self, idx: i64) -> Option<Show> {
        let (k, a) = (self.lock_k()?, self.anchor?);
        let rel = idx - a;
        if rel < 0 {
            // Before the (new) anchor: the frames of the old schedule may already
            // have been shown – never step back to them.
            return None;
        }
        let n = self.frame0 as i64 + rel / k;
        // BFI: the last `bfi_dark` refreshes of each frame are black.
        let phase = rel.rem_euclid(k);
        let n = n.max(0) as u64;
        Some(if phase > 0 && phase + self.decision.bfi_dark as i64 >= k {
            Show::Dark(n)
        } else {
            Show::Frame(n)
        })
    }

    /// VRR: the present grid of the current schedule (`None` outside VRR).
    pub fn vrr_grid(&self) -> Option<VrrGrid> {
        let Strategy::Vrr { repeat } = self.decision.strategy else {
            return None;
        };
        Some(VrrGrid {
            repeat: repeat.max(1),
            period: self.target.period() / self.decision.speed,
            n0: self.frame0,
            due0: self.t0,
        })
    }
}

/// Presents trail the frame deadline by this much (s): frames finish up to a
/// chunk before it, rarely a little after.
pub const VRR_PRESENT_DELAY: f64 = 0.0005;

/// VRR present slots on the frame schedule: slot `(n, j)` = the `j`-th present
/// of frame `n` (LFC repeats), at `due(n) + j·period/repeat + VRR_PRESENT_DELAY`.
/// Presenting on this grid instead of "when the frame is done" keeps the flips
/// evenly spaced (frames finish with the emulation's chunk jitter; presents
/// closer than the display's minimum interval queue up in the compositor).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct VrrGrid {
    pub repeat: u32,
    /// Frame period (s), speed included.
    pub period: f64,
    /// A frame and its deadline (s).
    pub n0: u64,
    pub due0: f64,
}

impl VrrGrid {
    pub fn step(&self) -> f64 {
        self.period / self.repeat as f64
    }

    /// Present time of slot `(n, j)`.
    pub fn at(&self, n: u64, j: u32) -> f64 {
        self.due0
            + (n as f64 - self.n0 as f64) * self.period
            + j as f64 * self.step()
            + VRR_PRESENT_DELAY
    }

    /// The slot after `last`. Falls back to the first slot from `now` on when that
    /// one is already half a step past (a stall) or more than a period ahead (the
    /// schedule was rebased).
    pub fn next(&self, last: Option<(u64, u32)>, now: f64) -> (u64, u32) {
        let step = self.step();
        if let Some((n, j)) = last {
            let s = if j + 1 < self.repeat {
                (n, j + 1)
            } else {
                (n + 1, 0)
            };
            let t = self.at(s.0, s.1);
            if t >= now - step / 2.0 && t <= now + self.period + step {
                return s;
            }
        }
        // Slot index relative to (n0, 0), the first one not more than half a step past.
        let i = ((now - step / 2.0 - VRR_PRESENT_DELAY - self.due0) / step).ceil() as i64;
        let i = i.max(-(self.n0 as i64) * self.repeat as i64);
        let r = self.repeat as i64;
        (
            (self.n0 as i64 + i.div_euclid(r)) as u64,
            i.rem_euclid(r) as u32,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::super::clock::tests::Lcg;
    use super::super::{Facts, Prefs, VrrRange, decide};
    use super::*;

    struct LockRun {
        /// Frames shown per refresh after the warm-up.
        shown: Vec<u64>,
        speed: f64,
        slips: u32,
        late: u32,
        margin: f64,
    }

    /// Display at `hz` (VSync jitter ±`jitter` s, observations dropped where `drop`
    /// says so), emulation finishing each frame at its deadline plus 0..1 ms (chunk
    /// granularity) but never faster than `cost` per frame. Returns what the display
    /// showed per refresh after 2 s.
    fn run_lock(
        target: Target,
        nominal: f64,
        hz: f64,
        jitter: f64,
        seconds: f64,
        cost: impl Fn(u64) -> f64,
        drop: impl Fn(i64) -> bool,
    ) -> LockRun {
        let mut f = Facts::new(target);
        f.refresh = Some(nominal);
        let d = decide(&f, &Prefs::default());
        assert!(d.strategy.lock_k().is_some(), "{d}");
        let mut p = Pacer::new(d, target, Some(nominal), 0.0, 0);
        let mut rng = Lcg(7);
        let (mut next, mut start) = (0u64, 0.0f64);
        let mut newest: Option<u64> = None;
        let mut shown = Vec::new();
        let n_vsync = (seconds * hz) as i64;
        for i in 0..n_vsync {
            let t = 0.005 + i as f64 / hz + rng.next() * jitter;
            loop {
                let done = (p.due(next) + (rng.next() + 1.0) * 0.0005).max(start + cost(next));
                if done > t {
                    break;
                }
                p.completed(next, done);
                newest = Some(next);
                (next, start) = (next + 1, done);
            }
            // A dropped observation: the render thread ran but its VSync timestamp
            // got lost – the lock must survive with the clock's own numbering.
            let idx = if drop(i) {
                i
            } else {
                let idx = p.on_vsync(t);
                assert_eq!(idx, i, "refresh numbering");
                idx
            };
            if let Some(s) = p.show(idx) {
                let n = s.frame().min(newest.unwrap_or(0));
                if t > 2.0 {
                    shown.push(n);
                }
            }
        }
        LockRun {
            shown,
            speed: p.speed(),
            slips: p.slips(),
            late: p.late(),
            margin: p.margin,
        }
    }

    /// Every frame shown exactly `k` times, except `extra` frames shown once more
    /// (a slip repeats the previous frame).
    fn assert_even(r: &LockRun, k: usize) {
        assert_even_but(r, k, 0)
    }

    fn assert_even_but(r: &LockRun, k: usize, extra: usize) {
        let mut counts = std::collections::BTreeMap::new();
        for &n in &r.shown {
            *counts.entry(n).or_insert(0usize) += 1;
        }
        let (first, last) = (
            *counts.keys().next().unwrap(),
            *counts.keys().last().unwrap(),
        );
        let mut repeats = 0;
        for (&n, &c) in &counts {
            if n != first && n != last {
                if c == 2 * k && repeats < extra {
                    repeats += 1;
                } else {
                    assert_eq!(c, k, "frame {n} shown {c}×");
                }
            }
        }
        assert_eq!(repeats, extra, "repeated frames");
        assert_eq!(counts.len() as u64, last - first + 1, "skipped frames");
    }

    #[test]
    fn locks_pal_to_a_100hz_display_for_ten_minutes() {
        // Real rate 99.982 Hz, the OS says 100; VSync jitter ±0.3 ms.
        let r = run_lock(
            Target::PAL,
            100.0,
            99.982,
            0.0003,
            600.0,
            |_| 0.008,
            |_| false,
        );
        assert_eq!(r.slips, 0);
        assert_eq!(r.late, 0);
        assert_even(&r, 2);
        let want = 99.982 / (2.0 * Target::PAL.hz);
        assert!(
            (r.speed - want).abs() < 2e-5,
            "speed {} want {want}",
            r.speed
        );
        assert!((r.speed - 1.0).abs() < 0.01);
    }

    #[test]
    fn locks_ntsc_to_60hz_and_pal_to_50hz() {
        let r = run_lock(Target::NTSC, 60.0, 60.0, 0.0005, 60.0, |_| 0.008, |_| false);
        assert_eq!((r.slips, r.late), (0, 0));
        assert_even(&r, 1);
        let r = run_lock(Target::PAL, 50.0, 49.99, 0.0005, 60.0, |_| 0.008, |_| false);
        assert_eq!((r.slips, r.late), (0, 0));
        assert_even(&r, 1);
    }

    #[test]
    fn missed_vsync_callbacks_keep_the_lock() {
        // The render thread stalls now and then (no observation), the display goes on.
        let r = run_lock(
            Target::PAL,
            100.0,
            99.99,
            0.0003,
            60.0,
            |_| 0.008,
            |i| i % 97 == 13 || (3000..3004).contains(&i),
        );
        assert_eq!((r.slips, r.late), (0, 0));
        assert_even(&r, 2);
    }

    #[test]
    fn a_stall_slips_once_and_raises_the_margin() {
        // Frame 500 takes 35 ms (a hiccup on the host): it misses its refresh, the
        // schedule slips by one frame (frame 499 shown twice as long), then even
        // again with a larger margin.
        let r = run_lock(
            Target::PAL,
            100.0,
            100.0,
            0.0002,
            30.0,
            |n| if n == 500 { 0.035 } else { 0.008 },
            |_| false,
        );
        assert_eq!(r.slips, 1);
        assert!(r.late >= 1);
        assert!(r.margin > DEFAULT_MARGIN);
        assert_even_but(&r, 2, 1);
    }

    #[test]
    fn rate_change_reanchors_without_a_jump() {
        // 100 Hz → 120 Hz under a lock: the pacer runs free from the last finished
        // frame (deadlines continue one frame period apart), then re-anchors.
        let mut f = Facts::new(Target::PAL);
        f.refresh = Some(100.0);
        let mut p = Pacer::new(
            decide(&f, &Prefs::default()),
            Target::PAL,
            Some(100.0),
            0.0,
            0,
        );
        let mut t = 0.0;
        for _ in 0..300 {
            p.on_vsync(t);
            t += 0.01;
        }
        // The frame the emulation just finished (keeping up with the display).
        let n = (0..).find(|&n| p.due(n) >= t - 0.02).unwrap();
        p.completed(n, p.due(n));
        let done = p.due(n);
        while p.clock().restarts() == 0 {
            t += 1.0 / 120.0;
            p.on_vsync(t);
            assert!(t < 3.5, "rate change not noticed");
        }
        // Re-anchored at the restart: the next frame gets one frame period from now
        // plus the margin, rounded up to the next refresh of the new grid.
        let next = p.due(n + 1);
        assert!(next > done, "deadline went backwards");
        let earliest = t + Target::PAL.period();
        assert!(next >= earliest - 1e-9, "{next} < {earliest}");
        assert!(
            next <= earliest + 1.0 / 120.0 + 1e-6,
            "{next} vs {earliest}"
        );
    }

    #[test]
    fn bfi_darkens_all_but_the_first_refresh() {
        let mut f = Facts::new(Target::PAL);
        f.refresh = Some(150.0);
        let d = decide(
            &f,
            &Prefs {
                bfi: true,
                ..Prefs::default()
            },
        );
        assert_eq!(d.to_string(), "lock3+bfi2");
        let mut p = Pacer::new(d, Target::PAL, Some(150.0), 0.0, 10);
        let a = p.on_vsync(0.0);
        let first = (a..a + 20)
            .find(|&i| p.show(i) == Some(Show::Frame(10)))
            .unwrap();
        let seq: Vec<Show> = (first..first + 6).map(|i| p.show(i).unwrap()).collect();
        assert_eq!(
            seq,
            [
                Show::Frame(10),
                Show::Dark(10),
                Show::Dark(10),
                Show::Frame(11),
                Show::Dark(11),
                Show::Dark(11)
            ]
        );
    }

    #[test]
    fn free_running_deadlines_follow_the_wall_clock() {
        let mut f = Facts::new(Target::PAL);
        f.refresh = Some(60.0);
        let d = decide(&f, &Prefs::default());
        assert_eq!(d.to_string(), "blend");
        let mut p = Pacer::new(d, Target::PAL, Some(60.0), 1.0, 10);
        p.on_vsync(1.001);
        let per = Target::PAL.period();
        assert!((p.due(10) - (1.0 + per)).abs() < 1e-9);
        assert!((p.due(110) - (1.0 + 101.0 * per)).abs() < 1e-9);
        assert!((p.due_at(11, 0.5) - (1.0 + 1.5 * per)).abs() < 1e-9);
        assert_eq!(p.show(5), None);
        p.rebase(5.0, 300);
        assert!((p.due(300) - (5.0 + per)).abs() < 1e-9);
    }

    #[test]
    fn vrr_below_the_floor_presents_evenly_twice() {
        let mut f = Facts::new(Target::PAL);
        f.refresh = Some(120.0);
        f.vrr = Some(VrrRange {
            min: 55.0,
            max: 120.0,
        });
        let d = decide(&f, &Prefs::default());
        assert_eq!(d.to_string(), "vrr2");
        let p = Pacer::new(d, Target::PAL, Some(120.0), 0.0, 0);
        let g = p.vrr_grid().unwrap();
        // Walk the slots with a render loop that wakes up late by up to 2 ms: one
        // interval only (T/2), no jitter, every frame twice.
        let mut rng = Lcg(3);
        let (mut last, mut times, mut frames) = (None, Vec::new(), Vec::new());
        let mut now = 0.0;
        for _ in 0..1000 {
            let s = g.next(last, now);
            let t = g.at(s.0, s.1);
            times.push(t);
            frames.push(s.0);
            last = Some(s);
            now = t + 0.002 * rng.next();
        }
        let half = Target::PAL.period() / 2.0;
        for w in times.windows(2) {
            assert!((w[1] - w[0] - half).abs() < 1e-9);
            // Every interval is inside the display's VRR range (55-120 Hz).
            assert!((1.0 / 120.0..=1.0 / 55.0).contains(&(w[1] - w[0])));
        }
        assert!(frames.windows(2).all(|w| w[1] - w[0] <= 1));
        assert_eq!(frames.iter().filter(|&&n| n == 100).count(), 2);
        assert!((g.at(0, 0) - (p.due(0) + VRR_PRESENT_DELAY)).abs() < 1e-12);
    }

    #[test]
    fn vrr_grid_skips_past_slots_and_follows_a_rebase() {
        let g = VrrGrid {
            repeat: 2,
            period: 0.02,
            n0: 100,
            due0: 10.0,
        };
        // After a 55 ms stall: the first slot not more than half a step past.
        let s = g.next(Some((100, 0)), 10.055);
        assert_eq!(s, (102, 1));
        assert!(g.at(s.0, s.1) >= 10.055 - 0.005);
        // Rebased far back (last slot's successor more than a period ahead).
        let s = g.next(Some((500, 1)), 10.0);
        assert_eq!(s, (100, 0));
        // Before frame 0 of a fresh schedule: clamped to frame 0.
        let g0 = VrrGrid { n0: 0, ..g };
        assert_eq!(g0.next(None, 9.0), (0, 0));
    }

    /// Clock restarts (a display much faster than assumed, no VSync at all) must not
    /// shift a free-running schedule: frames finishing up to a chunk early would
    /// otherwise speed the emulation up.
    #[test]
    fn free_running_ignores_clock_restarts() {
        let target = Target::PAL;
        let f = Facts::new(target);
        let d = decide(&f, &Prefs::default());
        assert_eq!(d.to_string(), "blend");
        let mut p = Pacer::new(d, target, None, 0.0, 0);
        let mut rng = Lcg(7);
        let mut t = 0.0;
        let mut n = 0;
        // "VSyncs" every ~3 ms with jitter, frames done 1 ms before their deadline.
        while t < 20.0 {
            let due = p.due(n) - 0.001;
            if t >= due {
                p.completed(n, due);
                n += 1;
            }
            p.on_vsync(t);
            t += 0.003 + 0.002 * rng.next();
        }
        let speed = n as f64 / (t * target.hz);
        assert!((speed - 1.0).abs() < 0.002, "speed {speed}");
    }
}
