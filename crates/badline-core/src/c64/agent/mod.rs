//! AI agent reflexes and session recording (#109, M46 S1).
//!
//! An LLM answers in seconds, a frame lasts 20 ms: the agent's model is the *coach*
//! that writes [`Rule`]s, and the emulation runs them every frame as *reflexes*.
//! A rule is a debugger condition ([`Cond`]) plus the joystick directions and keys it
//! holds while it fires, e.g.
//!
//! ```text
//! chase: [$0340] < [$0350] => joy2 right+fire hold 3 rest 2
//! ```
//!
//! [`Reflexes::run`] evaluates the rule set at the first cycle of every frame (the
//! cycle where the VIC's frame counter changes) and applies the result to the input
//! before that cycle runs – a copy of the machine with a copy of the reflexes
//! therefore runs bit-identically however its cycles are chunked (practice runs on
//! clones rely on it).
//!
//! [`Recording`] keeps a player's session replayable: a copy of the machine at the
//! start plus every input change stamped with its CPU cycle (the core is
//! deterministic, so that is all it takes), with periodic checkpoints for seeking.
//!
//! A rule with the action `follow` plays the player's recorded way ([`path::Path`])
//! by place instead of fixed inputs.

pub mod path;
pub mod practice;
pub mod search;
pub mod study;

use path::{Follower, Path};
use std::sync::Arc;

use super::C64;
use super::debug::Cond;
use super::input::{
    Input, JOY_DOWN, JOY_FIRE, JOY_LEFT, JOY_RIGHT, JOY_UP, Key, LightPen, PotDevice, key_by_name,
};
use std::fmt;

/// What a firing rule holds: joystick lines per port and matrix keys.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Output {
    /// Joystick bits of port 1 and 2 (`JOY_*`, active high).
    pub joy: [u8; 2],
    /// `matrix[col]` = pressed rows, like [`Input::matrix`].
    pub matrix: [u8; 8],
}

impl Output {
    /// Put this output on the machine's control ports and keyboard.
    pub fn apply(&self, c64: &mut C64) {
        c64.bus.input.joy1 = self.joy[0];
        c64.bus.input.joy2 = self.joy[1];
        c64.bus.input.matrix = self.matrix;
    }

    pub fn is_idle(&self) -> bool {
        *self == Output::default()
    }
}

/// One reflex: while `when` holds (checked once per frame), press `joy`/`keys` for
/// `hold` frames, then keep them released for `rest` frames before it may fire again
/// (`rest` > 0 taps fire buttons that react to presses, not to a held line).
#[derive(Clone, Debug)]
pub struct Rule {
    pub name: String,
    pub when: Cond,
    /// Port (0 = port 1, 1 = port 2) and joystick bits, if the rule moves a joystick.
    pub joy: Option<(usize, u8)>,
    pub keys: Vec<Key>,
    pub hold: u32,
    pub rest: u32,
    /// Plays the rule set's [`Path`] (action `follow`): every frame the input the
    /// player used at the current place, on the path's port; `hold`/`rest` do not
    /// apply. It claims both axes of that port while it fires (standing still was the
    /// player's choice too); off the path it plays the nearest place.
    pub follow: bool,
}

const DIRS: [(&str, u8); 5] = [
    ("up", JOY_UP),
    ("down", JOY_DOWN),
    ("left", JOY_LEFT),
    ("right", JOY_RIGHT),
    ("fire", JOY_FIRE),
];

