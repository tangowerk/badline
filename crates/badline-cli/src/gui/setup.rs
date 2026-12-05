//! Display setup (M13 S3a): the user's machine is parked, the own test program
//! (`assets/displaytest`) runs in the real emulation, and the user compares the
//! strategies possible on this display (A/B), checks fullscreen, tunes the latency
//! margin and confirms the result for this environment. See SPEC "Decisions (M13 S3
//! setup screen)".

use egui::{Align2, RichText};
use egui_winit::winit::keyboard::KeyCode;

use super::presented::PresentLog;
use super::sync::{DisplaySync, Overshoot, tuned_margin};
use crate::timing::Kind;
use crate::timing::presentlog::{Record, Report, analyse};

/// The test program (MIT, built from `assets/displaytest/displaytest.asm` with acme).
pub const TEST_PRG: &[u8] = include_bytes!("../../assets/displaytest/displaytest.prg");
/// Control bytes of the test program.
const SCENE: u16 = 0x033c;
const SPRITE_SPEED: u16 = 0x033d;
const SCROLL_SPEED: u16 = 0x033e;
/// Rows 23 and 24 of the test program's screen belong to the host.
const STATUS_ROWS: u16 = 0x0400 + 23 * 40;
/// Measurement time after every change (strategy, environment) (s).
pub const MEASURE: f64 = 10.0;
/// Frames needed for the latency tuning.
const TUNE_FRAMES: usize = 200;
/// Margin step of the manual override (s).
const MARGIN_STEP: f64 = 0.0005;

const SPRITE_DEFAULT: u8 = 2;
const SCROLL_DEFAULT: u8 = 1;

/// RAM values the test machine starts with.
pub fn initial_pokes() -> Vec<(u16, u8)> {
    vec![
        (SCENE, 1),
        (SPRITE_SPEED, SPRITE_DEFAULT),
        (SCROLL_SPEED, SCROLL_DEFAULT),
    ]
}

/// Screen code of an ASCII character (upper-case character set).
fn screen_code(c: char) -> u8 {
    match c {
        '@' => 0,
        'A'..='Z' => c as u8 - b'A' + 1,
        'a'..='z' => c as u8 - b'a' + 1,
        ' '..='?' => c as u8,
        _ => b' ',
    }
}

/// The two host status rows as RAM writes (40 columns each, padded).
pub fn status_pokes(lines: &[String; 2]) -> Vec<(u16, u8)> {
    let mut out = Vec::with_capacity(80);
    for (row, line) in lines.iter().enumerate() {
        let mut chars = line.chars();
        for col in 0..40u16 {
            let c = chars.next().unwrap_or(' ');
            out.push((STATUS_ROWS + row as u16 * 40 + col, screen_code(c)));
        }
    }
    out
}

/// What a key or button in the setup does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SetupKey {
    Next,
    Prev,
    /// Try this strategy kind.
    Pick(Kind),
    Scene(u8),
    Faster,
    Slower,
    MarginUp,
    MarginDown,
    /// Keep the running strategy and margin for this environment, leave.
    Confirm,
    /// Leave without saving.
    Cancel,
    /// Toggle fullscreen (check the strategies there too).
    Fullscreen,
    Pro,
    /// Forget this environment's override and margin.
    ResetProfile,
    /// Start (or stop) the test assistant.
    Assistant,
    /// Test assistant: what the user saw with the strategy that just ran.
    Seen(Seen),
    /// Assistant: no verdict for this strategy (key S).
    Skip,
    /// Write the test report (ZIP).
    Export,
    /// Open the folder of the last report.
    OpenFolder,
    /// Accept system-change proposal n (M13 S4) with this scope.
    Accept(u8, Scope),
    /// Decline proposal n (remembered for this environment).
    Decline(u8),
    /// Undo the permanent system change with this journal id.
    ResetChange(u64),
}

/// How long an accepted system change lasts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scope {
    /// Mode: switch whenever badline goes fullscreen here (consent), back after.
    Fullscreen,
    /// Now, until badline quits.
    Session,
    /// Into the desktop's own settings (Reset button undoes it).
    Permanent,
}

impl Scope {
    pub fn label(self) -> &'static str {
        match self {
            Scope::Fullscreen => "In fullscreen",
            Scope::Session => "Until quit",
            Scope::Permanent => "Permanently",
        }
    }
}

/// A system change proposal as the panel shows it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ProposalRow {
    pub text: String,
    pub scopes: Vec<Scope>,
}

/// System changes for the panel (filled by the GUI, M13 S4).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SystemInfo {
    pub proposals: Vec<ProposalRow>,
    /// Permanent changes (journal id, label).
    pub changes: Vec<(u64, String)>,
}

/// The user's verdict on one strategy in the test assistant.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Seen {
    Smooth,
    Judders,
    Tearing,
    Flickers,
    Skipped,
}

impl Seen {
    pub fn name(self) -> &'static str {
        match self {
            Seen::Smooth => "smooth",
            Seen::Judders => "judders",
            Seen::Tearing => "tearing",
            Seen::Flickers => "flickers",
            Seen::Skipped => "skipped",
        }
    }

    /// The strategy is kept out of the automatic choice afterwards.
    pub fn excludes(self) -> bool {
        matches!(self, Seen::Judders | Seen::Tearing)
    }
}

/// Key → setup action (all keys belong to the setup while it runs).
pub fn key_action(code: KeyCode, shift: bool) -> Option<SetupKey> {
    Some(match code {
        KeyCode::Tab if shift => SetupKey::Prev,
        KeyCode::Tab | KeyCode::ArrowRight => SetupKey::Next,
        KeyCode::ArrowLeft => SetupKey::Prev,
        KeyCode::Digit1 | KeyCode::Numpad1 => SetupKey::Scene(1),
        KeyCode::Digit2 | KeyCode::Numpad2 => SetupKey::Scene(2),
        KeyCode::Digit3 | KeyCode::Numpad3 => SetupKey::Scene(3),
        // Scene 4 does not exist: in the assistant 1-4 are the verdicts.
        KeyCode::Digit4 | KeyCode::Numpad4 => SetupKey::Scene(4),
        KeyCode::KeyS => SetupKey::Skip,
        KeyCode::KeyA => SetupKey::Assistant,
        KeyCode::KeyE => SetupKey::Export,
        KeyCode::KeyO => SetupKey::OpenFolder,
        KeyCode::ArrowUp => SetupKey::Faster,
        KeyCode::ArrowDown => SetupKey::Slower,
        KeyCode::Equal | KeyCode::NumpadAdd | KeyCode::PageUp => SetupKey::MarginUp,
        KeyCode::Minus | KeyCode::NumpadSubtract | KeyCode::PageDown => SetupKey::MarginDown,
        KeyCode::Enter | KeyCode::NumpadEnter => SetupKey::Confirm,
        KeyCode::Escape => SetupKey::Cancel,
        KeyCode::KeyF => SetupKey::Fullscreen,
        KeyCode::KeyP => SetupKey::Pro,
        KeyCode::KeyR => SetupKey::ResetProfile,
        _ => return None,
    })
}

