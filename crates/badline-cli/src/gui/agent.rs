//! AI agent in the GUI (#109, M46 S4): settings, the emulation thread's side
//! ([`Host`]: recording the player's session, coach process and turns, who has
//! control, takeover and hand back) and the side panel beside the picture (what the
//! coach thinks and does, the rules, a chat line).

use std::collections::VecDeque;
use std::sync::Arc;
use std::time::Instant;

use crate::agent::Session;
use crate::coach::{Backend, Coach, Endpoint, Event, Planner};
use crate::gui::theme as th;
use badline_core::c64::C64;
use badline_core::c64::debug::Cond;
use serde::{Deserialize, Serialize};

/// Panel width in points.
pub const WIDTH: f32 = 400.0;

/// Lines the panel keeps.
const LOG_LINES: usize = 300;

/// `[agent]` in the config.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AgentConfig {
    /// "claude" (Claude Code) or "command" (any CLI agent, per turn).
    pub backend: String,
    /// Claude model alias or id ("" = Claude Code's default).
    pub model: String,
    /// Command line of the "command" backend.
    pub command: String,
    /// Practice threads (0 = automatic: half the cores, at most 4).
    pub cores: u32,
    /// Hand control back to the rules after this many seconds without input (0 = only
    /// by hotkey).
    pub idle_back: u32,
    /// Least seconds between two coach turns.
    pub interval: u32,
}

impl Default for AgentConfig {
    fn default() -> Self {
        AgentConfig {
            backend: "claude".into(),
            model: String::new(),
            command: String::new(),
            cores: 0,
            idle_back: 0,
            interval: 30,
        }
    }
}

impl AgentConfig {
    pub fn backend(&self) -> Backend {
        if self.backend == "command" && !self.command.trim().is_empty() {
            Backend::Command(self.command.clone())
        } else {
            Backend::Claude {
                program: "claude".into(),
                model: (!self.model.is_empty()).then(|| self.model.clone()),
            }
        }
    }

    pub fn cores(&self) -> usize {
        match self.cores {
            0 => crate::agent::default_cores(),
            n => n as usize,
        }
    }
}

/// What a panel line is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// The coach's own words.
    Thought,
    /// A tool call.
    Tool,
    /// The player's chat line.
    Chat,
    /// badline's notes (control changes, turns).
    Info,
    Error,
}

