//! Display sync (M13 S2a): the timing core wired between the two GUI threads.
//!
//! The render thread reports each swapchain acquire (≈ VSync with FIFO presentation)
//! and asks which frame the next refresh shows; the emulation thread asks when the
//! frame it is working on must be finished and reports finished frames. Both share
//! one [`DisplaySync`] behind a mutex (a few hundred locks per second).
//!
//! Runtime: [`Health`] watches the acquire timestamps; when the strategy stops
//! holding the verdict is folded into the facts and [`decide`] runs again
//! (downgrade at once). What was measured is kept per environment ([`Learned`],
//! saved as a profile in the config), so the next start begins with it: the
//! refresh rate and VRR failures (a property of the environment). A failed lock is
//! usually transient (load, a window being dragged) – it is retried with back-off
//! instead of being remembered.

use crate::timing::bfi::Light;
use crate::timing::health::{Health, Presentations, Telemetry, Verdict};
use crate::timing::host::{self, Display, Learned};
use crate::timing::pacer::{DEFAULT_MARGIN, Pacer, VrrGrid};
use crate::timing::{Decision, Facts, Kind, Prefs, Strategy, Target, decide};

/// How often the health verdict is checked (s).
const VERDICT_EVERY: f64 = 0.25;
/// Timestamps right after a new decision or environment are not judged (s): moving
/// the window between monitors stalls the output for a moment.
const WARMUP: f64 = 1.0;
/// First retry of a strategy that failed transiently (s); doubles up to
/// [`RETRY_MAX`].
const RETRY_FIRST: f64 = 30.0;
/// A first VRR failure in an environment is retried after this long before it is
/// remembered: Hyprland reports VRR active a moment before the panel follows
/// (M13 S5 live test: ~half the fullscreen starts at 120 Hz flipped on the fixed
/// grid for the first seconds and then followed).
const VRR_RECHECK: f64 = 5.0;
const RETRY_MAX: f64 = 480.0;
/// The OS rate is taken as the measured one when they agree this well (the OS
/// number comes from the exact mode timing; the measurement scatters ~0.01 %).
const OS_RATE_MATCH: f64 = 0.001;
/// A rate change detected from acquire intervals snaps to the OS rate within
/// this relative distance (twice the health's rate-change threshold).
const OS_RATE_SNAP: f64 = 0.01;
/// A measured refresh rate is learned after this long without a verdict (s).
const LEARN_AFTER: f64 = 5.0;
/// A new measured rate must hold this long (within [`LEARN_TOL`]) before it
/// replaces the learned one – a clock pulled off by a stall (screenshot, exit)
/// was stored once (s).
const LEARN_STEADY: f64 = 10.0;
/// Relative tolerance of a steady measurement (the clock scatters ~0.01 %).
const LEARN_TOL: f64 = 0.0002;
/// Render + compositor time before a VSync: the render thread stops waiting for a
/// frame this long before the refresh it is meant for (s).
pub const RENDER_GUARD: f64 = 0.003;
/// Frame overshoots kept for the latency tuning (~1 min of PAL frames).
const OVERSHOOTS: usize = 3000;
/// Safety on top of the measured overshoot when the margin is tuned (s).
const TUNE_SAFETY: f64 = 0.0005;

/// How far frames finished after their deadline (lock strategies), in seconds.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Overshoot {
    pub frames: usize,
    pub p50: f64,
    pub p99: f64,
    pub max: f64,
}

/// Smallest tuned margin (s).
const TUNE_MIN: f64 = 0.001;

/// Margin for a measured overshoot: frames must be done [`TUNE_SAFETY`] before the
/// render thread stops waiting ([`RENDER_GUARD`]) – the 99th percentile of how far
/// the emulation finishes after its deadline (negative: before) is added; at most
/// one refresh.
pub fn tuned_margin(o: &Overshoot, max_margin: f64) -> f64 {
    (RENDER_GUARD + o.p99 + TUNE_SAFETY)
        .max(TUNE_MIN)
        .min(max_margin)
}

/// What the render thread should show after an acquire.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Plan {
    /// Whatever is newest (warp, pause, no schedule yet).
    Newest,
    /// Frames by time: blended (fallback D below 200 Hz) or whole (`cadence`).
    ByTime { cadence: bool },
    /// Lock: frame `n` lit as `light` (BFI), wait for it until `until`.
    Frame { n: u64, light: Light, until: f64 },
    /// VRR: present on the frame schedule's grid, `repeat` times per frame
    /// period (LFC).
    Vrr(VrrGrid),
}