impl Rule {
    /// Parse `[name:] <condition> => [joy1|joy2 <dir>+<dir>…] [key <KEY>+<KEY>…]
    /// [hold N] [rest N]`. Directions: up down left right fire; `none` for a rule that
    /// holds nothing (it still blocks lower rules while it fires – see
    /// [`RuleSet::evaluate`]). Keys use the matrix names of [`key_by_name`].
    pub fn parse(line: &str) -> Result<Rule, String> {
        let (head, action) = line
            .split_once("=>")
            .ok_or_else(|| format!("missing '=>' in rule '{}'", line.trim()))?;
        let (name, cond) = match head.split_once(':') {
            // A name is one word; `[$02]` and similar never contain ':'.
            Some((n, c)) if is_name(n.trim()) => (n.trim().to_string(), c),
            _ => (String::new(), head),
        };
        let when = Cond::parse(cond)?;
        let mut rule = Rule {
            name,
            when,
            joy: None,
            keys: Vec::new(),
            hold: 1,
            rest: 0,
            follow: false,
        };
        let mut toks = action.split_whitespace();
        let mut any = false;
        while let Some(t) = toks.next() {
            let lower = t.to_ascii_lowercase();
            let mut arg = || {
                toks.next()
                    .ok_or_else(|| format!("'{t}' needs a value in rule '{}'", line.trim()))
            };
            match lower.as_str() {
                "joy1" | "joy2" => {
                    let port = if lower == "joy1" { 0 } else { 1 };
                    let mut bits = 0;
                    for d in arg()?.split('+') {
                        let d = d.to_ascii_lowercase();
                        bits |= DIRS
                            .iter()
                            .find(|(n, _)| *n == d)
                            .map(|(_, b)| *b)
                            .ok_or_else(|| format!("unknown direction '{d}'"))?;
                    }
                    if bits & JOY_UP != 0 && bits & JOY_DOWN != 0
                        || bits & JOY_LEFT != 0 && bits & JOY_RIGHT != 0
                    {
                        return Err(format!("opposite directions in rule '{}'", line.trim()));
                    }
                    rule.joy = Some((port, bits));
                    any = true;
                }
                "key" | "keys" => {
                    for k in arg()?.split('+') {
                        let key = key_by_name(&k.to_ascii_uppercase())
                            .ok_or_else(|| format!("unknown key '{k}'"))?;
                        rule.keys.push(key);
                    }
                    any = true;
                }
                "hold" | "rest" => {
                    let v = arg()?;
                    let n: u32 = v.parse().map_err(|_| format!("bad frame count '{v}'"))?;
                    if lower == "hold" {
                        rule.hold = n.max(1);
                    } else {
                        rule.rest = n;
                    }
                }
                "none" => any = true,
                "follow" => {
                    rule.follow = true;
                    any = true;
                }
                _ => return Err(format!("unknown action '{t}' in rule '{}'", line.trim())),
            }
        }
        if !any {
            return Err(format!("rule '{}' has no action", line.trim()));
        }
        if rule.follow && (rule.joy.is_some() || !rule.keys.is_empty()) {
            return Err(format!(
                "'follow' takes no joystick or keys of its own in rule '{}'",
                line.trim()
            ));
        }
        Ok(rule)
    }
}

fn is_name(s: &str) -> bool {
    !s.is_empty()
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

impl fmt::Display for Rule {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if !self.name.is_empty() {
            write!(f, "{}: ", self.name)?;
        }
        write!(f, "{} =>", self.when.text)?;
        if let Some((port, bits)) = self.joy {
            let dirs: Vec<&str> = DIRS
                .iter()
                .filter(|(_, b)| bits & b != 0)
                .map(|(n, _)| *n)
                .collect();
            write!(f, " joy{} {}", port + 1, dirs.join("+"))?;
        }
        if !self.keys.is_empty() {
            let names: Vec<String> = self.keys.iter().map(|k| key_name(*k)).collect();
            write!(f, " key {}", names.join("+"))?;
        }
        if self.follow {
            write!(f, " follow")?;
        } else if self.joy.is_none() && self.keys.is_empty() {
            write!(f, " none")?;
        }
        if self.hold != 1 {
            write!(f, " hold {}", self.hold)?;
        }
        if self.rest != 0 {
            write!(f, " rest {}", self.rest)?;
        }
        Ok(())
    }
}

/// Matrix name of a key (inverse of [`key_by_name`]).
pub fn key_name(key: Key) -> String {
    const NAMES: &[&str] = &[
        "A",
        "B",
        "C",
        "D",
        "E",
        "F",
        "G",
        "H",
        "I",
        "J",
        "K",
        "L",
        "M",
        "N",
        "O",
        "P",
        "Q",
        "R",
        "S",
        "T",
        "U",
        "V",
        "W",
        "X",
        "Y",
        "Z",
        "0",
        "1",
        "2",
        "3",
        "4",
        "5",
        "6",
        "7",
        "8",
        "9",
        "+",
        "-",
        ".",
        ":",
        "@",
        ",",
        "*",
        ";",
        "=",
        "/",
        "RETURN",
        "SPACE",
        "DEL",
        "HOME",
        "LSHIFT",
        "RSHIFT",
        "CTRL",
        "CBM",
        "RUNSTOP",
        "F1",
        "F3",
        "F5",
        "F7",
        "CRSR_DOWN",
        "CRSR_RIGHT",
        "POUND",
        "UP_ARROW",
        "LEFT_ARROW",
    ];
    NAMES
        .iter()
        .find(|n| key_by_name(n) == Some(key))
        .map(|n| n.to_string())
        .unwrap_or_else(|| format!("{}/{}", key.col, key.row))
}

/// An ordered rule list: earlier rules win.
#[derive(Clone, Debug, Default)]
pub struct RuleSet {
    pub rules: Vec<Rule>,
    /// The way `follow` rules play (shared, never changed in place).
    pub path: Option<Arc<Path>>,
}