/// Scripted setup keys for self-tests: `BADLINE_SETUP_KEYS="3:next,6:scene2"` =
/// (seconds after the setup opened, key) pairs.
pub fn script_from_env() -> Vec<(f64, SetupKey)> {
    std::env::var("BADLINE_SETUP_KEYS")
        .map(|s| parse_script(&s))
        .unwrap_or_default()
}

fn parse_script(s: &str) -> Vec<(f64, SetupKey)> {
    let mut out: Vec<(f64, SetupKey)> = s
        .split(',')
        .filter_map(|item| {
            let (t, name) = item.trim().split_once(':')?;
            let k = match name {
                "next" => SetupKey::Next,
                "prev" => SetupKey::Prev,
                "scene1" => SetupKey::Scene(1),
                "scene2" => SetupKey::Scene(2),
                "scene3" => SetupKey::Scene(3),
                "faster" => SetupKey::Faster,
                "slower" => SetupKey::Slower,
                "up" => SetupKey::MarginUp,
                "down" => SetupKey::MarginDown,
                "confirm" => SetupKey::Confirm,
                "cancel" => SetupKey::Cancel,
                "fullscreen" => SetupKey::Fullscreen,
                "pro" => SetupKey::Pro,
                "reset" => SetupKey::ResetProfile,
                "assistant" => SetupKey::Assistant,
                "smooth" => SetupKey::Seen(Seen::Smooth),
                "judders" => SetupKey::Seen(Seen::Judders),
                "tearing" => SetupKey::Seen(Seen::Tearing),
                "flickers" => SetupKey::Seen(Seen::Flickers),
                "skip" => SetupKey::Skip,
                "export" => SetupKey::Export,
                // System-change proposals: accept-<n>-<fullscreen|session|permanent>,
                // decline-<n>, resetchange-<journal id>.
                n => {
                    let mut it = n.split('-');
                    match (it.next(), it.next(), it.next()) {
                        (Some("accept"), Some(i), Some(sc)) => SetupKey::Accept(
                            i.parse().ok()?,
                            match sc {
                                "fullscreen" => Scope::Fullscreen,
                                "session" => Scope::Session,
                                "permanent" => Scope::Permanent,
                                _ => return None,
                            },
                        ),
                        (Some("decline"), Some(i), None) => SetupKey::Decline(i.parse().ok()?),
                        (Some("resetchange"), Some(i), None) => {
                            SetupKey::ResetChange(i.parse().ok()?)
                        }
                        _ => return None,
                    }
                }
            };
            Some((t.parse().ok()?, k))
        })
        .collect();
    out.sort_by(|a, b| a.0.total_cmp(&b.0));
    out
}

/// What the app has to do after a setup action.
#[derive(Debug, PartialEq)]
pub enum Outcome {
    None,
    /// Write these bytes into the test machine.
    Pokes(Vec<(u16, u8)>),
    Fullscreen,
    /// Write the test report.
    Export,
    OpenFolder(std::path::PathBuf),
    /// Leave the setup (the sync was already told whether to keep anything).
    Leave,
}

/// Seconds per strategy in the test assistant, and the start-up part the analysis
/// leaves out.
pub const STEP: f64 = 10.0;
const STEP_SKIP: f64 = 2.0;
/// Pro view history length (samples).
const HISTORY: usize = 1200;

/// One strategy's run in the test assistant.
pub struct StepResult {
    pub kind: Kind,
    pub tag: String,
    pub seen: Option<Seen>,
    /// Present-log analysis of the run (without the first [`STEP_SKIP`] s).
    pub report: Option<Report>,
    pub records: Vec<Record>,
    pub speed_dev: f64,
    pub margin: f64,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Phase {
    /// The strategy runs; the step ends at `since + STEP`.
    Running { since: f64 },
    /// Waiting for the user's verdict.
    Verdict,
    /// All done: ranking, `pick` preselected.
    Done,
}

pub struct Assistant {
    queue: std::collections::VecDeque<Kind>,
    pub total: usize,
    pub phase: Phase,
    pub results: Vec<StepResult>,
    /// Ranking: the result to confirm.
    pub pick: usize,
    /// The pick was confirmed (saved); the setup stays open for the report until
    /// Enter or Esc.
    pub saved: bool,
}

impl Assistant {
    /// The preselection: the first strategy judged smooth (results are in the
    /// automatic order), else the first one not excluded, else the first.
    fn best(&self) -> usize {
        let seen = |i: usize| self.results[i].seen;
        (0..self.results.len())
            .find(|&i| seen(i) == Some(Seen::Smooth))
            .or_else(|| (0..self.results.len()).find(|&i| !seen(i).is_some_and(Seen::excludes)))
            .unwrap_or(0)
    }
}

/// Recent values for the pro view graphs.
#[derive(Default)]
pub struct History {
    /// Display intervals (flips, else acquires), ms.
    pub interval: std::collections::VecDeque<f32>,
    /// Audio fill (samples) and speed deviation (%), sampled every 50 ms.
    pub fill: std::collections::VecDeque<f32>,
    pub speed: std::collections::VecDeque<f32>,
    sampled: f64,
}

fn push(q: &mut std::collections::VecDeque<f32>, v: f32) {
    if q.len() == HISTORY {
        q.pop_front();
    }
    q.push_back(v);
}

/// Latency tuning state of the current measurement.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Tuning {
    Measuring,
    /// Margin set from the measurement.
    Tuned(Overshoot),
    /// The user set the margin.
    Manual,
    /// Nothing to tune (no lock) or too few frames.
    NotApplicable,
}

pub struct SetupMode {
    /// Start of the current measurement.
    started: f64,
    env_key: String,
    pub scene: u8,
    pub sprite_speed: u8,
    pub tuning: Tuning,
    pub pro: bool,
    /// Margin when the setup opened (restored on cancel).
    margin_before: f64,
    text: [String; 2],
    pub assistant: Option<Assistant>,
    pub history: History,
    /// The last test report written.
    pub report: Option<std::path::PathBuf>,
}