impl Kind {
    /// Tag in the log file.
    fn tag(self) -> &'static str {
        match self {
            Kind::Thought => "coach",
            Kind::Tool => "tool",
            Kind::Chat => "chat",
            Kind::Info => "info",
            Kind::Error => "error",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Line {
    pub kind: Kind,
    pub text: String,
}

/// The agent as the panel shows it (part of the emulation thread's status).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct AgentStatus {
    pub on: bool,
    /// The rules are playing (else the player).
    pub control: bool,
    /// Coach state in a few words ("thinking", "waiting for play" …).
    pub coach: String,
    /// Game name and whether the agent remembers it.
    pub game: Option<(String, bool)>,
    /// Rules with fire counts.
    /// Rule text, times fired, holding output this frame.
    pub rules: Vec<(String, u64, bool)>,
    /// The player's way for `follow` rules: steps, where the follower is.
    pub path: Option<(usize, usize)>,
    pub recorded: f64,
    pub turns: u32,
    pub cost: f64,
    pub log: Arc<Vec<Line>>,
    pub log_gen: u64,
}

/// Panel and hotkey requests to the emulation thread.
#[derive(Clone, Debug)]
pub enum AgentCmd {
    /// Start: record the session, start the coach on this endpoint.
    Start(AgentConfig, Endpoint),
    Stop,
    Chat(String),
    /// Give control to the rules.
    HandBack,
    /// Take control back (like any input).
    TakeOver,
    /// Settings changed (interval, idle hand back, cores).
    Config(AgentConfig),
}

/// The emulation thread's agent state; the [`Session`] itself lives in the
/// embedded MCP state, where the coach's tool calls reach it.
pub struct Host {
    pub cfg: AgentConfig,
    pub on: bool,
    /// The rules are playing.
    pub control: bool,
    /// The recording must restart once the machine is settled (autostart, reset …).
    pub restart: Option<String>,
    coach: Option<Coach>,
    endpoint: Option<Endpoint>,
    planner: Planner,
    log: VecDeque<Line>,
    log_gen: u64,
    log_snap: Arc<Vec<Line>>,
    snap_gen: u64,
    cost: f64,
    t0: Instant,
    last_input: Instant,
    error: Option<String>,
    /// Score watch while the rules play: (expression text, parsed, value, cycle it
    /// last changed, reported).
    stall: Option<(String, Cond, i64, u64, bool)>,
    /// Hit rate since the last turn: fire rule starts at the turn, score rises since.
    aim: (u64, u32),
    /// Lost lives and finished games, told to the coach (independent of control).
    game: GameWatch,
    /// The panel log is also appended here (`<data>/agent/coach.log`); `None` in tests.
    log_file: Option<std::path::PathBuf>,
}

/// The remembered score and lives expressions, watched per chunk: a fall of lives is
/// a lost life, a score that drops below half its peak a new game.
#[derive(Default)]
struct GameWatch {
    /// (expression text, parsed, last value)
    lives: Option<(String, Cond, i64)>,
    /// (expression text, parsed, last value, peak of this game: only values reached
    /// by a rise while alive count – boot garbage in the score bytes is no game)
    score: Option<(String, Cond, i64, i64)>,
}

fn fires(r: &badline_core::c64::agent::Rule) -> bool {
    r.joy
        .is_some_and(|(_, b)| b & badline_core::c64::input::JOY_FIRE != 0)
}

/// How often rules with fire started so far.
fn fire_starts(s: &Session) -> u64 {
    s.reflexes
        .rules()
        .rules
        .iter()
        .zip(s.reflexes.state())
        .filter(|(r, _)| fires(r))
        .map(|(_, st)| st.fired)
        .sum()
}

/// Emulated seconds without a score change (rules playing) before the panel and the
/// coach hear about it.
const STALL_SECS: u64 = 20;

impl Default for Host {
    fn default() -> Self {
        Host {
            cfg: AgentConfig::default(),
            on: false,
            control: false,
            restart: None,
            coach: None,
            endpoint: None,
            planner: Planner::default(),
            log: VecDeque::new(),
            log_gen: 0,
            log_snap: Arc::new(Vec::new()),
            snap_gen: 0,
            cost: 0.0,
            t0: Instant::now(),
            last_input: Instant::now(),
            error: None,
            stall: None,
            aim: (0, 0),
            game: GameWatch::default(),
            log_file: None,
        }
    }
}

impl Host {
    pub fn line(&mut self, kind: Kind, text: impl Into<String>) {
        let text = text.into();
        if let Some(p) = &self.log_file {
            crate::coach::log_append(p, kind.tag(), &text);
        }
        if self.log.len() >= LOG_LINES {
            self.log.pop_front();
        }
        self.log.push_back(Line { kind, text });
        self.log_gen += 1;
    }

    fn now(&self) -> f64 {
        self.t0.elapsed().as_secs_f64()
    }

    fn set_config(&mut self, cfg: AgentConfig, s: &mut Session) {
        self.planner.interval = cfg.interval.max(5) as f64;
        s.cores = cfg.cores();
        self.cfg = cfg;
    }

    /// Start recording and the coach. `ready` = the machine is settled (no autostart
    /// running), else the recording starts when it is.
    pub fn start(&mut self, cfg: AgentConfig, ep: Endpoint, s: &mut Session, m: &C64, ready: bool) {
        self.set_config(cfg, s);
        self.on = true;
        self.control = false;
        let interval = self.planner.interval;
        self.planner = Planner::default();
        self.planner.interval = interval;
        s.host_records = true;
        self.game = GameWatch::default();
        self.log_file = Some(crate::coach::memory_dir().join("coach.log"));
        if let Some(p) = &self.log_file {
            let name = s.game.as_ref().map_or("unknown game", |g| g.name.as_str());
            crate::coach::log_append(p, "start", &format!("agent on: {name}"));
        }
        if ready {
            s.start_recording(m);
        } else {
            self.restart = Some("start".into());
        }
        self.line(
            Kind::Info,
            "agent on – play as usual; it watches and learns. Hand over with the hotkey.",
        );
        self.endpoint = Some(ep);
        self.start_coach();
    }