pub struct DisplaySync {
    target: Target,
    prefs: Prefs,
    facts: Facts,
    display: Option<Display>,
    fullscreen: bool,
    key: String,
    learned: Learned,
    learned_dirty: bool,
    pacer: Pacer,
    health: Health,
    /// Bumped with every new schedule.
    generation: u64,
    /// Start of the current decision and the last verdict check (s).
    since: f64,
    checked: f64,
    last_done: Option<(u64, f64)>,
    /// Refresh index of the last acquire (lock).
    last_idx: Option<i64>,
    notices: Vec<String>,
    /// Strategy failures judged this session (not first VRR strikes).
    failures: u32,
    /// Transient failures: kind, when to try it again, current back-off (s).
    retries: Vec<(Kind, f64, f64)>,
    /// Presentation feedback (real flip times) when the platform has it; then VRR
    /// health is judged on it instead of the acquire times.
    presented: Presentations,
    feedback: bool,
    /// Display setup: strategy kind on trial (A/B), not saved.
    trial: Option<Kind>,
    /// Lock: finish time minus deadline of recent frames (latency tuning).
    overshoots: std::collections::VecDeque<f64>,
    /// VRR failed once in this environment (a second failure is remembered).
    vrr_strike: bool,
    /// Rate waiting to be learned: value and since when it holds (s).
    learn_cand: Option<(f64, f64)>,
}

/// Failures that describe the environment (kept in the profile); others are
/// retried.
/// Failures remembered in the profile. A mode switch is retried instead (M20):
/// a transition (desktop reset, the user's own change) makes it miss VSyncs for a
/// moment, and rates that really fail are kept per rate (`own_modes.bad`).
fn persistent(k: Kind) -> bool {
    matches!(k, Kind::Vrr)
}

impl DisplaySync {
    pub fn new(target: Target, prefs: Prefs, now: f64) -> DisplaySync {
        let facts = Facts::new(target);
        let decision = decide(&facts, &prefs);
        DisplaySync {
            target,
            prefs,
            pacer: Pacer::new(decision, target, None, now, 0),
            health: Health::new(decision, target, None),
            facts,
            display: None,
            fullscreen: false,
            key: String::new(),
            learned: Learned::default(),
            learned_dirty: false,
            learn_cand: None,
            generation: 0,
            since: now,
            checked: now,
            last_done: None,
            last_idx: None,
            notices: Vec::new(),
            failures: 0,
            retries: Vec::new(),
            vrr_strike: false,
            presented: Presentations::default(),
            feedback: false,
            trial: None,
            overshoots: std::collections::VecDeque::new(),
        }
    }

    pub fn decision(&self) -> Decision {
        self.pacer.decision()
    }

    pub fn target(&self) -> Target {
        self.target
    }

    /// The machine's frame rate changed (PAL ↔ NTSC preset): new facts and a new
    /// schedule. The environment's profile stays (its strategy is only used where
    /// it is possible for the new rate).
    pub fn set_target(&mut self, target: Target, now: f64) {
        if target == self.target {
            return;
        }
        self.target = target;
        self.facts.target = target;
        self.retries.clear();
        self.vrr_strike = false;
        self.learn_cand = None;
        self.restart(now, "machine");
    }

    pub fn facts(&self) -> &Facts {
        &self.facts
    }

    pub fn display(&self) -> Option<&Display> {
        self.display.as_ref()
    }

    pub fn key(&self) -> &str {
        &self.key
    }

    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// The window is on a (new) display or changed its state: new facts, new
    /// decision. `learned` = the profile saved for this environment, if any.
    pub fn set_environment(
        &mut self,
        display: Display,
        fullscreen: bool,
        learned: Option<Learned>,
        mode_switch_ok: bool,
        now: f64,
    ) {
        self.key = display.key(fullscreen);
        let mut learned = learned.unwrap_or_default();
        learned.failed.retain(|&k| persistent(k));
        self.learned = learned.clone();
        self.learned_dirty = false;
        self.retries.clear();
        self.vrr_strike = false;
        let learned = Some(learned);
        self.facts = host::facts(
            self.target,
            &display,
            fullscreen,
            learned.as_ref(),
            mode_switch_ok,
        );
        self.display = Some(display);
        self.fullscreen = fullscreen;
        self.trial = None;
        self.restart(now, "display");
        if let Some(m) = self.learned.margin {
            self.pacer.margin = m.min(self.pacer.max_margin);
        }
    }

    /// Every strategy possible here, best first (display setup A/B; ignores
    /// overrides).
    pub fn candidates(&self) -> Vec<Decision> {
        let p = Prefs {
            force: None,
            ..self.prefs.clone()
        };
        crate::timing::candidates(&self.facts, &p)
    }

    /// What the automatic choice would be (with the global `[display] sync`, without
    /// the environment's override or a trial).
    pub fn auto_decision(&self) -> Decision {
        decide(&self.facts, &self.prefs)
    }

    /// The strategy kind confirmed for this environment, if it overrides the
    /// automatic choice.
    pub fn override_kind(&self) -> Option<Kind> {
        self.learned.force
    }

    pub fn trial(&self) -> Option<Kind> {
        self.trial
    }

    /// Display setup A/B: run `kind` (None = back to the normal choice) without
    /// saving anything.
    pub fn set_trial(&mut self, kind: Option<Kind>, now: f64) {
        if kind != self.trial {
            self.trial = kind;
            self.restart(now, "setup");
        }
    }