impl RuleSet {
    /// One rule per line; empty lines and lines starting with `#` are skipped. Errors
    /// name the line.
    pub fn parse(text: &str) -> Result<RuleSet, String> {
        let mut rules = Vec::new();
        for (i, line) in text.lines().enumerate() {
            let t = line.trim();
            if t.is_empty() || t.starts_with('#') {
                continue;
            }
            rules.push(Rule::parse(t).map_err(|e| format!("line {}: {e}", i + 1))?);
        }
        Ok(RuleSet { rules, path: None })
    }
}

impl fmt::Display for RuleSet {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for r in &self.rules {
            writeln!(f, "{r}")?;
        }
        Ok(())
    }
}

/// Per-rule timing of a running rule set.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RuleState {
    /// Frames the rule still holds its output (it fired).
    pub on: u32,
    /// Frames it still stays released after holding.
    pub off: u32,
    /// How often it fired (start of a hold) – for the agent panel and the coach.
    pub fired: u64,
}

/// The bytes rules read as `[addr]@n`: their values at the last frames' evaluations
/// (oldest first, at most the deepest `n` per address).
#[derive(Clone, Debug, Default)]
struct Past {
    bytes: Vec<(u16, u8, std::collections::VecDeque<u8>)>,
}

impl Past {
    /// For `rules`, keeping what is already known of the same addresses.
    fn for_rules(rules: &RuleSet, old: &Past) -> Past {
        let mut want: std::collections::BTreeMap<u16, u8> = std::collections::BTreeMap::new();
        for r in &rules.rules {
            for (a, n) in r.when.past_reads() {
                let d = want.entry(a).or_default();
                *d = (*d).max(n);
            }
        }
        Past {
            bytes: want
                .into_iter()
                .map(|(a, n)| {
                    let mut h = old
                        .bytes
                        .iter()
                        .find(|b| b.0 == a)
                        .map(|b| b.2.clone())
                        .unwrap_or_default();
                    while h.len() > n as usize {
                        h.pop_front();
                    }
                    (a, n, h)
                })
                .collect(),
        }
    }

    /// The byte `n` frames ago (as far back as known; now when nothing is known).
    fn get(&self, c64: &C64, addr: u16, n: u8) -> u8 {
        match self.bytes.iter().find(|b| b.0 == addr) {
            Some((_, _, h)) if !h.is_empty() => h[h.len().saturating_sub(n as usize)],
            _ => c64.bus.peek(addr),
        }
    }

    fn push(&mut self, c64: &C64) {
        for (a, n, h) in &mut self.bytes {
            if h.len() == *n as usize {
                h.pop_front();
            }
            h.push_back(c64.bus.peek(*a));
        }
    }
}

/// A rule set running on a machine, evaluated once per frame.
#[derive(Clone, Debug, Default)]
pub struct Reflexes {
    /// History for `[addr]@n` in the rules.
    past: Past,
    rules: RuleSet,
    state: Vec<RuleState>,
    /// VIC frame number the current output was evaluated for.
    frame: Option<u64>,
    output: Output,
    /// Rules whose output is active in the current frame (indices).
    active: Vec<usize>,
    /// Where `follow` rules are in the path.
    follower: Follower,
    /// Replaces the rules' joystick on one port (a search tries its own inputs
    /// while the rules keep running).
    pub force_joy: Option<(usize, u8)>,
}

impl Reflexes {
    /// A copy to keep in a recording (no search override).
    fn recorded(&self) -> Reflexes {
        Reflexes {
            force_joy: None,
            ..self.clone()
        }
    }

    pub fn new(rules: RuleSet) -> Reflexes {
        let state = vec![RuleState::default(); rules.rules.len()];
        Reflexes {
            follower: Follower::new(rules.path.clone()),
            past: Past::for_rules(&rules, &Past::default()),
            rules,
            state,
            ..Reflexes::default()
        }
    }

    pub fn rules(&self) -> &RuleSet {
        &self.rules
    }

    /// Swap in a new rule set (the coach revised it). Timings of rules with the same
    /// text carry over, so a rule that is mid-hold keeps holding; the next evaluation
    /// happens at the next frame start as usual.
    pub fn set_rules(&mut self, rules: RuleSet) {
        let state = rules
            .rules
            .iter()
            .map(|r| {
                let text = r.to_string();
                self.rules
                    .rules
                    .iter()
                    .position(|o| o.to_string() == text)
                    .map(|i| self.state[i])
                    .unwrap_or_default()
            })
            .collect();
        let same_path = match (&self.rules.path, &rules.path) {
            (Some(a), Some(b)) => Arc::ptr_eq(a, b),
            (a, b) => a.is_none() && b.is_none(),
        };
        if !same_path {
            self.follower = Follower::new(rules.path.clone());
        }
        self.past = Past::for_rules(&rules, &self.past);
        self.rules = rules;
        self.state = state;
    }