/// Everything the panel shows, read from the sync in one lock.
pub struct Info {
    pub display: String,
    pub fullscreen: bool,
    /// Possible strategies (tag, kind), best first.
    pub candidates: Vec<(String, Kind)>,
    pub current: Kind,
    pub current_tag: String,
    pub auto: Kind,
    pub override_kind: Option<Kind>,
    pub refresh: Option<f64>,
    pub vrr: Option<(f64, f64)>,
    pub speed_dev: f64,
    pub jitter_ms: f64,
    pub margin: f64,
    pub lock: bool,
    pub overshoot: Option<Overshoot>,
    pub late: u32,
    pub slips: u32,
    pub presented: Option<crate::timing::health::PresentStats>,
    pub audio_fill: usize,
    /// Measurement progress 0..1.
    pub progress: f32,
    /// Test assistant: progress of the running step 0..1.
    pub step_progress: f32,
    pub system: SystemInfo,
}

impl SetupMode {
    pub fn new(s: &mut DisplaySync, now: f64) -> SetupMode {
        let mut m = SetupMode {
            started: now,
            env_key: s.key().to_string(),
            scene: 1,
            sprite_speed: SPRITE_DEFAULT,
            tuning: Tuning::Measuring,
            pro: false,
            margin_before: s.margin().0,
            text: Default::default(),
            assistant: None,
            history: History::default(),
            report: None,
        };
        m.remeasure(s, now);
        m
    }

    /// Start a new measurement (after a strategy or environment change).
    fn remeasure(&mut self, s: &mut DisplaySync, now: f64) {
        self.started = now;
        s.reset_overshoot();
        if self.tuning != Tuning::Manual {
            self.tuning = Tuning::Measuring;
        }
    }

    pub fn progress(&self, now: f64) -> f32 {
        ((now - self.started) / MEASURE).clamp(0.0, 1.0) as f32
    }

    /// A display interval (ms) for the pro view.
    pub fn sample_interval(&mut self, ms: f32) {
        push(&mut self.history.interval, ms);
    }

    /// Run a key/button action.
    pub fn apply(
        &mut self,
        k: SetupKey,
        s: &mut DisplaySync,
        log: &mut PresentLog,
        now: f64,
    ) -> Outcome {
        if k == SetupKey::OpenFolder {
            return match self.report.as_ref().and_then(|p| p.parent()) {
                Some(d) => Outcome::OpenFolder(d.to_path_buf()),
                None => Outcome::None,
            };
        }
        if self.assistant.is_some() {
            return self.assistant_key(k, s, log, now);
        }
        match k {
            SetupKey::Next | SetupKey::Prev => {
                let kinds = kinds(s);
                let cur = s.decision().strategy.kind();
                let i = kinds.iter().position(|&x| x == cur).unwrap_or(0);
                let n = kinds.len();
                let j = if k == SetupKey::Next {
                    (i + 1) % n
                } else {
                    (i + n - 1) % n
                };
                self.try_kind(kinds[j], s, now);
                Outcome::None
            }
            SetupKey::Pick(kind) => {
                self.try_kind(kind, s, now);
                Outcome::None
            }
            SetupKey::Scene(n) => {
                self.scene = n;
                Outcome::Pokes(vec![(SCENE, n)])
            }
            SetupKey::Faster | SetupKey::Slower => {
                self.sprite_speed = if k == SetupKey::Faster {
                    (self.sprite_speed + 1).min(7)
                } else {
                    self.sprite_speed.saturating_sub(1)
                };
                Outcome::Pokes(vec![(SPRITE_SPEED, self.sprite_speed)])
            }
            SetupKey::MarginUp | SetupKey::MarginDown => {
                let (m, _) = s.margin();
                let step = if k == SetupKey::MarginUp {
                    MARGIN_STEP
                } else {
                    -MARGIN_STEP
                };
                // Round to the step so repeated presses stay on a clean grid.
                let m = ((m + step) / MARGIN_STEP).round() * MARGIN_STEP;
                s.set_margin(m.max(MARGIN_STEP));
                self.tuning = Tuning::Manual;
                s.reset_overshoot();
                Outcome::None
            }
            SetupKey::Confirm => {
                s.confirm(now);
                Outcome::Leave
            }
            SetupKey::Cancel => {
                s.set_trial(None, now);
                s.set_margin(self.margin_before);
                Outcome::Leave
            }
            SetupKey::Fullscreen => Outcome::Fullscreen,
            SetupKey::Pro => {
                self.pro = !self.pro;
                Outcome::None
            }
            SetupKey::ResetProfile => {
                s.reset_profile(now);
                self.tuning = Tuning::Measuring;
                self.remeasure(s, now);
                Outcome::None
            }
            SetupKey::Assistant => self.start_assistant(s, log, now),
            SetupKey::Export => Outcome::Export,
            SetupKey::Seen(_)
            | SetupKey::Skip
            | SetupKey::OpenFolder
            | SetupKey::Accept(..)
            | SetupKey::Decline(_)
            | SetupKey::ResetChange(_) => Outcome::None,
        }
    }

    /// Test assistant: every possible strategy in turn with the motion scene.
    fn start_assistant(&mut self, s: &mut DisplaySync, log: &mut PresentLog, now: f64) -> Outcome {
        let mut queue: std::collections::VecDeque<Kind> = kinds(s).into();
        let total = queue.len();
        let Some(first) = queue.pop_front() else {
            return Outcome::None;
        };
        self.assistant = Some(Assistant {
            queue,
            total,
            phase: Phase::Running { since: now },
            results: Vec::new(),
            pick: 0,
            saved: false,
        });
        self.run_step(first, s, log, now);
        self.scene = 1;
        Outcome::Pokes(vec![(SCENE, 1)])
    }

    fn run_step(&mut self, k: Kind, s: &mut DisplaySync, log: &mut PresentLog, now: f64) {
        s.set_trial(Some(k), now);
        self.remeasure(s, now);
        log.start_capture();
        if let Some(a) = &mut self.assistant {
            a.phase = Phase::Running { since: now };
        }
    }