    /// Test assistant: keep `kinds` out of the automatic choice here (saved with the
    /// next [`DisplaySync::confirm`]).
    pub fn exclude(&mut self, kinds: &[Kind]) {
        for &k in kinds {
            if !self.learned.excluded.contains(&k) {
                self.learned.excluded.push(k);
            }
            if !self.facts.failed.contains(&k) {
                self.facts.failed.push(k);
            }
        }
    }

    /// Display setup: keep the running strategy for this environment (an override
    /// when it is not the automatic choice) and the current margin.
    pub fn confirm(&mut self, now: f64) {
        // The kind on trial counts even if a transient failure (a stall while
        // confirming) replaced it for the moment; likewise the automatic choice is
        // judged without transient failures.
        let kind = self
            .trial
            .unwrap_or_else(|| self.pacer.decision().strategy.kind());
        let mut steady = self.facts.clone();
        steady
            .failed
            .retain(|k| !self.retries.iter().any(|r| r.0 == *k));
        let auto = decide(&steady, &self.prefs).strategy.kind();
        self.learned.force = (kind != auto).then_some(kind);
        self.learned.margin = Some(self.pacer.margin);
        self.learned_dirty = true;
        self.trial = None;
        self.restart(now, "setup");
    }

    /// Display setup: forget the override, the tuned margin and the remembered
    /// failures of this environment (a strategy that failed once is tried again).
    pub fn reset_profile(&mut self, now: f64) {
        self.learned.force = None;
        self.learned.margin = None;
        self.learned.failed.clear();
        self.learned.excluded.clear();
        self.facts.failed.clear();
        self.retries.clear();
        self.vrr_strike = false;
        self.learned_dirty = true;
        self.trial = None;
        self.restart(now, "setup");
        self.pacer.margin = DEFAULT_MARGIN.min(self.pacer.max_margin);
    }

    /// Deadline margin before the VSync (s) and its upper bound.
    pub fn margin(&self) -> (f64, f64) {
        (self.pacer.margin, self.pacer.max_margin)
    }

    /// Set the margin of the running schedule (display setup; saved by
    /// [`DisplaySync::confirm`]).
    pub fn set_margin(&mut self, m: f64) {
        self.pacer.margin = m.clamp(0.0, self.pacer.max_margin);
    }

    /// Overshoot statistics of the frames finished since the last reset (lock).
    pub fn overshoot(&self) -> Option<Overshoot> {
        if self.overshoots.is_empty() {
            return None;
        }
        let mut v: Vec<f64> = self.overshoots.iter().copied().collect();
        v.sort_by(f64::total_cmp);
        let at = |q: f64| v[((v.len() - 1) as f64 * q).round() as usize];
        Some(Overshoot {
            frames: v.len(),
            p50: at(0.5),
            p99: at(0.99),
            max: v[v.len() - 1],
        })
    }

    pub fn reset_overshoot(&mut self) {
        self.overshoots.clear();
    }

    /// New user preferences (override, BFI, mode switch).
    pub fn set_prefs(&mut self, prefs: Prefs, now: f64) {
        if prefs != self.prefs {
            self.prefs = prefs;
            self.restart(now, "settings");
        }
    }

    /// Decide again and start a new schedule (the frame after the last finished one
    /// is the first of it).
    fn restart(&mut self, now: f64, why: &str) {
        let old = self.pacer.decision();
        let mut prefs = self.prefs.clone();
        if let Some(k) = self.trial.or(self.learned.force)
            && !prefs.free
        {
            prefs.force = Some(k);
        }
        let d = decide(&self.facts, &prefs);
        let next = self.last_done.map_or(0, |(n, _)| n + 1);
        let mut pacer = Pacer::new(d, self.target, self.facts.refresh, now, next);
        pacer.margin = self.pacer.margin.min(pacer.max_margin);
        self.pacer = pacer;
        self.health = Health::new(d, self.target, self.facts.refresh);
        self.generation += 1;
        self.since = now;
        self.checked = now;
        self.last_idx = None;
        if d.to_string() != old.to_string() {
            self.notices.push(format!("display: {old} → {d} ({why})"));
        }
    }

    /// Display output was interrupted (pause, hidden window): forget the timestamp
    /// history so the gap is not judged as missed VSyncs.
    pub fn resume(&mut self, now: f64) {
        self.health = Health::new(self.pacer.decision(), self.target, self.facts.refresh);
        self.since = now;
        self.checked = now;
        self.last_idx = None;
    }

    /// The render thread acquired a swapchain image at `t`; returns what to show.
    pub fn on_acquire(&mut self, t: f64) -> Plan {
        let d = self.pacer.decision();
        let vrr = d.strategy.kind() == Kind::Vrr;
        if t - self.since >= WARMUP && !(vrr && self.feedback) {
            self.health.observe(t);
        }
        if !vrr {
            self.last_idx = Some(self.pacer.on_vsync(t));
        }
        if t - self.checked >= VERDICT_EVERY && t - self.since >= WARMUP {
            self.checked = t;
            if let Some(v) = self.health.verdict() {
                self.apply(v, t);
                return Plan::Newest;
            }
            self.learn(t);
            self.retry(t);
        }
        self.plan()
    }