    /// Where `follow` rules are in the path (step index).
    pub fn follow_cursor(&self) -> usize {
        self.follower.cursor()
    }

    pub fn state(&self) -> &[RuleState] {
        &self.state
    }

    /// Output of the current frame.
    pub fn output(&self) -> Output {
        self.output
    }

    /// Indices of the rules that hold the current output.
    pub fn active(&self) -> &[usize] {
        &self.active
    }

    /// Evaluate the rules for the machine as it is now (normally the first cycle of a
    /// frame) and advance their timings by one frame.
    ///
    /// Rules are visited in order. A firing rule claims the joystick axes it uses
    /// (vertical, horizontal) on its port; later rules cannot move a claimed axis.
    /// Fire buttons and keys add up. A rule in its rest phase neither fires nor
    /// claims anything.
    pub fn evaluate(&mut self, c64: &C64) -> Output {
        let mut out = Output::default();
        let mut claimed = [0u8; 2];
        self.active.clear();
        let past = &self.past;
        let fires = |c: &Cond| c.value_past(c64, &|a, n| past.get(c64, a, n)) != 0;
        for (i, rule) in self.rules.rules.iter().enumerate() {
            let st = &mut self.state[i];
            if rule.follow {
                if !fires(&rule.when) {
                    continue;
                }
                let Some((port, bits)) = self.follower.next(c64) else {
                    continue;
                };
                st.fired += 1;
                self.active.push(i);
                let free = !claimed[port];
                out.joy[port] |= bits & (free | JOY_FIRE);
                claimed[port] = 0xFF;
                continue;
            }
            if st.on == 0 && st.off > 0 {
                st.off -= 1;
                continue;
            }
            if st.on == 0 {
                if !fires(&rule.when) {
                    continue;
                }
                st.on = rule.hold;
                st.fired += 1;
            }
            st.on -= 1;
            if st.on == 0 {
                st.off = rule.rest;
            }
            self.active.push(i);
            if let Some((port, bits)) = rule.joy {
                for axis in [JOY_UP | JOY_DOWN, JOY_LEFT | JOY_RIGHT] {
                    if bits & axis != 0 && claimed[port] & axis == 0 {
                        claimed[port] |= axis;
                        out.joy[port] |= bits & axis;
                    }
                }
                out.joy[port] |= bits & JOY_FIRE;
            }
            for k in &rule.keys {
                out.matrix[k.col as usize] |= 1 << k.row;
            }
        }
        self.past.push(c64);
        self.output = out;
        out
    }

    /// At a frame start (the VIC's frame counter differs from the last evaluation):
    /// evaluate and put the output on the machine. Returns whether it evaluated.
    #[inline]
    pub fn on_cycle(&mut self, c64: &mut C64) -> bool {
        let f = c64.bus.vic.frame;
        if self.frame == Some(f) {
            return false;
        }
        self.frame = Some(f);
        let mut out = self.evaluate(c64);
        if let Some((port, joy)) = self.force_joy {
            out.joy[port] = joy;
        }
        self.output = out;
        out.apply(c64);
        true
    }

    /// Evaluate at a frame start like [`on_cycle`](Self::on_cycle) without touching
    /// the machine: replays rebuild the rules' state (hold/rest phases, `@n` history)
    /// along recorded play. Call it before the inputs of that cycle are applied – the
    /// live rules saw the machine before their own output.
    pub fn shadow(&mut self, c64: &C64) {
        let f = c64.bus.vic.frame;
        if self.frame != Some(f) {
            self.frame = Some(f);
            self.evaluate(c64);
        }
    }

    /// Run `n` cycles with the reflexes in control of the joysticks and keyboard.
    pub fn run(&mut self, c64: &mut C64, n: u64) {
        for _ in 0..n {
            self.on_cycle(c64);
            c64.tick();
        }
        c64.sync_drives();
    }

    /// Like [`run`](Self::run), noting every output change in `rec` (the agent plays
    /// a recorded session).
    pub fn run_recorded(&mut self, c64: &mut C64, n: u64, rec: &mut Recording) {
        for _ in 0..n {
            if self.on_cycle(c64) {
                rec.observe_with(c64, Some(self));
            }
            c64.tick();
        }
        c64.sync_drives();
    }

    /// Run `frames` whole frames (up to the first cycle of the frame after them).
    pub fn run_frames(&mut self, c64: &mut C64, frames: u64) {
        let end = c64.bus.vic.frame + frames;
        while c64.bus.vic.frame < end {
            self.on_cycle(c64);
            c64.tick();
        }
        c64.sync_drives();
    }
}

/// Everything a front end feeds into the machine from outside, as one comparable value.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InputSnap {
    pub matrix: [u8; 8],
    pub joy: [u8; 2],
    pub restore: bool,
    pub pot_dev: [PotDevice; 2],
    pub lightpen: Option<LightPen>,
}

