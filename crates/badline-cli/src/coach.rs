//! The coach (#109, M46 S3): a CLI agent the user is logged in to (Claude Code
//! headless, or any command) that studies the play session over badline's MCP tools
//! and writes the rules the reflexes play with. badline starts the process with its
//! own private MCP endpoint (bearer token) and asks for a turn now and then; the
//! [`Planner`] decides when (pure), [`Coach`] runs the process and turns its output
//! into [`Event`]s for the side panel. No API keys: the agent uses its own login.

use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{Receiver, Sender, channel};

use badline_core::c64::debug::Cond;
use serde_json::Value;

/// MCP tools the coach may use: studying, rules and looking – nothing that loads,
/// resets or writes the machine behind the player's back.
pub const TOOLS: &[&str] = &[
    "agent",
    "screenshot",
    "screen_text",
    "read_memory",
    "disassemble",
    "get_registers",
    "vic_state",
    "sid_state",
];

/// Which agent program coaches.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Backend {
    /// Claude Code headless (`claude -p`, stream-json in and out, one process for the
    /// whole session). `model` = `--model` (alias or id), `None` = its default.
    Claude {
        program: String,
        model: Option<String>,
    },
    /// Any other CLI agent: the command line runs once per turn through the shell,
    /// gets the turn's message on stdin and prints its thoughts on stdout. It finds
    /// the endpoint in `BADLINE_MCP_URL` / `BADLINE_MCP_TOKEN`, a Claude-style MCP
    /// config file in `BADLINE_MCP_CONFIG` and the system prompt file in
    /// `BADLINE_SYSTEM_PROMPT` (also as `{mcp_url}`, `{mcp_token}`, `{mcp_config}`,
    /// `{system_prompt}` in the command line).
    Command(String),
}

impl Backend {
    pub fn claude() -> Backend {
        Backend::Claude {
            program: "claude".into(),
            model: None,
        }
    }

    pub fn name(&self) -> String {
        match self {
            Backend::Claude { model: Some(m), .. } => format!("Claude Code ({m})"),
            Backend::Claude { .. } => "Claude Code".into(),
            Backend::Command(c) => {
                let prog = c.split_whitespace().next().unwrap_or("command");
                prog.rsplit(['/', '\\']).next().unwrap_or(prog).into()
            }
        }
    }
}

/// The private MCP endpoint the coach talks to.
#[derive(Clone, Debug)]
pub struct Endpoint {
    /// `http://127.0.0.1:<port>/mcp`
    pub url: String,
    pub token: String,
}

/// What the coach process did (for the side panel and the planner).
#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    /// The agent is up (model name when it reports one).
    Started(String),
    /// Text the agent wrote (its thinking out loud, plans, answers to the chat).
    Thought(String),
    /// A tool call: short name (without the MCP prefix) and its arguments.
    Tool(String, String),
    /// A tool call failed.
    ToolError(String),
    /// The turn ended (`cost` = this turn's API-equivalent cost in USD as the
    /// agent reports it; on a subscription nothing is billed per turn).
    TurnDone {
        ok: bool,
        secs: f64,
        cost: Option<f64>,
    },
    /// Something went wrong outside a tool (bad output, cannot write to it).
    Error(String),
    /// The process ended; the coach is gone until started again.
    Exited(String),
}