    fn start_coach(&mut self) {
        let Some(ep) = &self.endpoint else { return };
        let backend = self.cfg.backend();
        match Coach::start(backend.clone(), ep, &crate::coach::memory_dir()) {
            Ok(c) => {
                self.line(Kind::Info, format!("coach: {}", backend.name()));
                self.coach = Some(c);
                self.error = None;
            }
            Err(e) => {
                self.line(Kind::Error, format!("coach not started: {e}"));
                self.error = Some(e);
            }
        }
    }

    pub fn stop(&mut self, s: &mut Session, m: &C64) {
        if let Some(mut c) = self.coach.take() {
            c.stop();
        }
        if self.control {
            s.set_control(m, false);
        }
        self.on = false;
        self.control = false;
        self.restart = None;
        s.rec = None;
        s.host_records = false;
        self.line(Kind::Info, "agent off");
    }

    pub fn chat(&mut self, text: &str) {
        let t = text.trim();
        if t.is_empty() {
            return;
        }
        self.line(Kind::Chat, t);
        if self.coach.as_ref().is_none_or(|c| !c.alive()) && self.on {
            // The coach died: a chat line starts it again.
            self.start_coach();
        }
        self.planner.chat(t);
    }

    pub fn config(&mut self, cfg: AgentConfig, s: &mut Session) {
        let restart = cfg.backend() != self.cfg.backend();
        self.set_config(cfg, s);
        if restart && self.on {
            if let Some(mut c) = self.coach.take() {
                c.stop();
            }
            self.start_coach();
        }
    }

    /// The player pressed something: they take over (at once).
    pub fn player_input(&mut self, s: &mut Session, m: &C64) {
        self.last_input = Instant::now();
        if self.control {
            self.control = false;
            s.set_control(m, false);
            self.planner.note("the player took over");
            self.line(Kind::Info, "you have control");
        }
    }

    /// Give control to the rules.
    pub fn hand_back(&mut self, s: &mut Session, m: &C64) -> Result<(), String> {
        if !self.on {
            return Err("the agent is off – start it in its panel first".into());
        }
        if !self.control {
            self.control = true;
            s.set_control(m, true);
            self.line(
                Kind::Info,
                if s.reflexes.rules().rules.is_empty() {
                    "the agent has control – no rules yet, the coach is asked"
                } else {
                    "the agent has control – any input takes it back"
                },
            );
        }
        Ok(())
    }