impl InputSnap {
    pub fn of(c64: &C64) -> InputSnap {
        let i: &Input = &c64.bus.input;
        InputSnap {
            matrix: i.matrix,
            joy: [i.joy1, i.joy2],
            restore: i.restore,
            pot_dev: i.pot_dev,
            lightpen: c64.lightpen(),
        }
    }

    /// Put this input on a machine (devices and pen only when they differ, so their
    /// setters' bookkeeping runs exactly when the original changed them).
    pub fn apply(&self, c64: &mut C64) {
        c64.bus.input.matrix = self.matrix;
        c64.bus.input.joy1 = self.joy[0];
        c64.bus.input.joy2 = self.joy[1];
        c64.bus.input.restore = self.restore;
        for (port, &dev) in self.pot_dev.iter().enumerate() {
            if c64.port_device(port) != dev {
                c64.set_port_device(port, dev);
            }
        }
        if c64.lightpen() != self.lightpen {
            c64.set_lightpen(self.lightpen);
        }
    }
}

/// A session that can be replayed to any cycle: the machine at the start, every input
/// change with the CPU cycle it took effect at, and checkpoints (machine copies) every
/// `interval` cycles for seeking. When more than `max_checkpoints` pile up, every
/// second one is dropped and the interval doubles, so memory stays bounded on long
/// sessions.
#[derive(Clone)]
pub struct Recording {
    start: Box<C64>,
    events: Vec<(u64, InputSnap)>,
    /// Changes of who is in control: `(cycle, agent)`.
    control: Vec<(u64, bool)>,
    /// Machine copies for seeking, each with the rules' state at that cycle when the
    /// front end passed it (see [`reflexes_at`](Self::reflexes_at)).
    checkpoints: Vec<(C64, Option<Reflexes>)>,
    /// The rules' state where it changed outside a frame evaluation (new rules,
    /// control handed over): `(cycle, state)`.
    marks: Vec<(u64, Reflexes)>,
    interval: u64,
    max_checkpoints: usize,
    last: InputSnap,
    end: u64,
}

/// A copy that collects no audio (copies of a machine with sound on would pile up
/// samples). A machine without audio is copied as is: stopping audio catches the SID
/// up, which a bit-identical copy must not do.
fn quiet_copy(c64: &C64) -> C64 {
    let mut m = c64.clone();
    if m.audio_rate() != 0 {
        m.set_audio_rate(0);
    }
    m
}

/// Default checkpoint distance: 10 s of PAL time.
pub const CHECKPOINT_CYCLES: u64 = 9_852_480;
/// Default checkpoint cap (with doubling: any session length fits).
pub const MAX_CHECKPOINTS: usize = 180;

impl Recording {
    /// Start recording at the machine's current state (copied).
    pub fn start(c64: &C64) -> Recording {
        Self::with_checkpoints(c64, CHECKPOINT_CYCLES, MAX_CHECKPOINTS)
    }

    pub fn with_checkpoints(c64: &C64, interval: u64, max_checkpoints: usize) -> Recording {
        let start = Box::new(quiet_copy(c64));
        Recording {
            start,
            events: Vec::new(),
            control: Vec::new(),
            checkpoints: Vec::new(),
            marks: Vec::new(),
            interval: interval.max(1),
            max_checkpoints: max_checkpoints.max(2),
            last: InputSnap::of(c64),
            end: c64.cpu.cycles,
        }
    }

    /// Note the machine's input as it is now – call it after every outside input
    /// change and before the next tick (front ends: at the start of every run chunk,
    /// after applying their input). Also takes a checkpoint when one is due.
    ///
    /// Returns `false` (and notes nothing) when the machine is behind the recording's
    /// end – it was replaced (state load, rewind): the recording no longer describes
    /// it and should be restarted. Changes the input cannot show (reset, memory
    /// writes, media) also break the replay; front ends restart the recording then.
    pub fn observe(&mut self, c64: &C64) -> bool {
        self.observe_with(c64, None)
    }