/// System prompt: the coach's job and how to do it in short turns.
pub fn system_prompt() -> String {
    format!(
        "You are the coach of badline's game agent. badline is a C64 emulator; a human plays a game in it and you \
help an automatic player that plays on when the human hands over. You cannot press anything yourself and you are \
far too slow to steer frame by frame: badline runs RULES every frame (reflexes, no latency) and you write and \
revise them.

Tools (MCP server 'badline'): mainly `agent` – action status, motion, counters, timeline, ram, inputs_when (study \
the recorded session: frame numbers count from the recording's start, 50 per second), rules / set_rules, \
path (the player's way), deaths (where and how lives were lost), look (picture of a recorded frame), watch \
(replay recorded frames on a copy under the debugger: which code writes/reads/runs at an address, with \
registers and the instructions before – read the game's own logic; the live `debug` tool is not yours: it \
would stop the game the player watches), search \
(try held moves on copies where the rules fail; the winner goes into the path), practice (try rule variants on \
copies of the game in warp, scored by your expression), memory / remember, play (hands control to your rules: in \
the emulator window the game then runs in real time and the player takes over with any input – check later \
turns' updates instead of waiting). Also screenshot, screen_text, read_memory, disassemble, get_registers, \
vic_state, sid_state to look at the game now. You have no other tools: no files, no shell. badline records the \
session itself (record/record_stop are not yours).

Rules: one per line, `name: <condition> => joy2 left+fire key SPACE hold N rest N` (joy1/joy2 directions \
up down left right fire, keys by name; condition = debugger expression over memory `[$addr]` (the address may be \
an expression: `[$C800 + ([$05F5] - 50) / 8 * 40 + ([$05F4] - 24) / 8 + 2]` reads the screen character two columns \
right of a sprite), `[addr]@n` = that byte n frames ago (1-50; address from numbers and loop variables – \
`[$34] - [$34]@4` is how far it moved in 4 frames), numbers, == != < > <= >= && || ! + - * / >> << & |, \
abs(x) min(a, b) max(a, b), and loops over object tables: any(i, 0, 11, cond) / all(…) / count(…), \
best(i, 0, 11, cond, key) = the i with the smallest key where cond holds (-1 if none), let(t, value, expr) \
names a value – also for `@`: `let(t, best(…), [$34+t] - [$34+t]@4)`). Write ONE rule over a \
table with a loop instead of one rule per slot – e.g. dodge: `any(i, 12, 17, [$48+i] > $A8 && abs([$34+i] - \
[$46]) < 10)`. Earlier rules win an axis; hold/rest in frames. The action `follow` (`walk: [$43D] > 0 => follow`) presses what the player pressed at the current place \
of the path – by place, not by time; rules above it override it (dodges). At a place the player never was it \
plays on in time to the end of that stretch of the path, then leaves the joystick to the rules below it – put \
simple fallback rules there (run right, hop every second); its condition should keep it off title and menu screens.

The goal is always the highest score, not only survival. Staying alive with blind fire or sweeping is a start, \
not the end: once dodging works, add rules that go for points – line up with targets (move toward the nearest \
enemy's X or Y when no danger is close, fire when one is in line), collect what gives points, finish stages \
quickly. Shots take time to arrive: measure your shot's speed (`motion`/`timeline` of its Y), then aim where the \
target will be – its X plus its movement per frame (from `@n`) times the frames your shot needs to reach its Y \
(aim X = `[EX] + ([EX] - [EX]@4) * ([SY] - [EY]) / (4 * S)` with EX/EY the target's X/Y bytes, SY your \
shot's start Y, S its pixels per frame); slow targets (a formation) are the easy points. A template for slots \
0-11 with X at $34+i, Y at $48+i, your X at $46, shots 8 px/frame from Y $F0 (put in your own addresses and \
measured numbers): `aimR: let(t, best(i, 0, 11, [$48+i] > $20 && [$48+i] < $A0, abs([$34+i] - [$46])), t >= 0 && \
[$34+t] + ([$34+t] - [$34+t]@4) * ($F0 - [$48+t]) / 32 > [$46] + 2) => joy2 right` and its mirror aimL (`< [$46] \
- 2 => joy2 left`); keep the dodge rules above them.

Shoot to hit, not into nothing: many games allow only one or two shots on screen, so a miss blocks the next \
chance for as long as it flies. Replace blind fire (`1 => joy2 fire …`) by a fire rule that presses only when a \
target will be in line when the shot gets there, e.g. `aimFire: any(i, 0, 11, [$48+i] > $20 && [$48+i] < $C0 && \
abs([$34+i] + ([$34+i] - [$34+i]@4) * ($F0 - [$48+i]) / 32 - [$46]) < 4) => joy2 fire hold 2 rest 3` (the window \
`< 4` = about half a target's width in the X units of your table). Measure before you trust it: the shot's speed \
and start Y, how X in the table relates to screen pixels, and how wide a hit is (`watch` a write of the score or \
of a target's state to see where your shot was when it hit). `practice` reports fire presses against score \
rises per variant, and each turn tells you the same for live play – raise that rate; it is how you see blind \
fire. Keep a slow blind fire only as the last rule, for targets your tables don't cover. Find where the enemies are (`motion` with agent_too, `watch` on the sprite registers to reach the game's \
object tables) and use them in conditions. Compare variants with `practice` scored by the game's score plus lives \
× a large number, and keep the one that scores more.

How to work:
0. If the player hands you the game without playing (rules in control, nothing recorded by the player), don't \
wait for them: start the game yourself and learn from your own rules' play.
1. First turn on a new game: find the RAM map – `motion` (player position), `counters` (lives falling, score \
rising, a progress/scroll counter rising), `timeline`/`ram` to confirm, `inputs_when` to see what the player did \
in a situation. Write it down with `remember` (notes: addresses and what they mean, how the game works; score: an \
expression for progress, e.g. stage * 65536 + scroll position, plus lives * a large number).
2. A game with a fixed course (platformer, racer, shoot'em-up with scrolling): build the player's way at once \
with `path` (place = stage and scroll position, lives = the lives byte so the frames before a death are dropped, \
during = in the game) and play it with `walk: <in game> => follow` below a few reflex rules for the dangers. That \
beats rules written by hand. A game without a course (single screen): rules that copy what the player did.
3. When the rules lose lives or get stuck: `deaths` shows where; `look` at the frames before one to see why, \
`watch` the lives byte around that frame to find the game's death check (then `disassemble` it: the compare \
values tell you exact danger distances or which enemy table to read – sharper rule conditions); then \
`search` from a recorded frame shortly before that place (2 s before a death, where it stands when stuck; lives \
and score set). Each candidate is checked the way the follow rule will really play it and only then appended to \
the path; if none holds, try a start further back. Repeat for the next place that kills. Don't guess hold lengths yourself and never test untried rules live: `practice` variants (or \
`search`) on copies first, from several starts.
4. Later turns: badline tells you what happened since your last turn (also when the score stood still while \
your rules played – then the game may refuse shots or wait for something: find out with `watch` before \
changing rules). Fix the place where the rules died last; \
keep notes current with `remember append` (one line per finding; `notes` replaces ALL notes – only for a \
condensed full rewrite). Remember a `lives` expression too: badline then reports every lost life and every game \
over in the next update. When nothing went wrong, don't spend the turn on a score report: take one step on the \
open ideas in your notes (measure, then `practice` one variant). Practice compares variants on chaotic games: put \"\" (the current rules) first, pass \
only the changed or new rules with `patch` true (without it a variant is a whole rule set and plays without the \
rest), use `repeats` 3 or more and the same start frames (the result lists them) for every variant you compare, and trust a \
change only when it wins on most starts, not on the mean of one lucky start.

Keep turns short (a few tool calls) – the game is running while you think. Answer the player's chat messages \
in one or two sentences. Never write more than {} bytes of notes.",
        crate::agent::MAX_NOTES
    )
}

/// What the host tells the planner about the game right now.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Facts {
    /// Game name and whether the agent remembers it.
    pub game: Option<(String, bool)>,
    /// The rules are playing (else the human is).
    pub agent_in_control: bool,
    /// Seconds of play recorded so far (0 = not recording).
    pub recorded: f64,
    /// Seconds of that the human played.
    pub human_played: f64,
    /// Rules with their fire counts (`rules` text of the agent tool).
    pub rules: String,
    /// Screen text, when the game shows text (empty otherwise).
    pub screen: Vec<String>,
    /// Since the last turn, while the rules played: fire rule starts and score rises.
    pub aim: Option<(u64, u32)>,
    /// The remembered score expression's value now (host-watched).
    pub score: Option<i64>,
}

/// When to ask the coach for a turn, and what to tell it. Pure; times in seconds of
/// the host's clock.
#[derive(Clone, Debug)]
pub struct Planner {
    /// Least time between the end of a turn and the next one.
    pub interval: f64,
    /// Recorded play needed before the first turn on an unknown game.
    pub first_after: f64,
    turns: u32,
    last_end: Option<f64>,
    /// Recorded seconds at the last turn's start.
    last_recorded: f64,
    last_control: Option<bool>,
    /// Score at the last turn's start.
    last_score: Option<i64>,
    chat: Vec<String>,
    notes: Vec<String>,
}

impl Default for Planner {
    fn default() -> Self {
        Planner {
            interval: 30.0,
            first_after: 20.0,
            turns: 0,
            last_end: None,
            last_recorded: 0.0,
            last_control: None,
            last_score: None,
            chat: Vec::new(),
            notes: Vec::new(),
        }
    }
}

impl Planner {
    /// The player wrote to the agent: goes out with the next turn, which starts soon.
    pub fn chat(&mut self, text: &str) {
        let t = text.trim();
        if !t.is_empty() {
            self.chat.push(t.to_string());
        }
    }

    /// Something the coach should hear about next turn (player took over, game reset …).
    pub fn note(&mut self, text: &str) {
        if self.notes.len() < 16 {
            self.notes.push(text.to_string());
        }
    }

    pub fn turns(&self) -> u32 {
        self.turns
    }

    /// The coach finished a turn at `now`.
    pub fn turn_done(&mut self, now: f64) {
        self.last_end = Some(now);
    }

    /// The message for the next turn if one is due at `now` (the coach is idle).
    pub fn next(&mut self, now: f64, f: &Facts) -> Option<String> {
        let control_changed = self.last_control.is_some_and(|c| c != f.agent_in_control);
        let due = if !self.chat.is_empty() {
            true
        } else if self.turns == 0 {
            let known = f.game.as_ref().is_some_and(|g| g.1);
            known || f.recorded >= self.first_after || f.agent_in_control
        } else {
            let rested = self.last_end.is_none_or(|e| now - e >= self.interval);
            let played = f.recorded - self.last_recorded >= self.interval;
            // Handing over to rules that do nothing yet needs an answer at once.
            let idle_rules = f.agent_in_control && control_changed;
            (rested && (played || control_changed)) || idle_rules
        };
        if !due {
            return None;
        }
        let msg = if self.turns == 0 {
            first_message(f, &self.chat)
        } else {
            update_message(f, &self.chat, &self.notes, control_changed, self.last_score)
        };
        self.last_score = f.score;
        self.turns += 1;
        self.last_recorded = f.recorded;
        self.last_control = Some(f.agent_in_control);
        self.chat.clear();
        self.notes.clear();
        Some(msg)
    }
}

fn who(f: &Facts) -> &'static str {
    if f.agent_in_control {
        "your rules are playing"
    } else {
        "the player is playing"
    }
}

fn first_message(f: &Facts, chat: &[String]) -> String {
    let mut m = String::new();
    match &f.game {
        Some((name, true)) => m.push_str(&format!(
            "Game: {name}. You know it from earlier sessions – `agent memory` has your notes and rules (already active). \
Check they still fit, then improve them.\n"
        )),
        Some((name, false)) => m.push_str(&format!(
            "Game: {name}. First time: find the RAM map, remember it and write rules.\n"
        )),
        None => m.push_str(
            "Game: unknown (no medium identified – memory is off this session). Find the RAM map and write rules.\n",
        ),
    }
    m.push_str(&format!(
        "Recorded so far: {:.0} s ({:.0} s played by the player); {} now.\n",
        f.recorded,
        f.human_played,
        who(f)
    ));
    push_common(&mut m, f, chat);
    m
}

fn update_message(
    f: &Facts,
    chat: &[String],
    notes: &[String],
    control_changed: bool,
    last_score: Option<i64>,
) -> String {
    let mut m = format!(
        "Update: {:.0} s recorded ({:.0} s by the player); {}{}.\n",
        f.recorded,
        f.human_played,
        who(f),
        if control_changed {
            " (just changed)"
        } else {
            ""
        }
    );
    if let Some(sc) = f.score {
        m.push_str(&format!(
            "Score expression now {sc}{}.\n",
            last_score
                .map(|l| format!(" (at your last turn {l})"))
                .unwrap_or_default()
        ));
    }
    for n in notes {
        m.push_str(&format!("- {n}\n"));
    }
    if notes.is_empty() && chat.is_empty() && f.agent_in_control {
        m.push_str(
            "No life lost and nothing else reported since your last turn. Don't only report the \
score: take the next step on an open idea from your notes (measure something, `practice` one variant \
against the current rules on the same starts) – one or two tool calls, then end the turn.\n",
        );
    }
    push_common(&mut m, f, chat);
    m
}

fn push_common(m: &mut String, f: &Facts, chat: &[String]) {
    if f.agent_in_control && f.human_played < 5.0 {
        m.push_str(
            "The player handed you the game without playing – nobody will play for you to learn from. \
Play it yourself now: get past title and menu screens with rules (a key or fire tap, look at the screen), \
then simple exploring rules, and learn the RAM map from your own play (`motion`/`counters` with agent_too).\n",
        );
    }
    m.push_str(f.rules.trim_end());
    m.push('\n');
    if let Some((presses, gains)) = f.aim.filter(|a| a.0 >= 20) {
        m.push_str(&format!(
            "Since your last turn your rules pressed fire {presses}× and the score rose {gains}× ({:.0} %){}.\n",
            100.0 * gains as f64 / presses as f64,
            if gains * 4 < presses as u32 {
                " – most shots go into nothing: fire only when a target will be in line"
            } else {
                ""
            }
        ));
    }
    let lines: Vec<&String> = f.screen.iter().filter(|l| !l.trim().is_empty()).collect();
    if !lines.is_empty() {
        m.push_str("Screen text:\n");
        for l in lines.iter().take(25) {
            m.push_str(&format!("  {}\n", l.trim_end()));
        }
    }
    if !chat.is_empty() {
        m.push_str("The player says:\n");
        for c in chat {
            m.push_str(&format!("  > {c}\n"));
        }
    }
}

/// Facts from the agent session (host clock not involved).
pub fn facts(
    s: &crate::agent::Session,
    m: &badline_core::c64::C64,
    agent_in_control: bool,
) -> Facts {
    let (recorded, human) = match &s.rec {
        Some(rec) => {
            let all = m.cpu.cycles.saturating_sub(rec.start_cycle()) as f64 / m.clock_hz() as f64;
            let agent = rec.agent_cycles(m.cpu.cycles) as f64 / m.clock_hz() as f64;
            (all, (all - agent).max(0.0))
        }
        None => (0.0, 0.0),
    };
    Facts {
        game: s
            .game
            .as_ref()
            .map(|g| (g.name.clone(), !g.memory.is_empty())),
        agent_in_control,
        recorded,
        human_played: human,
        rules: crate::agent::rules_text(&s.reflexes),
        screen: m.screen_text(),
        aim: None,
        score: None,
    }
}

/// Frames the headless test stand plays between two looks at the game.
const WATCH_FRAMES: u64 = 25;

/// The remembered score and lives expressions, watched while the game runs: a fall
/// of lives is a lost life, a score that drops below half its peak a new game. Both
/// become notes for the coach's next turn.
#[derive(Default)]
pub struct GameWatch {
    /// (expression text, parsed, last value)
    lives: Option<(String, Cond, i64)>,
    /// (expression text, parsed, last value, peak of this game: only values reached
    /// by a rise while alive count – boot garbage in the score bytes is no game)
    score: Option<(String, Cond, i64, i64)>,
}

impl GameWatch {
    /// The score expression's last value.
    pub fn score(&self) -> Option<i64> {
        self.score.as_ref().map(|g| g.2)
    }

    /// The lives expression says the player is in the game (true when unknown).
    pub fn alive(&self) -> bool {
        self.lives.as_ref().is_none_or(|l| l.2 > 0)
    }

    /// Look at the machine now (`who` played since the last look); returns what
    /// happened, as notes.
    pub fn update(
        &mut self,
        s: &crate::agent::Session,
        m: &badline_core::c64::C64,
        who: &str,
    ) -> Vec<String> {
        let mem = s.game.as_ref().map(|g| &g.memory);
        let lives = mem.map(|g| g.lives.trim()).unwrap_or("");
        let score = mem.map(|g| g.score.trim()).unwrap_or("");
        let at = |m: &badline_core::c64::C64| {
            s.rec.as_ref().map_or(String::new(), |r| {
                let secs =
                    m.cpu.cycles.saturating_sub(r.start_cycle()) as f64 / m.clock_hz() as f64;
                format!(" at {secs:.0} s of the recording")
            })
        };
        let score_now = self.score();
        let mut notes = Vec::new();
        if lives.is_empty() {
            self.lives = None;
        } else if self.lives.as_ref().is_none_or(|g| g.0 != lives) {
            self.lives = Cond::parse(lives)
                .ok()
                .map(|c| (lives.to_string(), c.clone(), c.value(m)));
        } else {
            let g = self.lives.as_mut().expect("set");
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
            self.score = None;
        } else if self.score.as_ref().is_none_or(|g| g.0 != score) {
            self.score = Cond::parse(score).ok().map(|c| {
                let v = c.value(m);
                (score.to_string(), c, v, 0)
            });
        } else {
            let alive = self.alive();
            let g = self.score.as_mut().expect("set");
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
        notes
    }
}

/// Append one entry to the coach log file (`tag` = coach, tool, info …; multi-line
/// text is indented). The file is rotated to `<name>.1` beyond 2 MB. Errors are
/// ignored: the log is a convenience, the panel shows the same.
pub fn log_append(path: &Path, tag: &str, text: &str) {
    if std::fs::metadata(path).is_ok_and(|m| m.len() > 2 << 20) {
        let _ = std::fs::rename(path, path.with_extension("log.1"));
    }
    if let Some(d) = path.parent() {
        let _ = std::fs::create_dir_all(d);
    }
    let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    else {
        return;
    };
    let ts = chrono::Local::now().format("%Y-%m-%d %H:%M:%S");
    let body = text.trim_end().replace('\n', "\n    ");
    let _ = writeln!(f, "{ts} {tag}: {body}");
}

/// A running coach process.
pub struct Coach {
    pub backend: Backend,
    rx: Receiver<Event>,
    tx: Sender<Event>,
    proc: Proc,
    busy: bool,
    /// `Started` was reported (Claude Code repeats its init every turn).
    started: bool,
    /// Claude Code reports the session's running total: the last one seen, to turn
    /// it into the cost of each turn.
    cost_total: f64,
    /// Files the process reads (MCP config with the token, system prompt).
    files: Files,
}

enum Proc {
    /// Claude Code: one process, a user message per turn on stdin.
    Stream {
        child: Child,
        stdin: ChildStdin,
    },
    /// Per-turn command; the child of the running turn.
    PerTurn(String, Option<Child>),
    Gone,
}

struct Files {
    mcp_config: PathBuf,
    prompt: PathBuf,
    endpoint: Endpoint,
    dir: PathBuf,
}

impl Files {
    fn write(dir: &Path, ep: &Endpoint) -> Result<Files, String> {
        std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        let mcp_config = dir.join("coach-mcp.json");
        let cfg = serde_json::json!({"mcpServers": {"badline": {
            "type": "http",
            "url": ep.url,
            "headers": {"Authorization": format!("Bearer {}", ep.token)},
        }}});
        write_private(
            &mcp_config,
            &serde_json::to_string_pretty(&cfg).expect("json"),
        )?;
        let prompt = dir.join("coach-prompt.txt");
        write_private(&prompt, &system_prompt())?;
        Ok(Files {
            mcp_config,
            prompt,
            endpoint: ep.clone(),
            dir: dir.to_path_buf(),
        })
    }
}

impl Drop for Files {
    fn drop(&mut self) {
        // The token is only good while this badline runs, but don't leave it around.
        let _ = std::fs::remove_file(&self.mcp_config);
    }
}

fn write_private(path: &Path, text: &str) -> Result<(), String> {
    let mut o = std::fs::OpenOptions::new();
    o.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut o, 0o600);
    o.open(path)
        .and_then(|mut f| f.write_all(text.as_bytes()))
        .map_err(|e| format!("{}: {e}", path.display()))
}

/// Look for a bare program name on `PATH`, then where installers put Claude Code
/// (`~/.local/bin`, `~/.claude/local`, npm's global bin): a desktop session's
/// `PATH` often lacks the user's own folders. Paths and unknown names stay as given.
fn find_program(name: &str) -> PathBuf {
    let given = PathBuf::from(name);
    if given.components().count() != 1 {
        return given;
    }
    let exe = if cfg!(windows) {
        vec![format!("{name}.exe"), format!("{name}.cmd")]
    } else {
        vec![name.to_string()]
    };
    let mut dirs: Vec<PathBuf> = std::env::var_os("PATH")
        .map(|p| std::env::split_paths(&p).collect())
        .unwrap_or_default();
    let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"));
    if let Some(h) = home.map(PathBuf::from) {
        dirs.extend([
            h.join(".local/bin"),
            h.join(".claude/local"),
            h.join(".npm-global/bin"),
            h.join("AppData/Roaming/npm"),
        ]);
    }
    if cfg!(target_os = "macos") {
        dirs.extend([
            PathBuf::from("/opt/homebrew/bin"),
            PathBuf::from("/usr/local/bin"),
        ]);
    }
    dirs.iter()
        .flat_map(|d| exe.iter().map(move |e| d.join(e)))
        .find(|p| p.is_file())
        .unwrap_or(given)
}

impl Coach {
    /// Start the coach. `dir` = working folder for the process and its files (the
    /// agent memory folder).
    pub fn start(backend: Backend, ep: &Endpoint, dir: &Path) -> Result<Coach, String> {
        let files = Files::write(dir, ep)?;
        let (tx, rx) = channel();
        let proc = match &backend {
            Backend::Claude { program, model } => {
                let exe = find_program(program);
                let mut c = Command::new(&exe);
                c.args([
                    "-p",
                    "--input-format",
                    "stream-json",
                    "--output-format",
                    "stream-json",
                    "--verbose",
                    "--no-session-persistence",
                    // No user/project settings: no hooks, no CLAUDE.md of whatever
                    // folder badline runs in. Login stays.
                    "--setting-sources",
                    "",
                    "--strict-mcp-config",
                    "--mcp-config",
                ]);
                c.arg(&files.mcp_config);
                c.args(["--tools", ""]);
                let allowed: Vec<String> =
                    TOOLS.iter().map(|t| format!("mcp__badline__{t}")).collect();
                c.arg("--allowedTools").arg(allowed.join(","));
                c.arg("--append-system-prompt").arg(system_prompt());
                if let Some(m) = model {
                    c.args(["--model", m]);
                }
                c.current_dir(&files.dir)
                    .stdin(Stdio::piped())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped());
                let mut child = c.spawn().map_err(|e| match e.kind() {
                    std::io::ErrorKind::NotFound => format!(
                        "cannot find {program}: install Claude Code or set INPUT → AI \
                             AGENT → Agent command"
                    ),
                    _ => format!("cannot start {program}: {e}"),
                })?;
                let stdin = child.stdin.take().expect("piped");
                spawn_readers(&mut child, tx.clone(), true);
                Proc::Stream { child, stdin }
            }
            Backend::Command(cmd) => Proc::PerTurn(cmd.clone(), None),
        };
        Ok(Coach {
            backend,
            rx,
            tx,
            proc,
            busy: false,
            started: false,
            cost_total: 0.0,
            files,
        })
    }

    /// A turn is running.
    pub fn busy(&self) -> bool {
        self.busy
    }

    /// The process is still there.
    pub fn alive(&self) -> bool {
        !matches!(self.proc, Proc::Gone)
    }

    /// Start a turn with `message`.
    pub fn send(&mut self, message: &str) -> Result<(), String> {
        if self.busy {
            return Err("the coach is still busy with the last turn".into());
        }
        match &mut self.proc {
            Proc::Stream { stdin, .. } => {
                let line = serde_json::json!({"type": "user",
                    "message": {"role": "user", "content": message}});
                writeln!(stdin, "{line}")
                    .and_then(|_| stdin.flush())
                    .map_err(|e| format!("coach input: {e}"))?;
            }
            Proc::PerTurn(cmd, child) => {
                let f = &self.files;
                let line = cmd
                    .replace("{mcp_url}", &f.endpoint.url)
                    .replace("{mcp_token}", &f.endpoint.token)
                    .replace("{mcp_config}", &f.mcp_config.to_string_lossy())
                    .replace("{system_prompt}", &f.prompt.to_string_lossy());
                let mut c = shell(&line);
                c.current_dir(&f.dir)
                    .env("BADLINE_MCP_URL", &f.endpoint.url)
                    .env("BADLINE_MCP_TOKEN", &f.endpoint.token)
                    .env("BADLINE_MCP_CONFIG", &f.mcp_config)
                    .env("BADLINE_SYSTEM_PROMPT", &f.prompt)
                    .stdin(Stdio::piped())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped());
                let mut ch = c.spawn().map_err(|e| format!("cannot start coach: {e}"))?;
                let mut stdin = ch.stdin.take().expect("piped");
                // A big message must not block us while the child is not reading.
                let msg = message.to_string();
                std::thread::spawn(move || {
                    let _ = stdin.write_all(msg.as_bytes());
                });
                spawn_readers(&mut ch, self.tx.clone(), false);
                *child = Some(ch);
            }
            Proc::Gone => return Err("the coach is not running".into()),
        }
        self.busy = true;
        Ok(())
    }

    /// Events since the last call (never blocks).
    pub fn poll(&mut self) -> Vec<Event> {
        let mut out = Vec::new();
        while let Ok(mut e) = self.rx.try_recv() {
            if let (Event::TurnDone { cost: Some(c), .. }, Proc::Stream { .. }) =
                (&mut e, &self.proc)
            {
                let total = *c;
                *c = (total - self.cost_total).max(0.0);
                self.cost_total = total;
            }
            match &e {
                Event::Started(_) if self.started => continue,
                Event::Started(_) => self.started = true,
                Event::TurnDone { .. } => self.busy = false,
                Event::Exited(_) => {
                    if let Proc::PerTurn(_, child) = &mut self.proc {
                        // A per-turn command ending is the end of its turn.
                        if let Some(mut c) = child.take() {
                            let _ = c.wait();
                        }
                        self.busy = false;
                        continue;
                    }
                    self.busy = false;
                    self.started = false;
                    self.cost_total = 0.0;
                    self.proc = Proc::Gone;
                }
                _ => {}
            }
            out.push(e);
        }
        out
    }

    /// End the process (also on drop).
    pub fn stop(&mut self) {
        match std::mem::replace(&mut self.proc, Proc::Gone) {
            Proc::Stream { mut child, stdin } => {
                drop(stdin);
                let _ = child.kill();
                let _ = child.wait();
            }
            Proc::PerTurn(_, Some(mut c)) => {
                let _ = c.kill();
                let _ = c.wait();
            }
            _ => {}
        }
        self.busy = false;
    }
}

impl Drop for Coach {
    fn drop(&mut self) {
        self.stop();
    }
}

fn shell(line: &str) -> Command {
    #[cfg(windows)]
    {
        let mut c = Command::new("cmd");
        c.args(["/C", line]);
        c
    }
    #[cfg(not(windows))]
    {
        let mut c = Command::new("sh");
        c.args(["-c", line]);
        c
    }
}

/// Reader threads for stdout (events) and stderr (last lines go into `Exited`).
/// `stream` = Claude stream-json; otherwise every line is a thought and the end of
/// the output ends the turn.
fn spawn_readers(child: &mut Child, tx: Sender<Event>, stream: bool) {
    let out = child.stdout.take().expect("piped");
    let mut err = child.stderr.take().expect("piped");
    let (etx, erx) = channel::<String>();
    std::thread::spawn(move || {
        let mut s = String::new();
        let _ = err.read_to_string(&mut s);
        let tail: Vec<&str> = s.lines().rev().take(5).collect();
        let tail: Vec<&str> = tail.into_iter().rev().collect();
        let _ = etx.send(tail.join("\n"));
    });
    std::thread::spawn(move || {
        let t0 = std::time::Instant::now();
        let mut text = String::new();
        for line in BufReader::new(out).lines() {
            let Ok(line) = line else { break };
            if stream {
                for e in parse_stream_line(&line) {
                    if tx.send(e).is_err() {
                        return;
                    }
                }
            } else {
                text.push_str(&line);
                text.push('\n');
            }
        }
        if !stream {
            let t = text.trim();
            if !t.is_empty() {
                let _ = tx.send(Event::Thought(t.to_string()));
            }
        }
        let tail = erx.recv().unwrap_or_default();
        if !stream {
            let _ = tx.send(Event::TurnDone {
                ok: tail.is_empty(),
                secs: t0.elapsed().as_secs_f64(),
                cost: None,
            });
            if !tail.is_empty() {
                let _ = tx.send(Event::Error(tail));
            }
            let _ = tx.send(Event::Exited(String::new()));
        } else {
            let _ = tx.send(Event::Exited(if tail.is_empty() {
                "the coach process ended".into()
            } else {
                format!("the coach process ended: {tail}")
            }));
        }
    });
}

fn short(s: &str, n: usize) -> String {
    let s = s.trim();
    if s.chars().count() <= n {
        s.to_string()
    } else {
        let t: String = s.chars().take(n).collect();
        format!("{t}…")
    }
}

/// One line of Claude Code's stream-json output → events.
pub fn parse_stream_line(line: &str) -> Vec<Event> {
    let line = line.trim();
    if line.is_empty() {
        return Vec::new();
    }
    let Ok(v) = serde_json::from_str::<Value>(line) else {
        return vec![Event::Error(short(line, 300))];
    };
    let content = || {
        v.pointer("/message/content")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default()
    };
    match v.get("type").and_then(Value::as_str) {
        Some("system") if v.get("subtype").and_then(Value::as_str) == Some("init") => {
            vec![Event::Started(
                v.get("model")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
            )]
        }
        Some("assistant") => content()
            .iter()
            .filter_map(|b| match b.get("type").and_then(Value::as_str) {
                Some("text") => {
                    let t = b.get("text").and_then(Value::as_str).unwrap_or("").trim();
                    (!t.is_empty()).then(|| Event::Thought(t.to_string()))
                }
                Some("tool_use") => {
                    let name = b.get("name").and_then(Value::as_str).unwrap_or("?");
                    let name = name.strip_prefix("mcp__badline__").unwrap_or(name);
                    let input = b.get("input").map(Value::to_string).unwrap_or_default();
                    Some(Event::Tool(name.to_string(), short(&input, 300)))
                }
                _ => None,
            })
            .collect(),
        Some("user") => content()
            .iter()
            .filter(|b| {
                b.get("type").and_then(Value::as_str) == Some("tool_result")
                    && b.get("is_error").and_then(Value::as_bool) == Some(true)
            })
            .map(|b| {
                let t = match b.get("content") {
                    Some(Value::String(s)) => s.clone(),
                    Some(Value::Array(a)) => a
                        .iter()
                        .filter_map(|x| x.get("text").and_then(Value::as_str))
                        .collect::<Vec<_>>()
                        .join(" "),
                    _ => String::new(),
                };
                Event::ToolError(short(&t, 300))
            })
            .collect(),
        Some("result") => {
            let ok = !v.get("is_error").and_then(Value::as_bool).unwrap_or(false)
                && v.get("subtype")
                    .and_then(Value::as_str)
                    .unwrap_or("success")
                    == "success";
            let mut out = Vec::new();
            if !ok {
                let why = v
                    .get("result")
                    .and_then(Value::as_str)
                    .or_else(|| v.get("subtype").and_then(Value::as_str))
                    .unwrap_or("turn failed");
                out.push(Event::Error(short(why, 300)));
            }
            out.push(Event::TurnDone {
                ok,
                secs: v.get("duration_ms").and_then(Value::as_f64).unwrap_or(0.0) / 1000.0,
                cost: v.get("total_cost_usd").and_then(Value::as_f64),
            });
            out
        }
        _ => Vec::new(),
    }
}

/// Folder of the agent's memory files (one per game) and the coach's working folder.
pub fn memory_dir() -> PathBuf {
    crate::util::data_dir().join("agent")
}

/// Options of the headless coach run (`badline coach`).
pub struct HeadlessOptions {
    pub file: PathBuf,
    pub roms: PathBuf,
    pub backend: Backend,
    pub turns: u32,
    /// Game seconds the rules play between turns.
    pub interval: f64,
    pub memory_dir: PathBuf,
    /// Write a screenshot here at the end.
    pub screenshot: Option<PathBuf>,
}

/// Headless coach run: the game starts, the coach gets a turn, the rules play
/// `interval` seconds in warp, the next turn … – a test stand for the backend and
/// the prompts without the GUI (there is no player here, the coach learns from the
/// rules' own play). Prints the coach's events.
pub fn headless(o: HeadlessOptions) -> Result<(), String> {
    use std::sync::{Arc, Mutex};
    let c64 = Box::new(badline_core::c64::C64::new(crate::roms::load(&o.roms)?));
    let mut state = crate::mcp::State::with_c64(c64, o.roms.clone());
    let path = o.file.to_string_lossy().into_owned();
    println!(
        "{}",
        state
            .tool("load_file", &serde_json::json!({"path": path, "run": true}))?
            .trim_end()
    );
    let data = std::fs::read(&o.file).map_err(|e| format!("{path}: {e}"))?;
    let name = o
        .file
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let medium = crate::medium::identify(&name, &data, None);
    let game = crate::agent::Game::load(&o.memory_dir, &medium.fingerprint, &medium.name);
    println!(
        "game: {} ({}), memory {}",
        game.name,
        game.fingerprint,
        if game.memory.is_empty() {
            "empty"
        } else {
            "kept"
        }
    );
    state.agent.set_game(Some(game));
    {
        // Let the program come up before the rules take over.
        state.tool("run", &serde_json::json!({"max_cycles": 5 * 985_248}))?;
        state.tool("agent", &serde_json::json!({"action":"record"}))?;
        state.agent.host_records = true;
    }
    let state = Arc::new(Mutex::new(state));
    let token = crate::mcp::new_token();
    let st = Arc::clone(&state);
    let addr = crate::mcp::serve_with("127.0.0.1:0", Some(token.clone()), move |body| {
        st.lock().expect("state").handle_http(body)
    })?;
    let ep = Endpoint {
        url: format!("http://{addr}/mcp"),
        token,
    };
    let mut coach = Coach::start(o.backend.clone(), &ep, &o.memory_dir)?;
    println!("coach: {} on {}", o.backend.name(), ep.url);
    let mut planner = Planner {
        interval: o.interval,
        first_after: 0.0,
        ..Planner::default()
    };
    let t0 = std::time::Instant::now();
    let mut cost = 0.0;
    let mut watch = GameWatch::default();
    while planner.turns() < o.turns || coach.busy() {
        for e in coach.poll() {
            print_event(&e);
            match e {
                Event::TurnDone { cost: c, .. } => {
                    cost += c.unwrap_or(0.0);
                    planner.turn_done(t0.elapsed().as_secs_f64());
                    // The game plays on with the rules until the next turn, in short
                    // pieces so lost lives and game overs are seen (as in the GUI).
                    let frames = (o.interval * 50.125).ceil() as u64 + 1;
                    let mut s = state.lock().expect("state");
                    let s = &mut *s;
                    for k in (0..frames).step_by(WATCH_FRAMES as usize) {
                        let n = WATCH_FRAMES.min(frames - k);
                        s.tool("agent", &serde_json::json!({"action":"play","frames":n}))?;
                        let m = s.c64_mut().ok_or("no C64")?.clone();
                        for note in watch.update(&s.agent, &m, "your rules") {
                            println!("· {note}");
                            planner.note(&note);
                        }
                    }
                }
                Event::Exited(why) if !coach.alive() => return Err(why),
                _ => {}
            }
        }
        if !coach.busy() && planner.turns() < o.turns {
            let msg = {
                let mut s = state.lock().expect("state");
                let s = &mut *s;
                let m = s.c64_mut().ok_or("no C64")?.clone();
                let mut f = facts(&s.agent, &m, true);
                watch.update(&s.agent, &m, "your rules");
                f.score = watch.score();
                planner.next(t0.elapsed().as_secs_f64(), &f)
            };
            if let Some(msg) = msg {
                println!("── turn {} ──\n{}", planner.turns(), msg.trim_end());
                coach.send(&msg)?;
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    coach.stop();
    let mut s = state.lock().expect("state");
    println!(
        "{}",
        s.tool("agent", &serde_json::json!({"action":"memory"}))?
            .trim_end()
    );
    if let Some(p) = &o.screenshot {
        let m = s.c64_mut().ok_or("no C64")?;
        let t = m.bus.vic.timing();
        let crop = crate::screenshot::Crop::for_timing("visible", t)?;
        let png = crate::screenshot::png_of(&m.bus.vic.last_frame, t, crop, 2)?;
        std::fs::write(p, png).map_err(|e| format!("{}: {e}", p.display()))?;
        println!("screenshot: {}", p.display());
    }
    println!(
        "{} turn(s) in {:.0} s{}",
        planner.turns(),
        t0.elapsed().as_secs_f64(),
        if cost > 0.0 {
            format!(", ${cost:.3}")
        } else {
            String::new()
        }
    );
    Ok(())
}

fn print_event(e: &Event) {
    match e {
        Event::Started(m) => println!(
            "[coach up{}]",
            if m.is_empty() {
                String::new()
            } else {
                format!(": {m}")
            }
        ),
        Event::Thought(t) => println!("» {t}"),
        Event::Tool(n, a) => println!("  → {n} {a}"),
        Event::ToolError(t) => println!("  ✗ {t}"),
        Event::TurnDone { ok, secs, cost } => println!(
            "[turn {} in {secs:.1} s{}]",
            if *ok { "done" } else { "failed" },
            cost.map(|c| format!(", ${c:.3}")).unwrap_or_default()
        ),
        Event::Error(t) => println!("[error] {t}"),
        Event::Exited(t) => println!("[{t}]"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rule_examples_in_the_prompt_parse() {
        let p = system_prompt();
        for start in ["`aimR: ", "`aimFire: ", "`any(i, 12, 17"] {
            let i = p.find(start).expect(start) + 1;
            let end = i + p[i..].find('`').unwrap();
            let text = &p[i..end];
            if text.starts_with("aim") {
                let set = badline_core::c64::agent::RuleSet::parse(text).unwrap();
                assert_eq!(set.rules[0].when.past_reads().len(), 12, "{text}");
            } else {
                badline_core::c64::debug::Cond::parse(text).unwrap();
            }
        }
    }

    #[test]
    fn parses_claude_stream() {
        let e = parse_stream_line(r#"{"type":"system","subtype":"init","model":"claude-x"}"#);
        assert_eq!(e, vec![Event::Started("claude-x".into())]);
        let e = parse_stream_line(
            r#"{"type":"assistant","message":{"content":[{"type":"thinking","thinking":"hm"},{"type":"text","text":" Looking at RAM. "},{"type":"tool_use","name":"mcp__badline__agent","input":{"action":"motion"}}]}}"#,
        );
        assert_eq!(
            e,
            vec![
                Event::Thought("Looking at RAM.".into()),
                Event::Tool("agent".into(), r#"{"action":"motion"}"#.into())
            ]
        );
        let e = parse_stream_line(
            r#"{"type":"user","message":{"content":[{"type":"tool_result","is_error":true,"content":[{"type":"text","text":"bad cond"}]},{"type":"tool_result","content":"fine"}]}}"#,
        );
        assert_eq!(e, vec![Event::ToolError("bad cond".into())]);
        let e = parse_stream_line(
            r#"{"duration_ms":2500,"type":"result","subtype":"success","is_error":false,"total_cost_usd":0.01}"#,
        );
        assert_eq!(
            e,
            vec![Event::TurnDone {
                ok: true,
                secs: 2.5,
                cost: Some(0.01)
            }]
        );
        let e = parse_stream_line(
            r#"{"type":"result","subtype":"error_max_turns","is_error":true,"duration_ms":0}"#,
        );
        assert!(matches!(e[0], Event::Error(_)));
        assert!(matches!(e[1], Event::TurnDone { ok: false, .. }));
        assert!(parse_stream_line(r#"{"type":"rate_limit_event"}"#).is_empty());
        assert!(matches!(parse_stream_line("oops")[0], Event::Error(_)));
    }

    fn facts(recorded: f64, agent: bool) -> Facts {
        Facts {
            game: Some(("Game".into(), false)),
            agent_in_control: agent,
            recorded,
            human_played: recorded,
            rules: "rules: none".into(),
            screen: vec![],
            aim: None,
            score: None,
        }
    }

    #[test]
    fn updates_carry_the_score_and_push_quiet_turns_to_work() {
        let mut p = Planner::default();
        let mut f = facts(0.0, true);
        f.game = Some(("Game".into(), true));
        f.score = Some(100);
        p.next(0.0, &f).expect("first turn");
        p.turn_done(1.0);
        f.recorded = 40.0;
        f.score = Some(350);
        let m = p.next(40.0, &f).expect("quiet turn");
        assert!(
            m.contains("Score expression now 350 (at your last turn 100)"),
            "{m}"
        );
        assert!(m.contains("open idea"), "{m}");
        p.turn_done(41.0);
        // Something happened: reported, no push to other work.
        p.note("lost a life (3 → 2) while your rules played");
        f.recorded = 80.0;
        let m = p.next(80.0, &f).expect("turn after a death");
        assert!(m.contains("- lost a life"), "{m}");
        assert!(!m.contains("open idea"), "{m}");
    }

    #[test]
    fn log_file_gets_tagged_entries() {
        let dir = std::env::temp_dir().join(format!("badline-coach-log-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("coach.log");
        log_append(&path, "tool", "agent {}");
        log_append(&path, "message", "Update: 1 s\nrules: none");
        let t = std::fs::read_to_string(&path).unwrap();
        let lines: Vec<&str> = t.lines().collect();
        assert_eq!(lines.len(), 3, "{t}");
        assert!(lines[0].ends_with(" tool: agent {}"), "{t}");
        assert!(lines[1].ends_with(" message: Update: 1 s"), "{t}");
        assert_eq!(lines[2], "    rules: none");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn planner_waits_for_play_then_paces() {
        let mut p = Planner::default();
        assert!(p.next(0.0, &facts(5.0, false)).is_none(), "too little play");
        let m = p.next(1.0, &facts(25.0, false)).expect("first turn");
        assert!(m.contains("First time") && m.contains("25 s"), "{m}");
        p.turn_done(10.0);
        assert!(p.next(20.0, &facts(45.0, false)).is_none(), "resting");
        assert!(
            p.next(45.0, &facts(50.0, false)).is_none(),
            "not enough new play"
        );
        let m = p.next(45.0, &facts(56.0, false)).expect("second turn");
        assert!(m.starts_with("Update:"), "{m}");
        p.turn_done(50.0);
        // Chat goes out at once.
        p.chat("  jump earlier ");
        let m = p.next(51.0, &facts(57.0, false)).expect("chat turn");
        assert!(m.contains("> jump earlier"), "{m}");
        p.turn_done(55.0);
        // Handing over to the rules asks at once.
        let m = p.next(56.0, &facts(58.0, true)).expect("handover turn");
        assert!(m.contains("your rules are playing (just changed)"), "{m}");
        assert_eq!(p.turns(), 4);
    }

    #[test]
    fn known_game_starts_at_once() {
        let mut p = Planner::default();
        let mut f = facts(0.0, false);
        f.game = Some(("Game".into(), true));
        let m = p.next(0.0, &f).expect("first turn");
        assert!(m.contains("earlier sessions"), "{m}");
    }

    #[cfg(unix)]
    #[test]
    fn program_found_in_home_bin() {
        // Paths and names that exist nowhere stay as given.
        assert_eq!(find_program("/x/y/claude"), PathBuf::from("/x/y/claude"));
        assert_eq!(
            find_program("no-such-program-badline"),
            PathBuf::from("no-such-program-badline")
        );
        // `sh` is on every Unix PATH.
        #[cfg(unix)]
        assert!(find_program("sh").is_absolute());
    }

    // Runs a shell script as the coach program.
    #[cfg(unix)]
    #[test]
    fn stream_costs_become_per_turn() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("badline-coach-s-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        // Claude Code stand-in: answers every message with the session's running total.
        let prog = dir.join("fake-claude");
        std::fs::write(
            &prog,
            "#!/bin/sh\nn=0\nwhile read l; do n=$((n+1)); t=$(( n == 1 ? 10 : 15 )); \
             echo \"{\\\"type\\\":\\\"result\\\",\\\"subtype\\\":\\\"success\\\",\\\"duration_ms\\\":5,\\\"total_cost_usd\\\":0.$t}\"; done\n",
        )
        .unwrap();
        std::fs::set_permissions(&prog, std::fs::Permissions::from_mode(0o755)).unwrap();
        let ep = Endpoint {
            url: "http://127.0.0.1:9/mcp".into(),
            token: "t".into(),
        };
        let backend = Backend::Claude {
            program: prog.to_string_lossy().into_owned(),
            model: None,
        };
        // A test thread forking while the script was still open for writing makes
        // exec fail with "Text file busy" for a moment: retry.
        let mut tries = 0;
        let mut c = loop {
            match Coach::start(backend.clone(), &ep, &dir) {
                Err(e) if e.contains("busy") && tries < 50 => {
                    tries += 1;
                    std::thread::sleep(std::time::Duration::from_millis(20));
                }
                r => break r.unwrap(),
            }
        };
        let mut costs = Vec::new();
        for msg in ["one", "two"] {
            c.send(msg).unwrap();
            let t0 = std::time::Instant::now();
            while c.busy() && t0.elapsed().as_secs() < 10 {
                for e in c.poll() {
                    if let Event::TurnDone { cost, .. } = e {
                        costs.push(cost.unwrap());
                    }
                }
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
        }
        assert_eq!(costs.len(), 2, "{costs:?}");
        assert!(
            (costs[0] - 0.10).abs() < 1e-9 && (costs[1] - 0.05).abs() < 1e-9,
            "{costs:?}"
        );
        drop(c);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn per_turn_command_runs_a_turn() {
        let dir = std::env::temp_dir().join(format!("badline-coach-{}", std::process::id()));
        let ep = Endpoint {
            url: "http://127.0.0.1:9/mcp".into(),
            token: "t0k".into(),
        };
        let mut c = Coach::start(
            Backend::Command(
                r#"read -r l; echo "got: $l via $BADLINE_MCP_URL"; grep -c t0k {mcp_config}"#
                    .into(),
            ),
            &ep,
            &dir,
        )
        .unwrap();
        c.send("hello coach\n").unwrap();
        assert!(c.busy());
        let mut evs = Vec::new();
        let t0 = std::time::Instant::now();
        while c.busy() && t0.elapsed().as_secs() < 10 {
            evs.extend(c.poll());
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert_eq!(
            evs[0],
            Event::Thought("got: hello coach via http://127.0.0.1:9/mcp\n1".into())
        );
        assert!(
            matches!(evs[1], Event::TurnDone { ok: true, .. }),
            "{evs:?}"
        );
        assert!(c.alive(), "a per-turn command stays available");
        drop(c);
        assert!(!dir.join("coach-mcp.json").exists(), "token file removed");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
