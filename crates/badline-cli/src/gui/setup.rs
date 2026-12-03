//! Display setup (M13 S3a): the user's machine is parked, the own test program
//! (`assets/displaytest`) runs in the real emulation, and the user compares the
//! strategies possible on this display (A/B), checks fullscreen, tunes the latency
//! margin and confirms the result for this environment. See SPEC "Decisions (M13 S3
//! setup screen)".

use egui::{Align2, RichText};
use egui_winit::winit::keyboard::KeyCode;

use super::sync::{DisplaySync, Overshoot, tuned_margin};
use crate::timing::Kind;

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
                _ => return None,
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
    /// Leave the setup (the sync was already told whether to keep anything).
    Leave,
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

    /// Run a key/button action.
    pub fn apply(&mut self, k: SetupKey, s: &mut DisplaySync, now: f64) -> Outcome {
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
    pub fn update(&mut self, s: &mut DisplaySync, now: f64) -> Option<Vec<(u16, u8)>> {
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
        let second = if self.tuning == Tuning::Measuring {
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
                    ui.set_max_width(620.0);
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
                        let hz = i.refresh.map_or("refresh unknown".into(), |h| {
                            format!("{h:.3} Hz")
                        });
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
                    ui.separator();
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
                            .add(egui::Button::selectable(sel, RichText::new(text).monospace()))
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
                    if m.pro {
                        ui.separator();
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
                    ui.separator();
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
                        ui.label(
                            RichText::new(format!("sprite {} px/frame (↑↓)", m.sprite_speed))
                                .color(DIM),
                        );
                    });
                    ui.horizontal_wrapped(|ui| {
                        if ui.button("Confirm (Enter)").clicked() {
                            out.push(SetupKey::Confirm);
                        }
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
                    });
                    ui.label(
                        RichText::new(
                            "Tab/←→ strategy · 1-3 scene · ↑↓ sprite speed · +/− margin · P details",
                        )
                        .small()
                        .color(DIM),
                    );
                });
        });
    (out, r.response.rect.height() + 16.0)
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
        assert_eq!(s.decision().to_string(), "lock2");
        assert_eq!(m.apply(SetupKey::Next, &mut s, 1.0), Outcome::None);
        assert_eq!(s.decision().to_string(), "blend");
        m.apply(SetupKey::Next, &mut s, 2.0);
        assert_eq!(s.decision().to_string(), "lock2");
        m.apply(SetupKey::Prev, &mut s, 3.0);
        assert_eq!(s.decision().to_string(), "blend");
        m.apply(SetupKey::MarginUp, &mut s, 3.5);
        assert_eq!(m.tuning, Tuning::Manual);
        assert_eq!(m.apply(SetupKey::Cancel, &mut s, 4.0), Outcome::Leave);
        assert_eq!(s.decision().to_string(), "lock2");
        assert_eq!(s.margin().0, crate::timing::pacer::DEFAULT_MARGIN);
        assert!(s.take_learned().is_none(), "cancel saves nothing");
    }

    #[test]
    fn measurement_tunes_the_lock_margin_and_writes_status_rows() {
        let mut s = sync(99.982);
        let mut m = SetupMode::new(&mut s, 0.0);
        assert!(m.update(&mut s, 0.1).is_some(), "first status rows");
        assert!(m.update(&mut s, 0.2).is_none(), "unchanged");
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
        m.update(&mut s, 12.0);
        let Tuning::Tuned(o) = m.tuning else {
            panic!("{:?}", m.tuning)
        };
        assert!((o.p99 - 0.001).abs() < 1e-6, "{o:?}");
        assert!((s.margin().0 - 0.0045).abs() < 1e-6, "{:?}", s.margin());
        assert_eq!(m.apply(SetupKey::Confirm, &mut s, 12.5), Outcome::Leave);
        let (_, l, _) = s.take_learned().unwrap();
        assert_eq!(l.force, None, "the automatic choice is no override");
        assert!((l.margin.unwrap() - 0.0045).abs() < 1e-6);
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