    fn assistant_key(
        &mut self,
        k: SetupKey,
        s: &mut DisplaySync,
        log: &mut PresentLog,
        now: f64,
    ) -> Outcome {
        // Keys that work in every phase.
        let saved = self.assistant.as_ref().is_some_and(|a| a.saved);
        match k {
            SetupKey::Cancel | SetupKey::Confirm if saved => return Outcome::Leave,
            SetupKey::Cancel | SetupKey::Assistant => {
                // Back to the plain setup.
                self.assistant = None;
                log.take_capture();
                s.set_trial(None, now);
                self.remeasure(s, now);
                return Outcome::None;
            }
            SetupKey::Fullscreen => return Outcome::None,
            SetupKey::Pro => {
                self.pro = !self.pro;
                return Outcome::None;
            }
            SetupKey::Export => return Outcome::Export,
            SetupKey::Faster | SetupKey::Slower => {
                let a2 = self.assistant.take();
                let o = self.apply(k, s, log, now);
                self.assistant = a2;
                return o;
            }
            _ => {}
        }
        let a = self.assistant.as_mut().unwrap();
        match a.phase {
            Phase::Running { .. } => Outcome::None,
            Phase::Verdict => {
                let seen = match k {
                    SetupKey::Seen(v) => v,
                    SetupKey::Scene(1) => Seen::Smooth,
                    SetupKey::Scene(2) => Seen::Judders,
                    SetupKey::Scene(3) => Seen::Tearing,
                    SetupKey::Scene(4) => Seen::Flickers,
                    SetupKey::Skip => Seen::Skipped,
                    _ => return Outcome::None,
                };
                if let Some(r) = a.results.last_mut() {
                    r.seen = Some(seen);
                }
                match a.queue.pop_front() {
                    Some(next) => self.run_step(next, s, log, now),
                    None => {
                        a.phase = Phase::Done;
                        a.pick = a.best();
                        let kind = a.results[a.pick].kind;
                        s.set_trial(Some(kind), now);
                        self.remeasure(s, now);
                    }
                }
                Outcome::None
            }
            Phase::Done => match k {
                SetupKey::Next | SetupKey::Prev | SetupKey::Pick(_) => {
                    let n = a.results.len();
                    a.pick = match k {
                        SetupKey::Next => (a.pick + 1) % n,
                        SetupKey::Prev => (a.pick + n - 1) % n,
                        SetupKey::Pick(kind) => a
                            .results
                            .iter()
                            .position(|r| r.kind == kind)
                            .unwrap_or(a.pick),
                        _ => a.pick,
                    };
                    a.saved = false;
                    let kind = a.results[a.pick].kind;
                    s.set_trial(Some(kind), now);
                    self.remeasure(s, now);
                    Outcome::None
                }
                SetupKey::Confirm => {
                    let pick = a.results[a.pick].kind;
                    let out: Vec<Kind> = a
                        .results
                        .iter()
                        .filter(|r| r.kind != pick && r.seen.is_some_and(Seen::excludes))
                        .map(|r| r.kind)
                        .collect();
                    s.exclude(&out);
                    s.set_trial(Some(pick), now);
                    s.confirm(now);
                    // Stay for the report; Enter/Esc again leaves.
                    a.saved = true;
                    Outcome::None
                }
                _ => Outcome::None,
            },
        }
    }

    fn try_kind(&mut self, k: Kind, s: &mut DisplaySync, now: f64) {
        if k != s.decision().strategy.kind() {
            s.set_trial(Some(k), now);
            self.remeasure(s, now);
        }
    }

    /// Per redraw: follow environment changes, finish the measurement (latency
    /// tuning), and return new status rows for the test machine if they changed.
    pub fn update(
        &mut self,
        s: &mut DisplaySync,
        log: &mut PresentLog,
        audio_fill: usize,
        now: f64,
    ) -> Option<Vec<(u16, u8)>> {
        if now - self.history.sampled >= 0.05 {
            self.history.sampled = now;
            push(&mut self.history.fill, audio_fill as f32);
            push(&mut self.history.speed, ((s.speed() - 1.0) * 100.0) as f32);
        }
        if let Some(a) = &mut self.assistant
            && let Phase::Running { since } = a.phase
            && now - since >= STEP
        {
            let records = log.take_capture();
            let report = (!records.is_empty()).then(|| analyse(&records, STEP_SKIP));
            let d = s.decision();
            a.results.push(StepResult {
                kind: d.strategy.kind(),
                tag: d.to_string(),
                seen: None,
                report,
                records,
                speed_dev: s.speed() - 1.0,
                margin: s.margin().0,
            });
            a.phase = Phase::Verdict;
        }
        if s.key() != self.env_key {
            self.env_key = s.key().to_string();
            self.margin_before = s.margin().0;
            self.remeasure(s, now);
        }
        if self.tuning == Tuning::Measuring && now - self.started >= MEASURE {
            let lock = s.decision().strategy.lock_k().is_some();
            self.tuning = match s.overshoot() {
                Some(o) if lock && o.frames >= TUNE_FRAMES => {
                    s.set_margin(tuned_margin(&o, s.margin().1));
                    Tuning::Tuned(o)
                }
                _ => Tuning::NotApplicable,
            };
        }
        let text = self.status_text(s, now);
        if text != self.text {
            self.text = text;
            return Some(status_pokes(&self.text));
        }
        None
    }

    fn status_text(&self, s: &DisplaySync, now: f64) -> [String; 2] {
        let d = s.decision();
        let tel = s.telemetry(0);
        let hz = tel
            .display_hz
            .map_or(String::new(), |h| format!(" {h:.2} HZ"));
        let first = format!(
            "{}{hz} {:+.2}% MARGIN {:.1}MS",
            d.to_string().to_uppercase(),
            tel.speed_dev * 100.0,
            s.margin().0 * 1e3
        );
        let second = if let Some(a) = &self.assistant {
            match a.phase {
                Phase::Running { since } => format!(
                    "ASSISTANT {}/{}  WATCH {:.0} S",
                    a.results.len() + 1,
                    a.total,
                    (STEP - (now - since)).max(0.0).ceil()
                ),
                Phase::Verdict => "1 SMOOTH 2 JUDDER 3 TEARING 4 FLICKER".to_string(),
                Phase::Done if a.saved => "SAVED  E REPORT  ENTER LEAVE".to_string(),
                Phase::Done => "RANKING  TAB PICK  ENTER OK".to_string(),
            }
        } else if self.tuning == Tuning::Measuring {
            format!(
                "MEASURING {:.0} S  TAB A/B  ENTER OK",
                (MEASURE - (now - self.started)).max(0.0).ceil()
            )
        } else {
            let auto = s.auto_decision().strategy.kind() == d.strategy.kind();
            format!(
                "{}  TAB A/B  ENTER OK  ESC",
                if auto { "AUTO CHOICE" } else { "OVERRIDE" }
            )
        };
        [first, second]
    }