    /// The compositor showed an image at `t` (presentation feedback). `now` = when
    /// the feedback arrived (for discards, which carry no time).
    pub fn on_presented(
        &mut self,
        t: Option<f64>,
        refresh: Option<f64>,
        flags: (bool, bool),
        now: f64,
    ) {
        let Some(t) = t else {
            self.presented.discarded(now);
            return;
        };
        self.presented.presented(t, refresh, flags.0, flags.1);
        let vrr = self.pacer.decision().strategy.kind() == Kind::Vrr;
        if !self.feedback {
            // From now on VRR health uses the flips; drop the acquire history.
            self.feedback = true;
            if vrr {
                self.health = Health::new(self.pacer.decision(), self.target, self.facts.refresh);
            }
        }
        if vrr && t - self.since >= WARMUP {
            self.health.observe_flip(t);
        }
    }

    /// The desktop refused the mode switch: no more switches until the
    /// environment changes (not kept in the profile – M20 retries next time).
    pub fn mode_switch_failed(&mut self, now: f64) {
        Verdict::Failed(Kind::ModeSwitch, "").apply(&mut self.facts);
        self.restart(now, "mode switch refused");
    }

    /// Give a transiently failed strategy another chance when its time has come.
    fn retry(&mut self, t: f64) {
        let due: Vec<Kind> = self
            .retries
            .iter()
            .filter(|r| r.1 <= t)
            .map(|r| r.0)
            .collect();
        if due.is_empty() {
            return;
        }
        for r in &mut self.retries {
            if r.1 <= t {
                r.1 = f64::INFINITY;
            }
        }
        self.facts.failed.retain(|k| !due.contains(k));
        self.restart(t, "retry");
    }

    fn apply(&mut self, v: Verdict, now: f64) {
        // A rate change measured from acquire intervals scatters (median of a
        // jittery start: 99.05 and 100.16 Hz were stored for a 99.98 Hz mode) –
        // near the OS rate, the OS rate is the exact one.
        let v = match v {
            Verdict::RefreshChanged(hz) => Verdict::RefreshChanged(self.snap_os(hz)),
            v => v,
        };
        v.apply(&mut self.facts);
        let why = match v {
            Verdict::RefreshChanged(hz) => {
                // Far from the OS rate it is mostly a measurement across a mode
                // change (58.4 Hz was stored for a 60 Hz panel switching to and
                // from 50 Hz): use it now, but don't keep it.
                let os = self.display.as_ref().and_then(|d| d.output.refresh);
                if os.is_none_or(|os| ((os - hz) / os).abs() < OS_RATE_SNAP) {
                    self.learned.refresh = Some(hz);
                }
                format!("display runs at {hz:.3} Hz")
            }
            Verdict::Failed(Kind::Vrr, why) if !self.vrr_strike => {
                self.vrr_strike = true;
                self.retries.retain(|r| r.0 != Kind::Vrr);
                self.retries
                    .push((Kind::Vrr, now + VRR_RECHECK, VRR_RECHECK));
                format!("{why} – checking again")
            }
            Verdict::Failed(k, why) => {
                self.failures += 1;
                if persistent(k) {
                    if !self.learned.failed.contains(&k) {
                        self.learned.failed.push(k);
                    }
                } else {
                    match self.retries.iter_mut().find(|r| r.0 == k) {
                        Some(r) => {
                            r.2 = (r.2 * 2.0).min(RETRY_MAX);
                            r.1 = now + r.2;
                        }
                        None => self.retries.push((k, now + RETRY_FIRST, RETRY_FIRST)),
                    }
                }
                why.to_string()
            }
        };
        self.learned_dirty = true;
        self.restart(now, &why);
    }

    /// `hz`, or the OS-reported rate when the measurement is within
    /// [`OS_RATE_SNAP`] of it.
    fn snap_os(&self, hz: f64) -> f64 {
        match self.display.as_ref().and_then(|d| d.output.refresh) {
            Some(os) if ((os - hz) / os).abs() < OS_RATE_SNAP => os,
            _ => hz,
        }
    }

    /// Keep the measured refresh rate of a steady fixed-rate display.
    fn learn(&mut self, t: f64) {
        let clock = self.pacer.clock();
        if self.pacer.decision().strategy.kind() == Kind::Vrr
            || !clock.settled()
            || t - self.since < LEARN_AFTER
        {
            return;
        }
        let mut hz = clock.hz();
        if let Some(os) = self.display.as_ref().and_then(|d| d.output.refresh)
            && ((os - hz) / hz).abs() < OS_RATE_MATCH
        {
            hz = os;
        }
        if self
            .learned
            .refresh
            .is_some_and(|r| (r - hz).abs() <= 0.002)
        {
            self.learn_cand = None;
            return;
        }
        match self.learn_cand {
            // Same rate since this decision started: learn it once it held.
            Some((c, from)) if from >= self.since && ((c - hz) / c).abs() <= LEARN_TOL => {
                if t - from >= LEARN_STEADY {
                    self.learned.refresh = Some(hz);
                    self.learned_dirty = true;
                    self.learn_cand = None;
                }
            }
            _ => self.learn_cand = Some((hz, t)),
        }
    }