    /// [`observe`](Self::observe), with the rules as they are now: checkpoints keep
    /// their state, so practice and search can start a recorded moment with the rules
    /// exactly as they played there.
    pub fn observe_with(&mut self, c64: &C64, reflexes: Option<&Reflexes>) -> bool {
        let now = c64.cpu.cycles;
        if now < self.end {
            return false;
        }
        self.end = now;
        let snap = InputSnap::of(c64);
        if snap != self.last {
            if now == self.start.cpu.cycles {
                // Still at the start: the start copy takes the input itself (replays
                // from it only apply events after its cycle).
                snap.apply(&mut self.start);
            } else {
                // A checkpoint taken earlier in this same cycle takes it too: replays
                // from a checkpoint skip the events of its own cycle.
                if let Some(ck) = self.checkpoints.last_mut()
                    && ck.0.cpu.cycles == now
                {
                    snap.apply(&mut ck.0);
                }
                self.events.push((now, snap.clone()));
            }
            self.last = snap;
        }
        let last_ck = self
            .checkpoints
            .last()
            .map_or(self.start.cpu.cycles, |c| c.0.cpu.cycles);
        if now >= last_ck + self.interval {
            self.checkpoints
                .push((quiet_copy(c64), reflexes.map(Reflexes::recorded)));
            if self.checkpoints.len() > self.max_checkpoints {
                let mut keep = false;
                self.checkpoints.retain(|_| {
                    keep = !keep;
                    !keep
                });
                self.interval *= 2;
            }
        }
        true
    }

    /// The rules changed (or took over) at `c64`'s cycle: note their state, so replays
    /// continue them from here.
    pub fn mark_reflexes(&mut self, c64: &C64, r: &Reflexes) {
        self.mark_reflexes_at(c64.cpu.cycles.max(self.end), r);
    }

    /// [`mark_reflexes`](Self::mark_reflexes) without the machine: at the last
    /// observed cycle.
    pub fn mark_reflexes_at(&mut self, cycle: u64, r: &Reflexes) {
        let cycle = cycle.max(self.marks.last().map_or(0, |m| m.0));
        // Like inputs: a checkpoint of this same cycle carries the new state.
        if let Some(ck) = self.checkpoints.last_mut()
            && ck.0.cpu.cycles == cycle
        {
            ck.1 = Some(r.recorded());
        }
        self.marks.push((cycle, r.recorded()));
    }

    /// Note who controls the input from now on (`true` = the agent's reflexes).
    pub fn set_control(&mut self, c64: &C64, agent: bool) {
        let now = c64.cpu.cycles;
        // A change back within the same cycle cancels the first one.
        if self.control.last().is_some_and(|c| c.0 == now) {
            self.control.pop();
        }
        if self.agent_at(now) != agent {
            self.control.push((now, agent));
        }
    }

    /// Whether the agent was in control at `cycle` (default: the player).
    pub fn agent_at(&self, cycle: u64) -> bool {
        let i = self.control.partition_point(|(c, _)| *c <= cycle);
        i > 0 && self.control[i - 1].1
    }

    /// Cycles from the start up to `now` the agent was in control.
    pub fn agent_cycles(&self, now: u64) -> u64 {
        let mut total = 0;
        let mut since: Option<u64> = None;
        for &(c, agent) in &self.control {
            let c = c.min(now);
            match (agent, since) {
                (true, None) => since = Some(c),
                (false, Some(s)) => {
                    total += c - s;
                    since = None;
                }
                _ => {}
            }
        }
        total + since.map_or(0, |s| now.saturating_sub(s))
    }

    /// First recorded cycle.
    pub fn start_cycle(&self) -> u64 {
        self.start.cpu.cycles
    }

    /// Last observed cycle.
    pub fn end_cycle(&self) -> u64 {
        self.end
    }

    pub fn events(&self) -> &[(u64, InputSnap)] {
        &self.events
    }

    pub fn checkpoints(&self) -> usize {
        self.checkpoints.len()
    }

    /// The machine at the start of the session.
    pub fn start_machine(&self) -> &C64 {
        &self.start
    }

    /// The machine as it was at `cycle` (clamped to the recorded span), rebuilt from
    /// the nearest checkpoint by replaying the inputs.
    pub fn machine_at(&self, cycle: u64) -> C64 {
        let cycle = cycle.clamp(self.start_cycle(), self.end);
        let base = self
            .checkpoints
            .iter()
            .rev()
            .find(|c| c.0.cpu.cycles <= cycle)
            .map_or(&*self.start, |c| &c.0);
        let mut m = base.clone();
        self.replay(&mut m, cycle);
        m
    }