    /// Collect what the panel shows.
    pub fn info(&self, s: &DisplaySync, audio_fill: usize, now: f64) -> Info {
        let d = s.decision();
        let tel = s.telemetry(audio_fill);
        let mut candidates: Vec<(String, Kind)> = Vec::new();
        for c in s.candidates() {
            let k = c.strategy.kind();
            if !candidates.iter().any(|x| x.1 == k) {
                candidates.push((c.to_string(), k));
            }
        }
        let display = s.display().map_or("unknown display".to_string(), |d| {
            let name = if d.output.description.is_empty() {
                d.output.name.clone()
            } else {
                format!("{} {}", d.output.name, d.output.description)
            };
            format!("{name} · {}×{}", d.output.w, d.output.h)
        });
        Info {
            display,
            fullscreen: s.facts().fullscreen,
            candidates,
            current: d.strategy.kind(),
            current_tag: d.to_string(),
            auto: s.auto_decision().strategy.kind(),
            override_kind: s.override_kind(),
            refresh: tel.display_hz.or(s.facts().refresh),
            vrr: s.facts().vrr.map(|r| (r.min, r.max)),
            speed_dev: tel.speed_dev,
            jitter_ms: tel.jitter_ms,
            margin: s.margin().0,
            lock: d.strategy.lock_k().is_some(),
            overshoot: s.overshoot(),
            late: tel.late,
            slips: tel.slips,
            presented: tel.presented,
            audio_fill,
            progress: self.progress(now),
            step_progress: match self.assistant.as_ref().map(|a| a.phase) {
                Some(Phase::Running { since }) => ((now - since) / STEP).clamp(0.0, 1.0) as f32,
                _ => 0.0,
            },
            system: SystemInfo::default(),
        }
    }
}

/// Strategy kinds possible here, best first.
fn kinds(s: &DisplaySync) -> Vec<Kind> {
    let mut out: Vec<Kind> = Vec::new();
    for c in s.candidates() {
        let k = c.strategy.kind();
        if !out.contains(&k) {
            out.push(k);
        }
    }
    out
}

fn kind_label(k: Kind) -> &'static str {
    match k {
        Kind::Vrr => "VRR – display follows the C64",
        Kind::Lock => "VSync lock – whole refreshes per frame",
        Kind::ModeSwitch => "mode switch – matching refresh rate",
        Kind::Cadence => "cadence – whole frames, uneven",
        Kind::Blend => "blend – frames mixed by time",
    }
}

use super::ui::{ACCENT, MUTED as DIM, PANEL};

/// The setup panel at the bottom of the window; returns the buttons clicked and
/// the panel's height (points, incl. its distance to the edge).
pub fn panel(ctx: &egui::Context, m: &SetupMode, i: &Info) -> (Vec<SetupKey>, f32) {
    let mut out = Vec::new();
    let r = egui::Area::new(egui::Id::unique("display-setup"))
        .anchor(Align2::CENTER_BOTTOM, egui::vec2(0.0, -8.0))
        .order(egui::Order::Foreground)
        .show(ctx, |ui| {
            egui::Frame::popup(ui.style())
                .fill(PANEL)
                .inner_margin(10.0)
                .show(ui, |ui| {
                    ui.set_max_width(640.0);
                    header(ui, i);
                    ui.separator();
                    match &m.assistant {
                        Some(a) => assistant_ui(ui, a, i, &mut out),
                        None => {
                            strategies_ui(ui, m, i, &mut out);
                            system_ui(ui, &i.system, &mut out);
                        }
                    }
                    if m.pro {
                        ui.separator();
                        pro_ui(ui, m, i);
                    }
                    ui.separator();
                    if m.assistant.is_none() {
                        scenes_ui(ui, m, &mut out);
                    }
                    buttons_ui(ui, m, i, &mut out);
                });
        });
    (out, r.response.rect.height() + 16.0)
}

fn header(ui: &mut egui::Ui, i: &Info) {
    ui.horizontal(|ui| {
        ui.label(RichText::new("Display setup").strong().color(ACCENT));
        ui.label(
            RichText::new(format!(
                "{} · {}",
                i.display,
                if i.fullscreen { "fullscreen" } else { "window" }
            ))
            .color(DIM),
        );
    });
    ui.horizontal_wrapped(|ui| {
        let hz = i
            .refresh
            .map_or("refresh unknown".into(), |h| format!("{h:.3} Hz"));
        let vrr = i
            .vrr
            .map_or("no VRR".into(), |(a, b)| format!("VRR {a:.0}-{b:.0} Hz"));
        ui.label(format!("{hz} · {vrr} · jitter {:.2} ms", i.jitter_ms));
        if let Some(p) = &i.presented {
            ui.label(
                RichText::new(format!(
                    "flips {:.2} Hz, {:.0} % VSync",
                    p.hz,
                    p.vsync * 100.0
                ))
                .color(DIM),
            );
        }
    });
}

fn strategies_ui(ui: &mut egui::Ui, m: &SetupMode, i: &Info, out: &mut Vec<SetupKey>) {
    for (tag, k) in &i.candidates {
        let mut text = format!("{tag:<10} {}", kind_label(*k));
        if *k == i.auto {
            text.push_str("  ← auto");
        }
        if i.override_kind == Some(*k) {
            text.push_str("  · saved override");
        }
        let sel = *k == i.current;
        if ui
            .add(egui::Button::selectable(
                sel,
                RichText::new(text).monospace(),
            ))
            .clicked()
        {
            out.push(SetupKey::Pick(*k));
        }
    }
    ui.label(
        RichText::new(format!(
            "running {} · speed {:+.2} %",
            i.current_tag,
            i.speed_dev * 100.0
        ))
        .color(DIM),
    );
    ui.separator();
    ui.horizontal(|ui| {
        ui.label(format!("Latency margin {:.1} ms", i.margin * 1e3));
        if ui.small_button("−").clicked() {
            out.push(SetupKey::MarginDown);
        }
        if ui.small_button("+").clicked() {
            out.push(SetupKey::MarginUp);
        }
        let note = match m.tuning {
            Tuning::Measuring => "measuring…".to_string(),
            Tuning::Tuned(o) if o.p99 >= 0.0 => format!(
                "tuned: 99 % of frames finish ≤ {:.2} ms after their deadline",
                o.p99 * 1e3
            ),
            Tuning::Tuned(o) => format!(
                "tuned: 99 % of frames finish ≥ {:.2} ms before their deadline",
                -o.p99 * 1e3
            ),
            Tuning::Manual => "set by hand".to_string(),
            Tuning::NotApplicable if i.lock => "too few frames".to_string(),
            Tuning::NotApplicable => "only used by VSync lock".to_string(),
        };
        ui.label(RichText::new(note).color(DIM));
    });
    if m.tuning == Tuning::Measuring {
        ui.add(egui::ProgressBar::new(i.progress).desired_height(6.0));
    }
}