    /// Coach events, idle hand back, the next turn. Call once per chunk.
    pub fn pump(&mut self, s: &mut Session, m: &C64) {
        if !self.on {
            return;
        }
        let events = self.coach.as_mut().map(Coach::poll).unwrap_or_default();
        for e in events {
            match e {
                Event::Started(model) => {
                    if !model.is_empty() {
                        self.line(Kind::Info, format!("model {model}"));
                    }
                }
                Event::Thought(t) => self.line(Kind::Thought, t),
                Event::Tool(n, a) => self.line(Kind::Tool, format!("{n} {a}")),
                Event::ToolError(t) => self.line(Kind::Error, t),
                Event::TurnDone { ok: _, secs, cost } => {
                    self.cost += cost.unwrap_or(0.0);
                    self.planner.turn_done(self.now());
                    self.line(
                        Kind::Info,
                        format!(
                            "turn {} done in {secs:.0} s{}",
                            self.planner.turns(),
                            cost.map(|c| format!(" (${c:.3})")).unwrap_or_default()
                        ),
                    );
                }
                Event::Error(t) => self.line(Kind::Error, t),
                Event::Exited(t) => {
                    if !t.is_empty() {
                        self.line(Kind::Error, t.clone());
                        self.error = Some(t);
                    }
                }
            }
        }
        if self.coach.as_ref().is_some_and(|c| !c.alive()) {
            self.coach = None;
        }
        // Idle hand back.
        if self.cfg.idle_back > 0
            && !self.control
            && s.rec.is_some()
            && !s.reflexes.rules().rules.is_empty()
            && self.last_input.elapsed().as_secs() >= self.cfg.idle_back as u64
        {
            let _ = self.hand_back(s, m);
            self.planner
                .note("handed back after the player stopped playing");
        }
        self.watch_score(s, m);
        self.watch_game(s, m);
        if let Some(c) = &mut self.coach
            && !c.busy()
            && s.rec.is_some()
        {
            let mut f = crate::coach::facts(s, m, self.control);
            let fired = fire_starts(s);
            if fired < self.aim.0 {
                self.aim.0 = 0; // new rules
            }
            f.aim = Some((fired - self.aim.0, self.aim.1));
            f.score = self.game.score.as_ref().map(|g| g.2);
            let now = self.t0.elapsed().as_secs_f64();
            if let Some(msg) = self.planner.next(now, &f) {
                match c.send(&msg) {
                    Ok(()) => {
                        self.aim = (fired, 0);
                        if let Some(p) = &self.log_file {
                            crate::coach::log_append(p, "message", &msg);
                        }
                        self.line(Kind::Info, format!("turn {}", self.planner.turns()))
                    }
                    Err(e) => self.line(Kind::Error, e),
                }
            }
        }
    }

    /// While the rules play: a score that stands still for [`STALL_SECS`] (the game
    /// may refuse to shoot, wait for something, or hang) goes to the panel and the
    /// coach once.
    fn watch_score(&mut self, s: &Session, m: &C64) {
        let expr = s.game.as_ref().map(|g| g.memory.score.trim()).unwrap_or("");
        if !self.control || expr.is_empty() {
            self.stall = None;
            return;
        }
        let now = m.cpu.cycles;
        if self.stall.as_ref().is_none_or(|st| st.0 != expr) {
            self.stall = Cond::parse(expr)
                .ok()
                .map(|c| (expr.to_string(), c.clone(), c.value(m), now, false));
            return;
        }
        let st = self.stall.as_mut().expect("set");
        let v = st.1.value(m);
        if v > st.2 {
            self.aim.1 += 1;
        }
        if v != st.2 {
            (st.2, st.3, st.4) = (v, now, false);
            return;
        }
        if !st.4 && now - st.3 >= STALL_SECS * m.clock_hz() as u64 {
            st.4 = true;
            let fire = s.reflexes.rules().rules.iter().any(fires);
            let text = format!(
                "the score has not changed for {STALL_SECS} s while the rules play{} – the game may refuse input here, wait for something or hang",
                if fire { " and fire" } else { "" }
            );
            self.line(Kind::Info, text.clone());
            self.planner.note(&format!(
                "{text}; find out with `watch` (read of the joystick port $DC00 or $DC01, then the code that uses it, write of the score)"
            ));
        }
    }