    fn plan(&self) -> Plan {
        let d = self.pacer.decision();
        match d.strategy {
            Strategy::Vrr { .. } => match self.pacer.vrr_grid() {
                Some(g) => Plan::Vrr(g),
                None => Plan::Newest,
            },
            Strategy::ModeSwitch { vrr: true, .. } => Plan::ByTime { cadence: false },
            Strategy::Lock { .. } | Strategy::ModeSwitch { .. } => {
                let Some(idx) = self.last_idx else {
                    return Plan::Newest;
                };
                // The image acquired now is shown on the next refresh.
                match self.pacer.show(idx + 1) {
                    Some(s) => Plan::Frame {
                        n: s.n,
                        light: d.light(s.phase),
                        until: self.pacer.clock().predict(idx + 1) - RENDER_GUARD,
                    },
                    None => Plan::Newest,
                }
            }
            Strategy::Cadence { .. } => Plan::ByTime { cadence: true },
            // Free: no blending – a judder now and then is better than ghosts.
            Strategy::Blend if self.prefs.free => Plan::Newest,
            Strategy::Blend => Plan::ByTime { cadence: false },
        }
    }

    /// Deadline (s) of the point `frac` (0..1) into frame `n` (emulation thread).
    pub fn due_at(&self, n: u64, frac: f64) -> f64 {
        self.pacer.due_at(n, frac)
    }

    /// Frame `n` was finished at `t` (emulation thread).
    pub fn completed(&mut self, n: u64, t: f64) {
        if let Some(due) = self.pacer.lock_due(n) {
            if self.overshoots.len() == OVERSHOOTS {
                self.overshoots.pop_front();
            }
            self.overshoots.push_back(t - due);
        }
        self.last_done = Some((n, t));
        self.pacer.completed(n, t);
    }

    /// Restart the schedule from `now` with frame `next` (after warp, a stall).
    pub fn rebase(&mut self, now: f64, next: u64) {
        self.pacer.rebase(now, next);
        self.last_idx = None;
    }

    /// Emulation speed factor (audio follows it).
    pub fn speed(&self) -> f64 {
        self.pacer.speed()
    }

    pub fn telemetry(&self, audio_fill: usize) -> Telemetry {
        let mut t = Telemetry::new(&self.pacer, &self.health, audio_fill);
        t.presented = self.presented.stats();
        t
    }

    /// Notices for the status line (strategy changes).
    /// How often a strategy failed at runtime this session.
    pub fn failures(&self) -> u32 {
        self.failures
    }

    pub fn take_notices(&mut self) -> Vec<String> {
        std::mem::take(&mut self.notices)
    }