    /// The machine at `cycle` like [`machine_at`](Self::machine_at), and the rules'
    /// state as it was there (`None` when the front end never passed it): from the
    /// checkpoint's state, evaluated along the replay in every frame the agent had
    /// control, with the noted rule changes – a copy started there plays on as the
    /// live rules would have.
    pub fn reflexes_at(&self, cycle: u64) -> (C64, Option<Reflexes>) {
        let cycle = cycle.clamp(self.start_cycle(), self.end);
        let (base, r0) = self
            .checkpoints
            .iter()
            .rev()
            .find(|c| c.0.cpu.cycles <= cycle)
            .map_or((&*self.start, None), |c| (&c.0, c.1.as_ref()));
        let mut m = base.clone();
        let from = m.cpu.cycles;
        // Marks up to the base cycle are in the checkpoint's state already (they were
        // noted before it); without one, the latest mark stands.
        let mut mi = self.marks.partition_point(|(c, _)| *c <= from);
        let mut r = r0
            .cloned()
            .or_else(|| mi.checked_sub(1).map(|i| self.marks[i].1.clone()));
        let mut ei = self.events.partition_point(|(c, _)| *c <= from);
        loop {
            let now = m.cpu.cycles;
            while mi < self.marks.len() && self.marks[mi].0 <= now {
                r = Some(self.marks[mi].1.clone());
                mi += 1;
            }
            if let Some(r) = &mut r
                && self.agent_at(now)
            {
                r.shadow(&m);
            }
            while ei < self.events.len() && self.events[ei].0 <= now {
                if self.events[ei].0 > cycle {
                    break;
                }
                self.events[ei].1.apply(&mut m);
                ei += 1;
            }
            if now >= cycle {
                break;
            }
            m.tick();
        }
        m.sync_drives();
        (m, r)
    }

    /// Run a machine taken from this recording on to `cycle`, applying the recorded
    /// inputs on the way.
    pub fn replay(&self, m: &mut C64, cycle: u64) {
        let from = m.cpu.cycles;
        let first = self.events.partition_point(|(c, _)| *c <= from);
        for (c, snap) in &self.events[first..] {
            if *c > cycle {
                break;
            }
            while m.cpu.cycles < *c {
                m.tick();
            }
            snap.apply(m);
        }
        while m.cpu.cycles < cycle {
            m.tick();
        }
        m.sync_drives();
    }

    /// Visit the session frame by frame: `f` sees the machine at the first cycle of
    /// every frame that starts inside the recording (inputs of that cycle applied).
    /// Return `false` from `f` to stop early.
    pub fn for_each_frame(&self, mut f: impl FnMut(&C64) -> bool) {
        let mut r = Replayer::new(self);
        while r.next_frame(self) {
            if !f(r.machine().expect("stepped")) {
                return;
            }
        }
    }
}

/// Walks a recording frame by frame and can resume later when the recording has grown
/// (the study of a running session catches up incrementally).
#[derive(Clone, Default)]
pub struct Replayer {
    /// Copied from the recording's start at the first step (inputs noted at the very
    /// start cycle go into the start copy until then).
    m: Option<Box<C64>>,
    next: usize,
    frame: u64,
}

impl Replayer {
    pub fn new(_rec: &Recording) -> Replayer {
        Replayer::default()
    }

    /// Run to the first cycle of the next frame (its inputs applied). `false` when the
    /// recording ends first (the machine then waits at the recording's end).
    pub fn next_frame(&mut self, rec: &Recording) -> bool {
        let m = self.m.get_or_insert_with(|| {
            let m = rec.start.clone();
            self.frame = m.bus.vic.frame;
            m
        });
        loop {
            while self.next < rec.events.len() && rec.events[self.next].0 <= m.cpu.cycles {
                rec.events[self.next].1.apply(m);
                self.next += 1;
            }
            if m.bus.vic.frame != self.frame {
                self.frame = m.bus.vic.frame;
                return true;
            }
            if m.cpu.cycles >= rec.end {
                return false;
            }
            m.tick();
        }
    }