/// Proposed system changes and the permanent ones badline made (M13 S4).
fn system_ui(ui: &mut egui::Ui, sys: &SystemInfo, out: &mut Vec<SetupKey>) {
    if sys.proposals.is_empty() && sys.changes.is_empty() {
        return;
    }
    ui.separator();
    for (n, p) in sys.proposals.iter().enumerate() {
        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new(&p.text).color(ACCENT));
            for &sc in &p.scopes {
                if ui.small_button(sc.label()).clicked() {
                    out.push(SetupKey::Accept(n as u8, sc));
                }
            }
            if ui.small_button("No").clicked() {
                out.push(SetupKey::Decline(n as u8));
            }
        });
    }
    for (id, label) in &sys.changes {
        ui.horizontal(|ui| {
            ui.label(RichText::new(format!("changed permanently: {label}")).color(DIM));
            if ui
                .small_button("Reset")
                .on_hover_text("Put the desktop's setting back")
                .clicked()
            {
                out.push(SetupKey::ResetChange(*id));
            }
        });
    }
}

fn measured(r: &StepResult) -> String {
    r.report.as_ref().map_or("no data".into(), |rep| {
        let lat = rep
            .latency_ms
            .map_or(String::new(), |(mean, _)| format!(", latency {mean:.1} ms"));
        format!(
            "measured {} (onsets rms {:.2} ms{lat})",
            rep.verdict, rep.onset_rms_ms
        )
    })
}

fn assistant_ui(ui: &mut egui::Ui, a: &Assistant, i: &Info, out: &mut Vec<SetupKey>) {
    ui.label(RichText::new("Test assistant").strong());
    match a.phase {
        Phase::Running { .. } => {
            ui.label(format!(
                "Strategy {} of {}: {} – watch the moving sprite and the stripes.",
                a.results.len() + 1,
                a.total,
                i.current_tag
            ));
            ui.add(egui::ProgressBar::new(i.step_progress).desired_height(6.0));
        }
        Phase::Verdict => {
            let r = a.results.last();
            ui.label(format!(
                "How did {} look?",
                r.map_or("it".to_string(), |r| r.tag.clone())
            ));
            ui.horizontal_wrapped(|ui| {
                for (key, v, label) in [
                    ("1", Seen::Smooth, "smooth"),
                    ("2", Seen::Judders, "judders"),
                    ("3", Seen::Tearing, "tearing"),
                    ("4", Seen::Flickers, "flickers"),
                    ("S", Seen::Skipped, "skip"),
                ] {
                    if ui.button(format!("{key} {label}")).clicked() {
                        out.push(SetupKey::Seen(v));
                    }
                }
            });
            if let Some(r) = r {
                ui.label(RichText::new(measured(r)).color(DIM));
            }
        }
        Phase::Done => {
            if a.saved {
                ui.label(
                    RichText::new(format!(
                        "Saved – {} is used on this display. Export the report (E) now if you \
                         like; Enter or Esc leaves the setup.",
                        a.results[a.pick].tag
                    ))
                    .color(ACCENT),
                );
            } else {
                ui.label(
                    "Ranking – Enter keeps the selected strategy; judder/tearing ones are left \
                     out here.",
                );
            }
            for (n, r) in a.results.iter().enumerate() {
                let text = format!(
                    "{:<10} you: {:<9} {}",
                    r.tag,
                    r.seen.map_or("–", |v| v.name()),
                    measured(r)
                );
                if ui
                    .add(egui::Button::selectable(
                        n == a.pick,
                        RichText::new(text).monospace(),
                    ))
                    .clicked()
                {
                    out.push(SetupKey::Pick(r.kind));
                }
            }
        }
    }
}

/// A small line graph of `data` (newest right) with its last value and range.
fn graph(ui: &mut egui::Ui, label: &str, data: &std::collections::VecDeque<f32>, unit: &str) {
    let (rect, _) =
        ui.allocate_exact_size(egui::vec2(ui.available_width(), 44.0), egui::Sense::hover());
    let p = ui.painter_at(rect);
    p.rect_filled(rect, 2.0, egui::Color32::from_black_alpha(90));
    let Some(&last) = data.back() else {
        return;
    };
    let (mut lo, mut hi) = data
        .iter()
        .fold((f32::MAX, f32::MIN), |(a, b), &v| (a.min(v), b.max(v)));
    let span = (hi - lo).max(1e-3);
    lo -= span * 0.1;
    hi += span * 0.1;
    let n = data.len();
    let w = rect.width();
    let pts: Vec<egui::Pos2> = data
        .iter()
        .enumerate()
        .map(|(k, &v)| {
            let x = rect.right() - (n - 1 - k) as f32 / (HISTORY - 1) as f32 * w;
            let y = rect.bottom() - (v - lo) / (hi - lo) * rect.height();
            egui::pos2(x, y)
        })
        .collect();
    p.add(egui::Shape::line(pts, egui::Stroke::new(1.0, ACCENT)));
    p.text(
        rect.left_top() + egui::vec2(4.0, 2.0),
        Align2::LEFT_TOP,
        format!(
            "{label} {last:.2} {unit}  ({:.2} – {:.2})",
            lo + span * 0.1,
            hi - span * 0.1
        ),
        egui::FontId::proportional(11.0),
        DIM,
    );
}

fn pro_ui(ui: &mut egui::Ui, m: &SetupMode, i: &Info) {
    graph(ui, "display interval", &m.history.interval, "ms");
    graph(ui, "audio fill", &m.history.fill, "samples");
    graph(ui, "speed", &m.history.speed, "%");
    ui.label(
        RichText::new(format!(
            "late {} · slips {} · audio fill {} · overshoot {}",
            i.late,
            i.slips,
            i.audio_fill,
            i.overshoot.map_or("–".into(), |o| format!(
                "p50 {:.2} p99 {:.2} max {:.2} ms ({} frames)",
                o.p50 * 1e3,
                o.p99 * 1e3,
                o.max * 1e3,
                o.frames
            ))
        ))
        .monospace()
        .color(DIM),
    );
}