    /// Lost lives (fall of the remembered lives expression) and finished games (the
    /// remembered score drops below half its peak) go to the panel and the coach, so
    /// its next turn knows what happened since the last one.
    fn watch_game(&mut self, s: &Session, m: &C64) {
        let mem = s.game.as_ref().map(|g| &g.memory);
        let lives = mem.map(|g| g.lives.trim()).unwrap_or("");
        let score = mem.map(|g| g.score.trim()).unwrap_or("");
        let at = |m: &C64| {
            s.rec.as_ref().map_or(String::new(), |r| {
                let secs =
                    m.cpu.cycles.saturating_sub(r.start_cycle()) as f64 / m.clock_hz() as f64;
                format!(" at {secs:.0} s of the recording")
            })
        };
        let who = if self.control {
            "your rules"
        } else {
            "the player"
        };
        let score_now = self.game.score.as_ref().map(|g| g.2);
        let mut notes = Vec::new();
        if lives.is_empty() {
            self.game.lives = None;
        } else if self.game.lives.as_ref().is_none_or(|g| g.0 != lives) {
            self.game.lives = Cond::parse(lives)
                .ok()
                .map(|c| (lives.to_string(), c.clone(), c.value(m)));
        } else {
            let g = self.game.lives.as_mut().expect("set");
            let v = g.1.value(m);
            if v < g.2 {
                notes.push(format!(
                    "lost a life ({} → {v}) while {who} played{}{} – `deaths` shows it",
                    g.2,
                    score_now
                        .map(|s| format!(", score {s}"))
                        .unwrap_or_default(),
                    at(m)
                ));
            }
            g.2 = v;
        }
        if score.is_empty() {
            self.game.score = None;
        } else if self.game.score.as_ref().is_none_or(|g| g.0 != score) {
            self.game.score = Cond::parse(score).ok().map(|c| {
                let v = c.value(m);
                (score.to_string(), c, v, 0)
            });
        } else {
            let alive = self.game.lives.as_ref().is_none_or(|l| l.2 > 0);
            let g = self.game.score.as_mut().expect("set");
            let v = g.1.value(m);
            if g.3 > 0 && v * 2 < g.3 {
                notes.push(format!(
                    "game over: that game peaked at {} (score expression); a new game runs now{}",
                    g.3,
                    at(m)
                ));
                g.3 = 0;
            }
            if v > g.2 && alive {
                g.3 = g.3.max(v);
            }
            g.2 = v;
        }
        for n in notes {
            self.line(Kind::Info, n.clone());
            self.planner.note(&n);
        }
    }

    pub fn status(&mut self, s: &Session, m: &C64) -> Option<AgentStatus> {
        if !self.on && self.log.is_empty() {
            return None;
        }
        if self.snap_gen != self.log_gen {
            self.log_snap = Arc::new(self.log.iter().cloned().collect());
            self.snap_gen = self.log_gen;
        }
        let coach = match (&self.coach, &self.error) {
            _ if !self.on => "off".to_string(),
            (Some(c), _) if c.busy() => "thinking".into(),
            (Some(_), _) if self.planner.turns() == 0 => "watching your play".into(),
            (Some(_), _) => "waiting for new play".into(),
            (None, Some(_)) => "not running (see the log)".into(),
            (None, None) => "not running".into(),
        };
        let active = s.reflexes.active();
        let rules = s
            .reflexes
            .rules()
            .rules
            .iter()
            .zip(s.reflexes.state())
            .enumerate()
            .map(|(i, (r, st))| (r.to_string(), st.fired, self.control && active.contains(&i)))
            .collect();
        let recorded = s.rec.as_ref().map_or(0.0, |r| {
            m.cpu.cycles.saturating_sub(r.start_cycle()) as f64 / m.clock_hz() as f64
        });
        Some(AgentStatus {
            on: self.on,
            control: self.control,
            coach,
            game: s
                .game
                .as_ref()
                .map(|g| (g.name.clone(), !g.memory.is_empty())),
            rules,
            path: s
                .path()
                .map(|p| (p.len(), s.reflexes.follow_cursor().min(p.len()))),
            recorded,
            turns: self.planner.turns(),
            cost: self.cost,
            log: Arc::clone(&self.log_snap),
            log_gen: self.log_gen,
        })
    }
}

/// What the panel asks for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PanelAction {
    Start,
    Stop,
    Chat(String),
    HandBack,
    TakeOver,
    Close,
}

/// The side panel (UI thread).
#[derive(Default)]
pub struct Panel {
    pub open: bool,
    chat: String,
    /// The chat line asked for keyboard focus (opening with the hotkey).
    pub focus_chat: bool,
    /// How the rules are listed: names (default), in full, hidden.
    rules_view: RulesView,
}

/// How the panel lists the rules (click the RULES heading to switch).
#[derive(Clone, Copy, Default, PartialEq)]
enum RulesView {
    /// Names and fire counts, flowing (long rule sets take a few lines).
    #[default]
    Names,
    Full,
    Hidden,
}