    /// The profile of the current environment, once something new was learned.
    pub fn take_learned(&mut self) -> Option<(String, Learned, Decision)> {
        if !self.learned_dirty || self.key.is_empty() {
            return None;
        }
        self.learned_dirty = false;
        Some((
            self.key.clone(),
            self.learned.clone(),
            self.pacer.decision(),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::timing::host::{Output, VrrSetting};

    fn display(hz: f64) -> Display {
        Display {
            output: Output {
                name: "DP-9".into(),
                description: "Test".into(),
                w: 1920,
                h: 1080,
                refresh: Some(hz),
                vrr_setting: VrrSetting::Off,
                ..Output::default()
            },
            edid: None,
            os_vrr: None,
            own_modes: false,
        }
    }

    /// Drive the sync like the two threads would: VSyncs at `hz`, frames finished
    /// at their deadlines. Returns the frames the refreshes after `skip` s show.
    fn run(s: &mut DisplaySync, hz: f64, seconds: f64, skip: f64) -> Vec<u64> {
        let mut shown = Vec::new();
        let mut n = s.last_done.map_or(0, |(n, _)| n + 1);
        let period = 1.0 / hz;
        let mut next_vsync = (s.since / period).ceil() * period;
        let mut t = s.since;
        while t < seconds {
            let due = s.due_at(n, 1.0);
            if due <= next_vsync {
                t = due.max(t);
                s.completed(n, t);
                n += 1;
            } else {
                t = next_vsync;
                if let Plan::Frame { n: f, .. } = s.on_acquire(t)
                    && t > skip
                {
                    shown.push(f.min(n.saturating_sub(1)));
                }
                next_vsync += period;
            }
        }
        shown
    }

    #[test]
    fn locks_two_refreshes_per_frame_at_99_982_hz() {
        let mut s = DisplaySync::new(Target::PAL, Prefs::default(), 0.0);
        s.set_environment(display(99.982), false, None, false, 0.0);
        assert_eq!(s.decision().to_string(), "lock2");
        let shown = run(&mut s, 99.982, 20.0, 3.0);
        // Every frame exactly twice, none skipped.
        let (first, last) = (shown[0], *shown.last().unwrap());
        for f in first + 1..last {
            let c = shown.iter().filter(|&&x| x == f).count();
            assert_eq!(c, 2, "frame {f} shown {c} times");
        }
        assert!((s.speed() - 0.99727).abs() < 0.0002, "{}", s.speed());
        // The measured rate is learned for the profile.
        let (key, l, d) = s.take_learned().unwrap();
        assert!(key.contains("DP-9"));
        assert!((l.refresh.unwrap() - 99.982).abs() < 0.002);
        assert_eq!(d.to_string(), "lock2");
    }

    #[test]
    fn wrong_os_rate_is_corrected_by_measurement() {
        // The OS says 60 Hz (blend), the display really runs 100 Hz → lock2.
        let mut s = DisplaySync::new(Target::PAL, Prefs::default(), 0.0);
        s.set_environment(display(60.0), false, None, false, 0.0);
        assert_eq!(s.decision().to_string(), "blend");
        let _ = run(&mut s, 100.0, 4.0, 4.0);
        assert_eq!(s.decision().to_string(), "lock2");
        assert_eq!(s.take_notices().len(), 1);
        // That far from the OS rate it is used, not stored (mode changes measure
        // like this for a moment).
        assert!(s.take_learned().is_none_or(|(_, l, _)| l.refresh.is_none()));
    }

    /// Feed acquires at `hz` from `from` to `to`, skipping VSyncs in `gap`.
    fn vsyncs(s: &mut DisplaySync, hz: f64, from: f64, to: f64, gap: (f64, f64)) {
        let mut t = from;
        while t < to {
            if !(gap.0..gap.1).contains(&t) {
                s.on_acquire(t);
            }
            t += 1.0 / hz;
        }
    }

    #[test]
    fn a_short_rate_drift_is_not_learned() {
        let mut s = DisplaySync::new(Target::PAL, Prefs::default(), 0.0);
        let l = Learned {
            refresh: Some(99.982),
            ..Learned::default()
        };
        s.set_environment(display(99.982), false, Some(l), false, 0.0);
        let _ = s.take_learned();
        // The clock is pulled 0.2 % off for 6 s (screenshots, exit), then recovers.
        vsyncs(&mut s, 99.982, 0.0, 10.0, (0.0, 0.0));
        vsyncs(&mut s, 100.2, 10.0, 16.0, (0.0, 0.0));
        let drifted = s.take_learned().map(|(_, l, _)| l.refresh);
        assert!(drifted.is_none(), "learned {drifted:?}");
        // A rate that really changed and holds is learned.
        vsyncs(&mut s, 100.2, 16.0, 40.0, (0.0, 0.0));
        let (_, l, _) = s.take_learned().unwrap();
        assert!((l.refresh.unwrap() - 100.2).abs() < 0.01, "{:?}", l.refresh);
    }

    #[test]
    fn stall_right_after_a_monitor_change_is_not_judged() {
        let mut s = DisplaySync::new(Target::PAL, Prefs::default(), 0.0);
        s.set_environment(display(99.982), false, None, false, 0.0);
        assert_eq!(s.take_notices().len(), 1, "blend → lock2");
        // The compositor stalls the surface for 0.3 s while the window moves.
        vsyncs(&mut s, 99.982, 0.0, 6.0, (0.2, 0.5));
        assert_eq!(s.decision().to_string(), "lock2");
        assert!(s.take_notices().is_empty());
    }

    #[test]
    fn failed_lock_is_retried_not_remembered() {
        let mut s = DisplaySync::new(Target::PAL, Prefs::default(), 0.0);
        s.set_environment(display(99.982), false, None, false, 0.0);
        // A load spike after the warm-up: VSyncs missed again and again.
        let mut t = 0.0;
        let mut i = 0;
        while t < 5.0 {
            if !(2.0..2.5).contains(&t) || i % 10 != 0 {
                s.on_acquire(t);
            }
            t += 1.0 / 99.982;
            i += 1;
        }
        assert_eq!(s.decision().to_string(), "blend");
        let (_, l, _) = s.take_learned().unwrap();
        assert!(l.failed.is_empty(), "lock failure must not be persisted");
        // 30 s later the lock is tried again and holds.
        vsyncs(&mut s, 99.982, 5.0, 40.0, (0.0, 0.0));
        assert_eq!(s.decision().to_string(), "lock2");
        let notes = s.take_notices();
        assert!(notes.last().unwrap().contains("retry"), "{notes:?}");
        // The measured rate equals the OS rate → the exact OS number is kept.
        let (_, l, _) = s.take_learned().unwrap();
        assert_eq!(l.refresh, Some(99.982));
    }

    #[test]
    fn a_rate_change_near_the_os_rate_takes_the_os_rate() {
        // A profile with a mislearned rate (99.05 Hz, from a jittery start) on a
        // 99.982 Hz mode: the measured change snaps to the exact OS number.
        let mut s = DisplaySync::new(Target::PAL, Prefs::default(), 0.0);
        let l = Learned {
            refresh: Some(99.05),
            ..Learned::default()
        };
        s.set_environment(display(99.982), false, Some(l), false, 0.0);
        let _ = s.take_learned();
        // Acquires scatter by up to 0.2 ms around the VSyncs (render thread wake-ups).
        let jitter = [0.0, 0.00018, -0.00005, 0.0002, 0.00012, -0.0001, 0.00015];
        for i in 0..2000 {
            s.on_acquire(i as f64 / 99.982 + jitter[i % jitter.len()]);
        }
        let notes = s.take_notices();
        assert!(notes.iter().any(|n| n.contains("99.982")), "{notes:?}");
        let (_, l, d) = s.take_learned().unwrap();
        assert_eq!(l.refresh, Some(99.982));
        assert_eq!(d.to_string(), "lock2");
    }

    #[test]
    fn old_profiles_with_a_lock_failure_still_lock() {
        let mut s = DisplaySync::new(Target::PAL, Prefs::default(), 0.0);
        let l = Learned {
            refresh: Some(99.98),
            failed: vec![Kind::Lock],
            ..Learned::default()
        };
        s.set_environment(display(99.982), false, Some(l), false, 0.0);
        assert_eq!(s.decision().to_string(), "lock2");
    }

    #[test]
    fn refused_mode_switch_holds_for_the_session_only() {
        let mut s = DisplaySync::new(Target::PAL, Prefs::default(), 0.0);
        let mut d = display(60.0);
        d.output.modes = vec![(1920, 1080, 60.0), (1920, 1080, 50.0), (1920, 1080, 100.0)];
        s.set_environment(d.clone(), true, None, true, 0.0);
        let first = s.decision().to_string();
        assert!(first.starts_with("mode"), "{first}");
        s.mode_switch_failed(0.5);
        assert_eq!(s.decision().to_string(), "blend");
        // Not kept: the next environment (another start, a reconnect) tries again.
        assert!(s.take_learned().is_none_or(|(_, l, _)| l.failed.is_empty()));
        s.set_environment(d, true, None, true, 1.0);
        assert!(s.decision().to_string().starts_with("mode"));
    }

    #[test]
    fn vrr_health_uses_presentation_feedback() {
        // VRR 55-120 Hz (LFC) in fullscreen: acquires come at the fixed grid (no use for
        // judging), the flips follow the frames – the VRR must hold.
        let mut s = DisplaySync::new(Target::PAL, Prefs::default(), 0.0);
        let mut d = display(120.0);
        d.os_vrr = Some((55.0, 120.0));
        d.output.vrr_setting = VrrSetting::On;
        s.set_environment(d, true, None, false, 0.0);
        assert_eq!(s.decision().to_string(), "vrr2");
        let step = Target::PAL.period() / 2.0;
        let mut t = 0.0;
        let mut i = 0;
        while t < 6.0 {
            s.on_presented(Some(t), None, (true, true), t + 0.001);
            // Acquire times on a fixed 120 Hz grid would fail the VRR check.
            s.on_acquire((t * 120.0).ceil() / 120.0 + 1e-6 * i as f64);
            t += step;
            i += 1;
        }
        assert_eq!(s.decision().to_string(), "vrr2", "{:?}", s.take_notices());
        let p = s.telemetry(0).presented.unwrap();
        assert!((p.hz - 100.25).abs() < 0.05, "{p:?}");
        // Flips snapping to a fixed grid instead: VRR is dropped.
        let mut t2 = t;
        while t2 < t + 4.0 {
            let shown = (t2 * 120.0).ceil() / 120.0;
            s.on_presented(Some(shown), Some(1.0 / 120.0), (true, true), shown);
            s.on_acquire(shown);
            t2 += step;
        }
        assert_ne!(s.decision().to_string(), "vrr2");
    }

    /// A first VRR failure (panel not following yet) is checked again after
    /// `VRR_RECHECK`; only a second failure goes into the profile.
    #[test]
    fn vrr_failure_is_rechecked_before_it_is_remembered() {
        let mut s = DisplaySync::new(Target::PAL, Prefs::default(), 0.0);
        let mut d = display(120.0);
        d.os_vrr = Some((55.0, 120.0));
        d.output.vrr_setting = VrrSetting::On;
        s.set_environment(d, true, None, false, 0.0);
        let step = Target::PAL.period() / 2.0;
        // Flips on the fixed 120 Hz grid: the panel does not follow.
        let grid = |s: &mut DisplaySync, from: f64, to: f64| {
            let mut t = from;
            while t < to {
                let shown = (t * 120.0).ceil() / 120.0;
                s.on_presented(Some(shown), Some(1.0 / 120.0), (true, true), shown);
                s.on_acquire(shown);
                t += step;
            }
        };
        grid(&mut s, 0.0, 4.0);
        assert_ne!(s.decision().to_string(), "vrr2");
        assert!(
            s.take_learned()
                .is_none_or(|(_, l, _)| !l.failed.contains(&Kind::Vrr)),
            "first failure must not be remembered"
        );
        // Retried after VRR_RECHECK, fails again: now it is remembered.
        let mut retried = false;
        let mut t = 4.0;
        while t < 20.0 {
            grid(&mut s, t, t + 0.1);
            retried |= s.decision().to_string() == "vrr2";
            t += 0.1;
        }
        assert!(retried, "VRR was not tried again");
        assert_ne!(s.decision().to_string(), "vrr2");
        let (_, l, _) = s.take_learned().unwrap();
        assert!(l.failed.contains(&Kind::Vrr));
    }

    #[test]
    fn setup_trial_confirm_and_reset() {
        let mut s = DisplaySync::new(Target::PAL, Prefs::default(), 0.0);
        s.set_environment(display(99.982), false, None, false, 0.0);
        let tags: Vec<String> = s.candidates().iter().map(|d| d.to_string()).collect();
        assert_eq!(tags, ["lock2", "blend"]);
        // A/B: blend on trial, nothing saved.
        s.set_trial(Some(Kind::Blend), 1.0);
        assert_eq!(s.decision().to_string(), "blend");
        assert_eq!(s.auto_decision().to_string(), "lock2");
        assert!(s.take_learned().is_none());
        // Confirmed: an override for this environment.
        s.set_margin(0.0052);
        s.confirm(2.0);
        assert_eq!(s.decision().to_string(), "blend");
        assert_eq!(s.trial(), None);
        let (_, l, _) = s.take_learned().unwrap();
        assert_eq!(l.force, Some(Kind::Blend));
        assert_eq!(l.margin, Some(0.0052));
        // The profile brings both back.
        s.set_environment(display(99.982), false, Some(l), false, 3.0);
        assert_eq!(s.decision().to_string(), "blend");
        assert_eq!(s.margin().0, 0.0052);
        // Confirming the automatic choice clears the override.
        s.set_trial(Some(Kind::Lock), 4.0);
        s.confirm(4.0);
        let (_, l, _) = s.take_learned().unwrap();
        assert_eq!(l.force, None);
        assert_eq!(s.decision().to_string(), "lock2");
        s.reset_profile(5.0);
        let (_, l, _) = s.take_learned().unwrap();
        assert_eq!((l.force, l.margin), (None, None));
        // A remembered failure is forgotten too.
        s.apply(Verdict::Failed(Kind::Vrr, "test"), 6.0);
        s.apply(Verdict::Failed(Kind::Vrr, "test"), 6.0);
        assert_eq!(s.take_learned().unwrap().1.failed, vec![Kind::Vrr]);
        s.reset_profile(7.0);
        assert!(s.take_learned().unwrap().1.failed.is_empty());
        assert!(s.facts().failed.is_empty());
        assert_eq!(s.margin().0, DEFAULT_MARGIN);
    }

    #[test]
    fn confirm_keeps_the_trial_through_a_transient_failure() {
        let mut s = DisplaySync::new(Target::PAL, Prefs::default(), 0.0);
        s.set_environment(display(99.982), false, None, false, 0.0);
        s.set_trial(Some(Kind::Lock), 0.0);
        // A stall right before confirming drops the lock for the moment.
        s.apply(Verdict::Failed(Kind::Lock, "VSyncs missed"), 1.0);
        assert_eq!(s.decision().to_string(), "blend");
        s.confirm(1.5);
        let (_, l, _) = s.take_learned().unwrap();
        assert_eq!(l.force, None, "lock is the automatic choice – no override");
        // Confirming blend there is a real override.
        s.set_trial(Some(Kind::Blend), 2.0);
        s.confirm(2.5);
        assert_eq!(s.take_learned().unwrap().1.force, Some(Kind::Blend));
    }

    #[test]
    fn lock_records_overshoot_and_tunes_the_margin() {
        let mut s = DisplaySync::new(Target::PAL, Prefs::default(), 0.0);
        s.set_environment(display(99.982), false, None, false, 0.0);
        let _ = run(&mut s, 99.982, 10.0, 10.0);
        let o = s.overshoot().unwrap();
        // The synthetic run finishes every frame exactly at its deadline.
        assert!(o.frames > 400, "{o:?}");
        assert!(o.p99.abs() < 1e-9 && o.max.abs() < 1e-9, "{o:?}");
        let m = tuned_margin(&o, s.margin().1);
        assert!((m - (RENDER_GUARD + TUNE_SAFETY)).abs() < 1e-12, "{m}");
        // Frames that finish early allow a smaller margin, down to the floor.
        let early = Overshoot { p99: -0.001, ..o };
        assert!((tuned_margin(&early, 0.01) - 0.0025).abs() < 1e-12);
        let very_early = Overshoot { p99: -0.01, ..o };
        assert_eq!(tuned_margin(&very_early, 0.01), TUNE_MIN);
        let late = Overshoot {
            frames: 100,
            p50: 0.0005,
            p99: 0.002,
            max: 0.004,
        };
        assert!((tuned_margin(&late, 0.010) - 0.0055).abs() < 1e-12);
        assert_eq!(tuned_margin(&Overshoot { p99: 0.02, ..late }, 0.010), 0.010);
        s.reset_overshoot();
        assert!(s.overshoot().is_none());
    }
}