fn scenes_ui(ui: &mut egui::Ui, m: &SetupMode, out: &mut Vec<SetupKey>) {
    ui.horizontal_wrapped(|ui| {
        for (n, label) in [(1u8, "Motion"), (2, "Brightness"), (3, "Sound")] {
            if ui
                .add(egui::Button::selectable(
                    m.scene == n,
                    format!("{n} {label}"),
                ))
                .clicked()
            {
                out.push(SetupKey::Scene(n));
            }
        }
        ui.label(RichText::new(format!("sprite {} px/frame (↑↓)", m.sprite_speed)).color(DIM));
    });
}

fn buttons_ui(ui: &mut egui::Ui, m: &SetupMode, i: &Info, out: &mut Vec<SetupKey>) {
    ui.horizontal_wrapped(|ui| {
        let done = m.assistant.as_ref().is_some_and(|a| a.phase == Phase::Done);
        let saved = m.assistant.as_ref().is_some_and(|a| a.saved);
        let confirm = if saved {
            "Leave setup (Enter)"
        } else {
            "Confirm (Enter)"
        };
        if (m.assistant.is_none() || done) && ui.button(confirm).clicked() {
            out.push(SetupKey::Confirm);
        }
        if saved {
            // Esc leaves too; nothing to stop any more.
        } else if m.assistant.is_some() {
            if ui.button("Stop assistant (Esc)").clicked() {
                out.push(SetupKey::Cancel);
            }
        } else {
            if ui.button("Cancel (Esc)").clicked() {
                out.push(SetupKey::Cancel);
            }
            let fs = if i.fullscreen {
                "Back to window (F)"
            } else {
                "Also check fullscreen (F)"
            };
            if ui.button(fs).clicked() {
                out.push(SetupKey::Fullscreen);
            }
            if ui
                .button("Reset profile (R)")
                .on_hover_text("Forget the override, margin and failed strategies here")
                .clicked()
            {
                out.push(SetupKey::ResetProfile);
            }
            if ui
                .button("Test assistant (A)")
                .on_hover_text("Every possible strategy for 10 s, you judge each one")
                .clicked()
            {
                out.push(SetupKey::Assistant);
            }
        }
        if ui
            .button("Export report (E)")
            .on_hover_text("ZIP with measurements, verdicts and logs – no personal data")
            .clicked()
        {
            out.push(SetupKey::Export);
        }
        if m.report.is_some() && ui.button("Open folder (O)").clicked() {
            out.push(SetupKey::OpenFolder);
        }
    });
    let help = match m.assistant.as_ref().map(|a| (a.phase, a.saved)) {
        Some((Phase::Done, true)) => "E export report · Enter/Esc leave · Tab/←→ pick again",
        Some((p, _)) => match p {
            Phase::Running { .. } => "watch · ↑↓ sprite speed · P details",
            Phase::Verdict => "1 smooth · 2 judders · 3 tearing · 4 flickers · S skip",
            Phase::Done => "Tab/←→ pick · Enter keep · Esc back",
        },
        None => "Tab/←→ strategy · 1-3 scene · ↑↓ sprite speed · +/− margin · P details",
    };
    ui.label(RichText::new(help).small().color(DIM));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::timing::host::{Display, Output, VrrSetting};
    use crate::timing::{Prefs, Target};

    fn sync(hz: f64) -> DisplaySync {
        let mut s = DisplaySync::new(Target::PAL, Prefs::default(), 0.0);
        let d = Display {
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
        };
        s.set_environment(d, false, None, false, 0.0);
        s
    }

    #[test]
    fn status_rows_are_screen_codes() {
        let p = status_pokes(&["Lock2 99.98 HZ".into(), String::new()]);
        assert_eq!(p.len(), 80);
        assert_eq!(p[0], (0x0798, 12));
        assert_eq!(p[4], (0x079c, b'2'));
        assert_eq!(p[40], (0x07c0, b' '));
        assert_eq!(screen_code('@'), 0);
        assert_eq!(screen_code('%'), b'%');
    }

    #[test]
    fn ab_cycles_through_possible_strategies_and_cancel_restores() {
        let mut s = sync(99.982);
        let mut m = SetupMode::new(&mut s, 0.0);
        let mut log = PresentLog::memory();
        assert_eq!(s.decision().to_string(), "lock2");
        assert_eq!(
            m.apply(SetupKey::Next, &mut s, &mut log, 1.0),
            Outcome::None
        );
        assert_eq!(s.decision().to_string(), "blend");
        m.apply(SetupKey::Next, &mut s, &mut log, 2.0);
        assert_eq!(s.decision().to_string(), "lock2");
        m.apply(SetupKey::Prev, &mut s, &mut log, 3.0);
        assert_eq!(s.decision().to_string(), "blend");
        m.apply(SetupKey::MarginUp, &mut s, &mut log, 3.5);
        assert_eq!(m.tuning, Tuning::Manual);
        assert_eq!(
            m.apply(SetupKey::Cancel, &mut s, &mut log, 4.0),
            Outcome::Leave
        );
        assert_eq!(s.decision().to_string(), "lock2");
        assert_eq!(s.margin().0, crate::timing::pacer::DEFAULT_MARGIN);
        assert!(s.take_learned().is_none(), "cancel saves nothing");
    }

    #[test]
    fn measurement_tunes_the_lock_margin_and_writes_status_rows() {
        let mut s = sync(99.982);
        let mut m = SetupMode::new(&mut s, 0.0);
        let mut log = PresentLog::memory();
        assert!(
            m.update(&mut s, &mut log, 0, 0.1).is_some(),
            "first status rows"
        );
        assert!(m.update(&mut s, &mut log, 0, 0.2).is_none(), "unchanged");
        // 12 s of frames, each finished 1 ms after its deadline.
        let period = 1.0 / 99.982;
        let mut n = 0u64;
        let mut t = 0.0;
        while t < 12.0 {
            while s.due_at(n, 1.0) + 0.001 <= t {
                let due = s.due_at(n, 1.0);
                s.completed(n, due + 0.001);
                n += 1;
            }
            s.on_acquire(t);
            t += period;
        }
        m.update(&mut s, &mut log, 0, 12.0);
        let Tuning::Tuned(o) = m.tuning else {
            panic!("{:?}", m.tuning)
        };
        assert!((o.p99 - 0.001).abs() < 1e-6, "{o:?}");
        assert!((s.margin().0 - 0.0045).abs() < 1e-6, "{:?}", s.margin());
        assert_eq!(
            m.apply(SetupKey::Confirm, &mut s, &mut log, 12.5),
            Outcome::Leave
        );
        let (_, l, _) = s.take_learned().unwrap();
        assert_eq!(l.force, None, "the automatic choice is no override");
        assert!((l.margin.unwrap() - 0.0045).abs() < 1e-6);
    }

    /// Presents at `hz` from `from` to `to` showing frame `i / k` whole.
    fn presents(log: &mut PresentLog, tag: &str, hz: f64, k: u64, from: f64, to: f64) {
        let mut i = (from * hz).ceil() as u64;
        while (i as f64) / hz < to {
            let t = i as f64 / hz;
            let f = i / k;
            log.push(
                Record {
                    seq: i,
                    acquire: t,
                    flip: crate::timing::presentlog::Flip::Unknown,
                    strategy: tag.into(),
                    frames: Some((f, f, 1.0)),
                    done: Some(t - 0.005),
                    speed: 1.0,
                    light: crate::timing::bfi::Light::FULL,
                },
                t,
            );
            i += 1;
        }
    }

    #[test]
    fn assistant_runs_every_strategy_ranks_and_excludes() {
        let mut s = sync(99.982);
        let mut m = SetupMode::new(&mut s, 0.0);
        let mut log = PresentLog::memory();
        assert_eq!(
            m.apply(SetupKey::Assistant, &mut s, &mut log, 0.0),
            Outcome::Pokes(vec![(SCENE, 1)])
        );
        assert_eq!(s.decision().to_string(), "lock2");
        // Verdict keys do nothing while the step runs.
        m.apply(SetupKey::Scene(1), &mut s, &mut log, 1.0);
        presents(&mut log, "lock2", 99.982, 2, 0.0, 10.0);
        m.update(&mut s, &mut log, 0, 10.1);
        let a = m.assistant.as_ref().unwrap();
        assert_eq!(a.phase, Phase::Verdict);
        let rep = a.results[0].report.as_ref().unwrap();
        assert_eq!(rep.frames, 400, "{rep:?}");
        // 2 = judders (digit keys are verdicts now), then blend runs.
        m.apply(SetupKey::Scene(2), &mut s, &mut log, 10.2);
        assert_eq!(s.decision().to_string(), "blend");
        presents(&mut log, "blend", 99.982, 2, 10.2, 20.2);
        m.update(&mut s, &mut log, 0, 20.3);
        m.apply(SetupKey::Seen(Seen::Smooth), &mut s, &mut log, 20.4);
        let a = m.assistant.as_ref().unwrap();
        assert_eq!(a.phase, Phase::Done);
        assert_eq!(a.results[0].seen, Some(Seen::Judders));
        assert_eq!(a.pick, 1, "the smooth one is preselected");
        assert_eq!(s.decision().to_string(), "blend");
        // Confirm saves but stays for the report; Export works, Enter leaves.
        assert_eq!(
            m.apply(SetupKey::Confirm, &mut s, &mut log, 21.0),
            Outcome::None
        );
        assert!(m.assistant.as_ref().unwrap().saved);
        assert_eq!(
            m.apply(SetupKey::Export, &mut s, &mut log, 21.2),
            Outcome::Export
        );
        assert_eq!(
            m.apply(SetupKey::Confirm, &mut s, &mut log, 21.5),
            Outcome::Leave
        );
        let (_, l, _) = s.take_learned().unwrap();
        assert_eq!(l.excluded, vec![Kind::Lock]);
        assert_eq!(
            l.force, None,
            "blend is the automatic choice once lock is out"
        );
        assert_eq!(s.decision().to_string(), "blend");
        // Reset brings the lock back.
        s.reset_profile(22.0);
        assert_eq!(s.decision().to_string(), "lock2");
    }

    #[test]
    fn esc_after_saving_leaves_without_undoing() {
        let mut s = sync(99.982);
        let mut m = SetupMode::new(&mut s, 0.0);
        let mut log = PresentLog::memory();
        m.apply(SetupKey::Assistant, &mut s, &mut log, 0.0);
        presents(&mut log, "lock2", 99.982, 2, 0.0, 10.0);
        m.update(&mut s, &mut log, 0, 10.1);
        m.apply(SetupKey::Seen(Seen::Smooth), &mut s, &mut log, 10.2);
        presents(&mut log, "blend", 99.982, 2, 10.2, 20.2);
        m.update(&mut s, &mut log, 0, 20.3);
        m.apply(SetupKey::Seen(Seen::Smooth), &mut s, &mut log, 20.4);
        // Pick blend, save, then Esc: leaves and keeps blend.
        m.apply(SetupKey::Next, &mut s, &mut log, 20.5);
        m.apply(SetupKey::Confirm, &mut s, &mut log, 21.0);
        assert_eq!(
            m.apply(SetupKey::Cancel, &mut s, &mut log, 21.5),
            Outcome::Leave
        );
        let (_, l, _) = s.take_learned().unwrap();
        assert_eq!(l.force, Some(Kind::Blend));
        assert_eq!(s.decision().to_string(), "blend");
    }

    #[test]
    fn stopping_the_assistant_goes_back_to_the_setup() {
        let mut s = sync(99.982);
        let mut m = SetupMode::new(&mut s, 0.0);
        let mut log = PresentLog::memory();
        m.apply(SetupKey::Assistant, &mut s, &mut log, 0.0);
        m.apply(SetupKey::Next, &mut s, &mut log, 1.0);
        assert_eq!(s.decision().to_string(), "lock2", "no A/B while it runs");
        assert_eq!(
            m.apply(SetupKey::Cancel, &mut s, &mut log, 2.0),
            Outcome::None
        );
        assert!(m.assistant.is_none());
        assert!(!log.active(), "capture ended");
        assert!(s.take_learned().is_none());
    }

    #[test]
    fn script_parses_system_keys() {
        assert_eq!(
            parse_script("1:accept-0-session,2:decline-1,3:resetchange-7,4:accept-0-bogus"),
            vec![
                (1.0, SetupKey::Accept(0, Scope::Session)),
                (2.0, SetupKey::Decline(1)),
                (3.0, SetupKey::ResetChange(7)),
            ]
        );
    }

    #[test]
    fn script_parses_and_sorts() {
        let s = parse_script("6:scene2, 3:next,x:pro,4:bogus,9.5:confirm");
        assert_eq!(
            s,
            [
                (3.0, SetupKey::Next),
                (6.0, SetupKey::Scene(2)),
                (9.5, SetupKey::Confirm)
            ]
        );
    }

    #[test]
    fn keys_map_to_actions() {
        assert_eq!(key_action(KeyCode::Tab, true), Some(SetupKey::Prev));
        assert_eq!(key_action(KeyCode::Digit3, false), Some(SetupKey::Scene(3)));
        assert_eq!(key_action(KeyCode::KeyQ, false), None);
    }
}