/// A rule's name (`name: …`), else its start.
fn rule_name(text: &str) -> String {
    match text.split_once(':') {
        Some((n, _)) if !n.is_empty() && n.len() <= 24 && !n.contains(['[', ' ']) => n.to_string(),
        _ => text.chars().take(16).collect::<String>() + "…",
    }
}

fn mono(t: &str) -> egui::RichText {
    egui::RichText::new(t).family(egui::FontFamily::Monospace)
}

impl Panel {
    /// Draw the panel in `rect`. `keys` = the hand-back hotkey's name for hints.
    pub fn show(
        &mut self,
        ctx: &egui::Context,
        rect: egui::Rect,
        st: Option<&AgentStatus>,
        keys: &str,
    ) -> Vec<PanelAction> {
        let mut acts = Vec::new();
        egui::Area::new(egui::Id::unique("agent-panel"))
            .fixed_pos(rect.min)
            .constrain(false)
            .order(egui::Order::Middle)
            .show(ctx, |ui| {
                ui.set_min_size(rect.size());
                ui.set_max_size(rect.size());
                ui.set_clip_rect(rect);
                ui.painter().rect_filled(rect, 0.0, th::screen());
                ui.painter().line_segment(
                    [rect.left_top(), rect.left_bottom()],
                    egui::Stroke::new(2.0, th::border()),
                );
                egui::Frame::new()
                    .inner_margin(egui::Margin::same(8))
                    .show(ui, |ui| {
                        ui.visuals_mut().override_text_color = Some(th::text());
                        self.body(ui, st, keys, &mut acts);
                    });
            });
        acts
    }