    /// The machine where the walk stands (`None` before the first step).
    pub fn machine(&self) -> Option<&C64> {
        self.m.as_deref()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::c64::Roms;
    use crate::state::Blank;

    fn machine() -> C64 {
        C64::new(Roms::blank())
    }

    #[test]
    fn rules_see_bytes_of_earlier_frames() {
        use crate::machine::Machine;
        let mut m = machine();
        // Fires while $02 rose by 6 or more over the last 3 frames.
        let set = RuleSet::parse("up: [$02] - [$02]@3 >= 6 => joy2 right").unwrap();
        let mut r = Reflexes::new(set.clone());
        let mut fired = Vec::new();
        for (f, v) in [0u8, 1, 2, 3, 6, 9, 12, 12, 12, 12].into_iter().enumerate() {
            m.poke(0x02, v);
            fired.push((f, r.evaluate(&m).joy[1] != 0));
        }
        // Frame 4: 6 - 1 = 5; frame 5: 9 - 2 = 7; … frame 8: 12 - 9 = 3.
        let on: Vec<usize> = fired.iter().filter(|x| x.1).map(|x| x.0).collect();
        assert_eq!(on, [5, 6, 7]);
        // The history follows the machine copy and survives a rule change.
        let mut c = r.clone();
        c.set_rules(RuleSet::parse("up: [$02]@1 == 12 => joy2 right").unwrap());
        m.poke(0x02, 0);
        assert_ne!(c.evaluate(&m).joy[1], 0);
        // Outside the agent's rules @n reads the byte now.
        let cond = Cond::parse("[$02]@3").unwrap();
        assert_eq!(cond.value(&m), 0);
        assert!(Cond::parse("[$02 + A]@3").is_err());
        assert!(Cond::parse("[$02]@0").is_err());
        assert!(Cond::parse("[$02]@51").is_err());
        assert_eq!(Cond::parse("[$02 + 1]@2").unwrap().past_reads(), [(3, 2)]);
    }

    #[test]
    fn rules_parse_and_print() {
        let r = Rule::parse("chase: [$0340] < [$0350] => joy2 right+fire hold 3 rest 2").unwrap();
        assert_eq!(r.name, "chase");
        assert_eq!(r.joy, Some((1, JOY_RIGHT | JOY_FIRE)));
        assert_eq!((r.hold, r.rest), (3, 2));
        assert_eq!(
            r.to_string(),
            "chase: [$0340] < [$0350] => joy2 right+fire hold 3 rest 2"
        );
        let k = Rule::parse("[$02] == 1 => key SPACE+F1").unwrap();
        assert_eq!(k.name, "");
        assert_eq!(k.keys.len(), 2);
        assert_eq!(
            Rule::parse(&k.to_string()).unwrap().to_string(),
            k.to_string()
        );
        assert!(Rule::parse("[$02] == 1").is_err());
        assert!(Rule::parse("[$02] == 1 =>").is_err());
        assert!(Rule::parse("[$02] == 1 => joy2 left+right").is_err());
        assert!(Rule::parse("[$02] == 1 => joy3 left").is_err());
        assert!(Rule::parse("[$02] == 1 => key NOPE").is_err());
        let set = RuleSet::parse("# comment\n\na: 1 => joy1 up\n[$10] > 2 => none\n").unwrap();
        assert_eq!(set.rules.len(), 2);
        assert!(
            RuleSet::parse("a: 1 => joy1 up\nbad")
                .unwrap_err()
                .starts_with("line 2")
        );
    }

    #[test]
    fn key_names_round_trip() {
        for n in [
            "A",
            "0",
            "RETURN",
            "SPACE",
            "F7",
            "CRSR_DOWN",
            "LEFT_ARROW",
            "RUNSTOP",
        ] {
            assert_eq!(key_name(key_by_name(n).unwrap()), n);
        }
    }

    #[test]
    fn earlier_rules_claim_axes() {
        let m = machine();
        let set = RuleSet::parse(
            "a: 1 => joy2 left\n\
             b: 1 => joy2 right+up\n\
             c: 1 => joy2 down+fire\n\
             d: 1 => joy1 fire key SPACE\n\
             e: 0 => joy1 up",
        )
        .unwrap();
        let mut r = Reflexes::new(set);
        let out = r.evaluate(&m);
        // a takes horizontal, b takes vertical (up), c adds only fire.
        assert_eq!(out.joy[1], JOY_LEFT | JOY_UP | JOY_FIRE);
        assert_eq!(out.joy[0], JOY_FIRE);
        let space = key_by_name("SPACE").unwrap();
        assert_eq!(out.matrix[space.col as usize], 1 << space.row);
        assert_eq!(r.active(), &[0, 1, 2, 3]);
    }

    #[test]
    fn hold_and_rest_tap_the_button() {
        let m = machine();
        let mut r = Reflexes::new(RuleSet::parse("tap: 1 => joy2 fire hold 2 rest 1").unwrap());
        let seq: Vec<u8> = (0..7).map(|_| r.evaluate(&m).joy[1]).collect();
        let f = JOY_FIRE;
        assert_eq!(seq, [f, f, 0, f, f, 0, f]);
        assert_eq!(r.state()[0].fired, 3);
    }

    #[test]
    fn hold_outlasts_the_condition() {
        let mut m = machine();
        let mut r = Reflexes::new(RuleSet::parse("jump: [$02] == 1 => joy2 up hold 3").unwrap());
        m.bus.ram[2] = 1;
        assert_eq!(r.evaluate(&m).joy[1], JOY_UP);
        m.bus.ram[2] = 0;
        assert_eq!(r.evaluate(&m).joy[1], JOY_UP);
        assert_eq!(r.evaluate(&m).joy[1], JOY_UP);
        assert_eq!(r.evaluate(&m).joy[1], 0);
    }

    #[test]
    fn revised_rules_keep_running_holds() {
        let m = machine();
        let mut r = Reflexes::new(RuleSet::parse("a: 1 => joy2 up hold 5").unwrap());
        r.evaluate(&m);
        r.evaluate(&m);
        r.set_rules(RuleSet::parse("b: 1 => joy2 fire\na: 1 => joy2 up hold 5").unwrap());
        assert_eq!(r.state()[1].on, 3);
        assert_eq!(r.state()[0], RuleState::default());
    }
}