    fn body(
        &mut self,
        ui: &mut egui::Ui,
        st: Option<&AgentStatus>,
        keys: &str,
        acts: &mut Vec<PanelAction>,
    ) {
        let on = st.is_some_and(|s| s.on);
        ui.horizontal(|ui| {
            ui.label(mono("AI AGENT").strong().color(th::section()));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.button(mono("×")).clicked() {
                    acts.push(PanelAction::Close);
                }
                if on {
                    if ui.button(mono("Stop")).clicked() {
                        acts.push(PanelAction::Stop);
                    }
                } else if ui.button(mono("Start")).clicked() {
                    acts.push(PanelAction::Start);
                }
            });
        });
        ui.separator();
        match st.filter(|s| s.on) {
            None => {
                ui.label(mono(
                    "Off. Start: badline records your play, a coach (Claude Code with your \
                     own login, or the command set on the INPUT page) studies it and writes \
                     rules that play every frame. Then hand over and watch it play on – \
                     any input takes control back.",
                ));
            }
            Some(s) => {
                let who = if s.control { "AGENT plays" } else { "YOU play" };
                ui.horizontal(|ui| {
                    ui.label(mono(who).strong().color(if s.control {
                        th::section()
                    } else {
                        th::text()
                    }));
                    if s.control {
                        if ui.button(mono("Take over")).clicked() {
                            acts.push(PanelAction::TakeOver);
                        }
                    } else if ui.button(mono(&format!("Hand over ({keys})"))).clicked() {
                        acts.push(PanelAction::HandBack);
                    }
                });
                let game = match &s.game {
                    Some((n, true)) => format!("{n} (remembered)"),
                    Some((n, false)) => format!("{n} (new)"),
                    None => "unknown program (no memory)".into(),
                };
                ui.label(mono(&game));
                ui.label(mono(&format!(
                    "coach: {} · {} turn(s){} · {:.0} s recorded",
                    s.coach,
                    s.turns,
                    if s.cost > 0.0 {
                        format!(" · ≈${:.2} API value", s.cost)
                    } else {
                        String::new()
                    },
                    s.recorded
                )));
                ui.separator();
                let (mark, next) = match self.rules_view {
                    RulesView::Names => ("names – click: in full", RulesView::Full),
                    RulesView::Full => ("in full – click: hide", RulesView::Hidden),
                    RulesView::Hidden => ("hidden – click: names", RulesView::Names),
                };
                let head = mono(&format!("RULES ({})  {mark}", s.rules.len()))
                    .strong()
                    .color(th::section());
                if ui
                    .add(egui::Label::new(head).sense(egui::Sense::click()))
                    .on_hover_cursor(egui::CursorIcon::PointingHand)
                    .clicked()
                {
                    self.rules_view = next;
                }
                if s.rules.is_empty() {
                    ui.label(mono("none yet"));
                }
                match self.rules_view {
                    // Rules holding the output right now are bright, the rest dim.
                    RulesView::Full => {
                        for (r, fired, on) in &s.rules {
                            let t = mono(&format!("{r}  ·{fired}")).small();
                            ui.label(if *on { t.color(th::section()) } else { t });
                        }
                    }
                    RulesView::Names if !s.rules.is_empty() => {
                        ui.horizontal_wrapped(|ui| {
                            ui.spacing_mut().item_spacing.x = 10.0;
                            for (r, fired, on) in &s.rules {
                                let t = mono(&format!("{} ·{fired}", rule_name(r))).small();
                                ui.label(if *on {
                                    t.color(th::section()).strong()
                                } else {
                                    t.color(th::label())
                                });
                            }
                        });
                    }
                    _ => {}
                }
                if let Some((n, at)) = s.path {
                    ui.label(
                        mono(&format!(
                            "your way: {n} steps ({:.0} s), at step {at}",
                            n as f64 / 50.0
                        ))
                        .small()
                        .color(th::label()),
                    );
                }
            }
        }
        ui.separator();
        // Chat line at the bottom, the log fills the rest.
        let chat_h = 28.0;
        let avail = ui.available_height() - chat_h - 8.0;
        egui::ScrollArea::vertical()
            .max_height(avail.max(40.0))
            .auto_shrink([false, false])
            .stick_to_bottom(true)
            .show(ui, |ui| {
                if let Some(s) = st {
                    for l in s.log.iter() {
                        let (prefix, color) = match l.kind {
                            Kind::Thought => ("", th::text()),
                            Kind::Tool => ("→ ", th::label()),
                            Kind::Chat => ("> ", th::section()),
                            Kind::Info => ("· ", th::label()),
                            Kind::Error => ("! ", th::warn()),
                        };
                        ui.label(mono(&format!("{prefix}{}", l.text)).color(color));
                    }
                }
            });
        ui.horizontal(|ui| {
            let r = ui.add(
                egui::TextEdit::singleline(&mut self.chat)
                    .hint_text("tell the agent … (Enter)")
                    .desired_width(ui.available_width())
                    .font(egui::TextStyle::Monospace),
            );
            if self.focus_chat {
                r.request_focus();
                self.focus_chat = false;
            }
            if r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                let t = std::mem::take(&mut self.chat);
                if !t.trim().is_empty() {
                    acts.push(PanelAction::Chat(t));
                }
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rule_names_for_the_compact_list() {
        assert_eq!(rule_name("a0R: [$48]>$20 => joy2 right"), "a0R");
        assert_eq!(rule_name("[$48] > 2 => joy2 fire"), "[$48] > 2 => joy…");
        assert_eq!(rule_name("x"), "x…");
    }
    use badline_core::c64::Roms;
    use badline_core::state::Blank;

    #[test]
    fn takeover_and_hand_back_are_recorded() {
        let mut m = C64::new(Roms::blank());
        let mut s = Session::default();
        let mut h = Host::default();
        h.cfg.backend = "command".into();
        h.cfg.command = "cat >/dev/null".into();
        let dir = std::env::temp_dir().join(format!("badline-gui-agent-{}", std::process::id()));
        // No coach endpoint needed for control bookkeeping.
        h.on = true;
        s.host_records = true;
        s.start_recording(&m);
        assert!(h.hand_back(&mut s, &m).is_ok());
        assert!(h.control);
        m.run_cycles(1000);
        h.player_input(&mut s, &m);
        assert!(!h.control);
        let rec = s.rec.as_ref().unwrap();
        assert_eq!(rec.agent_cycles(m.cpu.cycles), 1000);
        h.stop(&mut s, &m);
        assert!(s.rec.is_none() && !s.host_records);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_standing_score_is_reported_once() {
        use badline_core::machine::Machine;
        let mut m = C64::new(Roms::blank());
        let mut s = Session::default();
        s.game = Some(crate::agent::Game {
            fingerprint: "x".into(),
            name: "x".into(),
            path: std::env::temp_dir().join("badline-stall-test.json"),
            memory: crate::agent::Memory {
                score: "[$02]".into(),
                ..Default::default()
            },
        });
        let mut h = Host {
            on: true,
            control: true,
            ..Host::default()
        };
        let sec = m.clock_hz() as u64;
        let infos = |h: &Host| {
            h.log
                .iter()
                .filter(|l| l.text.contains("score has not changed"))
                .count()
        };
        h.watch_score(&s, &m);
        m.run_cycles(15 * sec);
        m.poke(0x02, 1); // progress: the clock starts again
        h.watch_score(&s, &m);
        m.run_cycles(15 * sec);
        h.watch_score(&s, &m);
        assert_eq!(infos(&h), 0);
        m.run_cycles(6 * sec);
        h.watch_score(&s, &m);
        h.watch_score(&s, &m);
        assert_eq!(infos(&h), 1);
        // The player has control: no watch.
        h.control = false;
        h.watch_score(&s, &m);
        assert!(h.stall.is_none());
    }

    #[test]
    fn lost_lives_and_game_over_reach_the_coach() {
        let mut m = C64::new(Roms::blank());
        let mut s = Session::default();
        s.game = Some(crate::agent::Game {
            fingerprint: "x".into(),
            name: "x".into(),
            path: std::env::temp_dir().join("badline-game-watch-test.json"),
            memory: crate::agent::Memory {
                score: "[$02] * 100".into(),
                lives: "[$03]".into(),
                ..Default::default()
            },
        });
        let mut h = Host {
            on: true,
            control: true,
            ..Host::default()
        };
        let infos = |h: &Host, what: &str| h.log.iter().filter(|l| l.text.contains(what)).count();
        // Boot garbage: a high score that only falls is no game.
        m.bus.ram[2] = 200;
        m.bus.ram[3] = 0;
        h.watch_game(&s, &m);
        m.bus.ram[2] = 0;
        h.watch_game(&s, &m);
        assert_eq!(infos(&h, "game over"), 0);
        m.bus.ram[2] = 10;
        m.bus.ram[3] = 3;
        h.watch_game(&s, &m);
        m.bus.ram[2] = 40;
        h.watch_game(&s, &m);
        m.bus.ram[3] = 2;
        h.watch_game(&s, &m);
        assert_eq!(
            infos(
                &h,
                "lost a life (3 → 2) while your rules played, score 4000"
            ),
            1
        );
        h.watch_game(&s, &m);
        assert_eq!(infos(&h, "lost a life"), 1, "once per fall");
        // New game: score back to 0, lives back up – a game over, no lost life.
        m.bus.ram[2] = 0;
        m.bus.ram[3] = 3;
        h.watch_game(&s, &m);
        assert_eq!(infos(&h, "game over: that game peaked at 4000"), 1);
        assert_eq!(infos(&h, "lost a life"), 1);
        m.bus.ram[2] = 1;
        h.watch_game(&s, &m);
        assert_eq!(infos(&h, "game over"), 1);
    }

    #[test]
    fn config_picks_the_backend() {
        let mut c = AgentConfig::default();
        assert_eq!(c.backend(), Backend::claude());
        c.model = "sonnet".into();
        assert!(matches!(
            c.backend(),
            Backend::Claude { model: Some(_), .. }
        ));
        c.backend = "command".into();
        assert!(
            matches!(c.backend(), Backend::Claude { .. }),
            "empty command"
        );
        c.command = "my-agent".into();
        assert_eq!(c.backend(), Backend::Command("my-agent".into()));
    }
}
