//! AI agent session on the host side (#109, M46 S2): the recording of the current
//! play session, its study, the running rule set, practice runs on worker threads and
//! the MCP tool `agent` the coach works with.

use std::sync::atomic::{AtomicUsize, Ordering};

use badline_core::c64::C64;
use std::sync::Arc;

use badline_core::c64::agent::path::{Path, PathSpec};
use badline_core::c64::agent::practice::{Outcome, Trial, play_from};
use badline_core::c64::agent::search::{RULES, Search, Seg, Verdict, default_moves};
use badline_core::c64::agent::study::{Study, joy_text};
use badline_core::c64::agent::{Recording, Reflexes, RuleSet};
use badline_core::c64::debug::{Cond, parse_number};
use serde_json::Value;

/// Actions that only read the recording and its study (and practise on copies):
/// a front end may answer them on a worker thread with [`Session::detach`].
pub const OFFLINE_ACTIONS: &[&str] = &[
    "motion",
    "counters",
    "timeline",
    "ram",
    "inputs_when",
    "practice",
    "path",
    "search",
    "deaths",
    "look",
    "watch",
];

/// Seconds → PAL frames (only for messages and defaults).
const FPS: f64 = 50.125;

/// The agent's state next to one machine.
pub struct Session {
    /// The play session being recorded (`None` = not recording).
    pub rec: Option<Recording>,
    /// Study of `rec`, created on the first question and caught up on each.
    study: Option<Study>,
    /// Rules the agent plays with.
    pub reflexes: Reflexes,
    /// Why the recording was restarted last (shown once in `status`).
    pub note: Option<String>,
    /// Worker threads for practice runs.
    pub cores: usize,
    /// The game being played and what the agent remembers about it.
    pub game: Option<Game>,
    /// The host records the session (GUI, coach): `record`/`record_stop` are refused,
    /// so the coach cannot throw the player's recording away.
    pub host_records: bool,
    /// A path built on a detached copy, to be taken over by [`attach_study`].
    built_path: Option<Arc<Path>>,
}

/// The program on the machine (host-side identity, #132 fingerprint) and the
/// agent's memory of it, kept in a file per game.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Game {
    pub fingerprint: String,
    pub name: String,
    /// The memory file (`<dir>/<fingerprint>.json`).
    pub path: std::path::PathBuf,
    pub memory: Memory,
}

/// What the agent keeps about one game between sessions.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Memory {
    /// The coach's notes: RAM map, how the game works, what worked.
    pub notes: String,
    /// The last rule set (applied when the game starts again).
    pub rules: String,
    /// The coach's score expression for practice runs.
    pub score: String,
    /// The coach's lives expression (falls on every lost life): default for
    /// `deaths`, and the host reports each fall to the coach.
    pub lives: String,
    /// The player's way through the game ([`Path::to_text`]) for `follow` rules.
    pub path: String,
}

impl Memory {
    pub fn is_empty(&self) -> bool {
        self.notes.is_empty()
            && self.rules.is_empty()
            && self.score.is_empty()
            && self.lives.is_empty()
            && self.path.is_empty()
    }

    fn to_json(&self, g: &Game) -> String {
        let v = serde_json::json!({
            "name": g.name,
            "fingerprint": g.fingerprint,
            "notes": self.notes,
            "rules": self.rules,
            "score": self.score,
            "lives": self.lives,
            "path": self.path,
        });
        serde_json::to_string_pretty(&v).expect("json") + "\n"
    }

    fn from_json(s: &str) -> Memory {
        let v: Value = serde_json::from_str(s).unwrap_or(Value::Null);
        let f = |k: &str| v.get(k).and_then(Value::as_str).unwrap_or("").to_string();
        Memory {
            notes: f("notes"),
            rules: f("rules"),
            score: f("score"),
            lives: f("lives"),
            path: f("path"),
        }
    }
}

impl Game {
    /// The game with its memory from `dir` (empty when there is none yet).
    pub fn load(dir: &std::path::Path, fingerprint: &str, name: &str) -> Game {
        let path = dir.join(format!("{fingerprint}.json"));
        let memory = std::fs::read_to_string(&path)
            .map(|s| Memory::from_json(&s))
            .unwrap_or_default();
        Game {
            fingerprint: fingerprint.into(),
            name: name.into(),
            path,
            memory,
        }
    }

    pub fn save(&self) -> Result<(), String> {
        if let Some(d) = self.path.parent() {
            std::fs::create_dir_all(d).map_err(|e| e.to_string())?;
        }
        std::fs::write(&self.path, self.memory.to_json(self))
            .map_err(|e| format!("{}: {e}", self.path.display()))
    }

    /// Forget everything learned about the game (deletes the file).
    pub fn forget(&mut self) {
        self.memory = Memory::default();
        let _ = std::fs::remove_file(&self.path);
    }
}

impl Default for Session {
    fn default() -> Self {
        Session {
            rec: None,
            study: None,
            reflexes: Reflexes::default(),
            note: None,
            cores: default_cores(),
            game: None,
            host_records: false,
            built_path: None,
        }
    }
}

/// Half the host's cores, at least 1, at most 4 (the player's game keeps priority).
pub fn default_cores() -> usize {
    std::thread::available_parallelism()
        .map(|n| (n.get() / 2).clamp(1, 4))
        .unwrap_or(1)
}

impl Session {
    pub fn recording(&self) -> bool {
        self.rec.is_some()
    }

    /// Start a new recording at the machine's current state (drops the old one).
    pub fn start_recording(&mut self, m: &C64) {
        self.rec = Some(Recording::start(m));
        self.study = None;
    }

    /// Note the machine's input (after every outside input change, before running).
    /// A machine that went back in time (state load, rewind) restarts the recording.
    pub fn observe(&mut self, m: &C64) {
        if let Some(rec) = &mut self.rec
            && !rec.observe_with(m, Some(&self.reflexes))
        {
            self.restart(m, "the machine was replaced (state load or rewind)");
        }
    }

    /// The machine changed outside its input (`why`): the recording cannot replay
    /// across that, so a new one starts here.
    pub fn restart(&mut self, m: &C64, why: &str) {
        if self.rec.is_some() {
            self.start_recording(m);
            self.note = Some(format!("recording restarted: {why}"));
        }
    }

    /// Note who controls the input from now on.
    pub fn set_control(&mut self, m: &C64, agent: bool) {
        if let Some(rec) = &mut self.rec {
            // Control before this cycle: handing back and forth within one cycle
            // (consecutive `play` calls) is no change.
            let was = rec.agent_at(m.cpu.cycles.saturating_sub(1));
            rec.set_control(m, agent);
            if agent && !was {
                rec.mark_reflexes(m, &self.reflexes);
            }
        }
    }

    /// The rules changed: the recording notes their state (at the last observed
    /// cycle when no machine is at hand), so replays continue with them.
    fn mark_rules(&mut self, m: Option<&C64>) {
        if let Some(rec) = &mut self.rec {
            match m {
                Some(m) => rec.mark_reflexes(m, &self.reflexes),
                None => rec.mark_reflexes_at(rec.end_cycle(), &self.reflexes),
            }
        }
    }

    /// A new game is on the machine (`None` = unknown program): its remembered
    /// rules replace the current ones. Returns whether there was a memory.
    pub fn set_game(&mut self, game: Option<Game>) -> bool {
        let known = game.as_ref().is_some_and(|g| !g.memory.is_empty());
        let mut rules = game
            .as_ref()
            .and_then(|g| RuleSet::parse(&g.memory.rules).ok())
            .unwrap_or_default();
        rules.path = game
            .as_ref()
            .filter(|g| !g.memory.path.is_empty())
            .and_then(|g| Path::parse(&g.memory.path).ok())
            .map(Arc::new);
        self.reflexes.set_rules(rules);
        self.mark_rules(None);
        self.game = game;
        known
    }

    /// Play `path` with the `follow` rules from now on and remember it.
    fn use_path(&mut self, path: Arc<Path>) {
        let mut set = self.reflexes.rules().clone();
        set.path = Some(path.clone());
        self.reflexes.set_rules(set);
        self.mark_rules(None);
        if let Some(g) = &mut self.game {
            g.memory.path = path.to_text();
        }
        self.save_memory();
    }

    /// The way `follow` rules play.
    pub fn path(&self) -> Option<Arc<Path>> {
        self.reflexes.rules().path.clone()
    }

    /// Save the memory (if a game is known); errors go into the status note.
    fn save_memory(&mut self) {
        if let Some(g) = &self.game
            && let Err(e) = g.save()
        {
            self.note = Some(format!("memory not saved: {e}"));
        }
    }

    /// A copy for answering [`OFFLINE_ACTIONS`] elsewhere: the recording so far,
    /// the rules and the study (moved out – give it back with
    /// [`attach_study`](Self::attach_study)).
    pub fn detach(&mut self) -> Session {
        Session {
            rec: self.rec.clone(),
            study: self.study.take(),
            reflexes: self.reflexes.clone(),
            note: None,
            cores: self.cores,
            game: self.game.clone(),
            host_records: true,
            built_path: None,
        }
    }

    /// Take a study back from a detached copy (kept only if it belongs to the
    /// current recording and no newer one was made meanwhile), and a path built
    /// there.
    pub fn attach_study(&mut self, from: Session) {
        if let Some(p) = from.built_path.clone() {
            self.use_path(p);
        }
        if let (Some(st), Some(rec), Some(old)) = (from.study, &self.rec, &from.rec)
            && self.study.is_none()
            && rec.start_cycle() == old.start_cycle()
        {
            self.study = Some(st);
        }
    }

    /// The study, caught up with the recording.
    fn study(&mut self) -> Result<(&Study, &Recording), String> {
        let rec = self
            .rec
            .as_ref()
            .ok_or("not recording – start with action 'record'")?;
        let st = self.study.get_or_insert_with(|| Study::new(rec));
        st.update(rec);
        if st.frames().is_empty() {
            return Err("nothing recorded yet – let the game run first".into());
        }
        Ok((st, rec))
    }

    /// Run `frames` frames with the rules in control (recorded as agent play).
    pub fn play(&mut self, m: &mut C64, frames: u64) {
        self.observe(m);
        self.set_control(m, true);
        let end = m.bus.vic.frame + frames;
        while m.bus.vic.frame < end {
            match &mut self.rec {
                Some(rec) => self.reflexes.run_recorded(m, 1, rec),
                None => self.reflexes.run(m, 1),
            }
        }
        self.set_control(m, false);
        // The reflexes leave their last output on the inputs: release it, so the
        // player starts from a neutral stick.
        m.bus.input.joy1 = 0;
        m.bus.input.joy2 = 0;
        m.bus.input.matrix = [0; 8];
        self.observe(m);
    }
}

/// `f` over `items` on up to `cores` threads; results in item order.
pub fn par_map<T: Sync, R: Send>(items: &[T], cores: usize, f: impl Fn(&T) -> R + Sync) -> Vec<R> {
    let next = AtomicUsize::new(0);
    let mut out: Vec<Option<R>> = (0..items.len()).map(|_| None).collect();
    let chunks: Vec<Vec<(usize, R)>> = std::thread::scope(|s| {
        let workers: Vec<_> = (0..cores.clamp(1, items.len().max(1)))
            .map(|_| {
                s.spawn(|| {
                    let mut done = Vec::new();
                    loop {
                        let j = next.fetch_add(1, Ordering::Relaxed);
                        if j >= items.len() {
                            break;
                        }
                        done.push((j, f(&items[j])));
                    }
                    done
                })
            })
            .collect();
        workers
            .into_iter()
            .map(|w| w.join().expect("agent worker"))
            .collect()
    });
    for (j, r) in chunks.into_iter().flatten() {
        out[j] = Some(r);
    }
    out.into_iter().map(|r| r.expect("every job ran")).collect()
}

/// Run every variant from every start under `trial` on up to `cores` threads; a
/// start may carry the rules' state there (they play on from it).
/// `result[v][s]` = variant v from start s; independent of the thread count.
pub fn practice(
    starts: &[(C64, Option<Reflexes>)],
    variants: &[RuleSet],
    trial: &Trial,
    cores: usize,
) -> Vec<Vec<Outcome>> {
    let jobs: Vec<(usize, usize)> = (0..variants.len())
        .flat_map(|v| (0..starts.len()).map(move |st| (v, st)))
        .collect();
    let res = par_map(&jobs, cores, |&(v, st)| {
        play_from(&starts[st].0, starts[st].1.as_ref(), &variants[v], trial)
    });
    res.chunks(starts.len().max(1))
        .map(<[Outcome]>::to_vec)
        .collect()
}

fn get_u64(a: &Value, k: &str) -> Result<Option<u64>, String> {
    match a.get(k) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Number(n)) => n
            .as_u64()
            .map(Some)
            .ok_or_else(|| format!("{k}: expected a whole number")),
        Some(Value::String(s)) => parse_number(s)
            .and_then(|n| u64::try_from(n).ok())
            .map(Some)
            .ok_or_else(|| format!("{k}: bad number '{s}'")),
        Some(v) => Err(format!("{k}: expected a number, got {v}")),
    }
}

fn get_str<'a>(a: &'a Value, k: &str) -> Option<&'a str> {
    a.get(k).and_then(Value::as_str)
}

fn port_arg(a: &Value) -> Result<usize, String> {
    match get_u64(a, "port")?.unwrap_or(2) {
        p @ 1..=2 => Ok(p as usize - 1),
        p => Err(format!("port must be 1 or 2, got {p}")),
    }
}

fn secs(frames: usize) -> String {
    format!("{:.1} s", frames as f64 / FPS)
}

/// The MCP tool `agent`.
pub fn tool(s: &mut Session, m: &mut C64, a: &Value) -> Result<String, String> {
    let action = get_str(a, "action").unwrap_or("status");
    if s.host_records && matches!(action, "record" | "record_stop") {
        return Err("badline records the session itself – nothing to start or stop".into());
    }
    match action {
        "status" => Ok(status(s, m)),
        "record" => {
            s.start_recording(m);
            s.note = None;
            Ok(format!(
                "recording from cycle {} – play (or let the game run), then ask motion/counters/…\n",
                m.cpu.cycles
            ))
        }
        "record_stop" => {
            s.rec = None;
            s.study = None;
            Ok("recording stopped and dropped\n".into())
        }
        "motion" => {
            let top = get_u64(a, "top")?.unwrap_or(5) as usize;
            let agent_too = a.get("agent_too").and_then(Value::as_bool).unwrap_or(false);
            let (st, _) = s.study()?;
            let hits = st.motion(top, agent_too);
            let mut out = format!(
                "bytes that follow a joystick axis ({} frames studied; score: share of pressed frames the byte moved the pressed way minus moves while released; + = right/down increases it):\n",
                st.frames().len()
            );
            if hits.is_empty() {
                out.push_str("  none – the player moved too little, or the game keeps positions outside RAM\n");
            }
            for h in hits {
                out.push_str(&format!(
                    "  ${:04X}  port {} {:<10} lag {} frame(s)  score {:+.2}  range ${:02X}-${:02X}\n",
                    h.addr,
                    h.port + 1,
                    h.axis.name(),
                    h.lag,
                    h.score,
                    h.min,
                    h.max
                ));
            }
            Ok(out)
        }
        "counters" => {
            let top = get_u64(a, "top")?.unwrap_or(10) as usize;
            let max_changes = get_u64(a, "max_changes")?.unwrap_or(20) as u32;
            let (st, _) = s.study()?;
            let c = st.counters(top, max_changes);
            let line = |c: &badline_core::c64::agent::study::Counter| {
                let h: Vec<String> = c
                    .history
                    .iter()
                    .map(|(f, v)| format!("{}:${v:02X}", f))
                    .collect();
                format!(
                    "  ${:04X}  ${:02X} → ${:02X}  events {} (falls {} rises {})  frame:value {}\n",
                    c.addr,
                    c.first,
                    c.last,
                    c.events,
                    c.falls,
                    c.rises,
                    h.join(" ")
                )
            };
            let mut out = format!(
                "counters over {} frames ({}):\nfalling (lives, energy, time):\n",
                st.frames().len(),
                secs(st.frames().len())
            );
            c.falling.iter().for_each(|x| out.push_str(&line(x)));
            out.push_str("rising (score, progress):\n");
            c.rising.iter().for_each(|x| out.push_str(&line(x)));
            Ok(out)
        }
        "timeline" => {
            let addr = get_u64(a, "address")?.ok_or("missing argument: address")? as u16;
            let max = get_u64(a, "max")?.unwrap_or(64) as usize;
            let (st, _) = s.study()?;
            let tl = st.timeline(addr, max);
            let v: Vec<String> = tl.iter().map(|(f, v)| format!("{f}:${v:02X}")).collect();
            Ok(format!(
                "${addr:04X} (frame:value, {} frames studied): {}\n",
                st.frames().len(),
                v.join(" ")
            ))
        }
        "ram" => {
            let addr = get_u64(a, "address")?.ok_or("missing argument: address")? as usize;
            let len = get_u64(a, "length")?.unwrap_or(16).clamp(1, 1024) as usize;
            let (st, _) = s.study()?;
            let last = st.frames().len() - 1;
            let f = (get_u64(a, "frame")?.unwrap_or(last as u64) as usize).min(last);
            let ram = st.ram_at(f);
            let mut out = format!("RAM at frame {f} of {}:\n", last + 1);
            for row in (addr..addr + len).step_by(16) {
                let bytes: Vec<String> = (row..(row + 16).min(addr + len))
                    .map(|x| format!("{:02X}", ram[x & 0xFFFF]))
                    .collect();
                out.push_str(&format!("  ${:04X}: {}\n", row & 0xFFFF, bytes.join(" ")));
            }
            Ok(out)
        }
        "inputs_when" => {
            let cond = Cond::parse(get_str(a, "cond").ok_or("missing argument: cond")?)?;
            if !cond.memory_only() {
                return Err("cond: only memory ([addr]) and numbers here – the study keeps RAM, not registers".into());
            }
            let port = port_arg(a)?;
            let (st, _) = s.study()?;
            let (hist, n) = st.inputs_when(&cond, port);
            let mut out = format!(
                "the player's joystick {} in the {n} frame(s) where {} held:\n",
                port + 1,
                cond.text
            );
            for (bits, k) in hist.iter().take(10) {
                out.push_str(&format!(
                    "  {:<16} {:>5.1} %  ({k} frames)\n",
                    joy_text(*bits),
                    *k as f64 * 100.0 / n.max(1) as f64
                ));
            }
            Ok(out)
        }
        "rules" => Ok(rules_text(&s.reflexes)),
        "set_rules" => {
            let text = get_str(a, "rules").ok_or("missing argument: rules (one rule per line)")?;
            let mut set = RuleSet::parse(text)?;
            set.path = s.path();
            if set.path.is_none() && set.rules.iter().any(|r| r.follow) {
                return Err("no path yet for 'follow' – build one with action path".into());
            }
            s.reflexes.set_rules(set);
            s.mark_rules(Some(m));
            if let Some(g) = &mut s.game {
                g.memory.rules = s.reflexes.rules().to_string();
            }
            s.save_memory();
            Ok(rules_text(&s.reflexes))
        }
        "play" => {
            let frames = get_u64(a, "frames")?.unwrap_or(250).min(50_000);
            s.play(m, frames);
            let mut out = format!("played {frames} frames with the rules\n");
            out.push_str(&rules_text(&s.reflexes));
            out.push_str("screen:\n");
            for l in m.screen_text() {
                out.push_str(&format!("  {}\n", l.trim_end()));
            }
            Ok(out)
        }
        "practice" => practice_tool(s, m, a),
        "path" => path_tool(s, a),
        "search" => search_tool(s, m, a),
        "deaths" => deaths_tool(s, a),
        "watch" => watch_tool(s, a),
        "look" => Err("look returns a picture – call it through the MCP tool".into()),
        "memory" => Ok(memory_text(s)),
        "remember" => {
            let g = s
                .game
                .as_mut()
                .ok_or("no known game on the machine – nothing to remember it by")?;
            let notes = get_str(a, "notes");
            let append = get_str(a, "append");
            let score = get_str(a, "score");
            let lives = get_str(a, "lives");
            let force = a.get("force").and_then(Value::as_bool).unwrap_or(false);
            if notes.is_none() && append.is_none() && score.is_none() && lives.is_none() {
                return Err(
                    "pass append (adds to the notes), notes (replaces them all), score and/or lives"
                        .into(),
                );
            }
            if notes.is_some() && append.is_some() {
                return Err("pass either notes (replaces all) or append (adds), not both".into());
            }
            // Check everything before changing anything.
            if let Some(sc) = score {
                Cond::parse(sc).map_err(|e| format!("score: {e}"))?;
            }
            if let Some(l) = lives {
                let c = Cond::parse(l).map_err(|e| format!("lives: {e}"))?;
                if !c.memory_only() {
                    return Err("lives: only memory ([addr]) and numbers here".into());
                }
            }
            let new_notes = match (notes, append) {
                (Some(n), _) => {
                    let (old, new) = (g.memory.notes.trim().len(), n.trim().len());
                    if !force && old >= 200 && new * 2 < old {
                        return Err(format!(
                            "notes: the new text ({new} bytes) would replace notes of {old} bytes – \
                             notes replaces ALL of them. Use append to add a line, or pass the full \
                             text (force=true if dropping most of it is really meant)"
                        ));
                    }
                    Some(n.trim().to_string())
                }
                (None, Some(add)) => {
                    let old = g.memory.notes.trim_end();
                    Some(if old.is_empty() {
                        add.trim().to_string()
                    } else {
                        format!("{old}\n{}", add.trim())
                    })
                }
                (None, None) => None,
            };
            if let Some(n) = &new_notes
                && n.len() > MAX_NOTES
            {
                return Err(format!(
                    "notes: {} bytes, at most {MAX_NOTES} – keep them short (replace them with a \
                     condensed full text)",
                    n.len()
                ));
            }
            if let Some(sc) = score {
                g.memory.score = sc.trim().to_string();
            }
            if let Some(l) = lives {
                g.memory.lives = l.trim().to_string();
            }
            if let Some(n) = new_notes {
                g.memory.notes = n;
            }
            s.save_memory();
            Ok(memory_text(s))
        }
        _ => Err(format!(
            "unknown action '{action}' (status, record, record_stop, motion, counters, timeline, ram, inputs_when, rules, set_rules, play, practice, path, search, deaths, look, memory, remember)"
        )),
    }
}

/// `changes` on top of `current`: a rule with a current rule's name replaces it in
/// place, the other rules go first (above the current ones, so a new dodge wins).
fn patched(current: &RuleSet, changes: RuleSet) -> RuleSet {
    let mut rules: Vec<_> = changes
        .rules
        .iter()
        .filter(|r| !current.rules.iter().any(|c| c.name == r.name))
        .cloned()
        .collect();
    rules.extend(current.rules.iter().map(|c| {
        changes
            .rules
            .iter()
            .find(|r| r.name == c.name)
            .unwrap_or(c)
            .clone()
    }));
    RuleSet {
        rules,
        path: current.path.clone(),
    }
}

/// Practice speed per thread in frames per second (measured: Galaga 2021, ~790 on
/// a Ryzen laptop, kept low on purpose) and the longest estimated practice call.
const PRACTICE_FPS: f64 = 600.0;
const PRACTICE_MAX_SECS: f64 = 45.0;

/// Frames between the repeated starts of one practice start.
const REPEAT_STEP: usize = 50;

/// Longest notes the agent may keep per game (they go into every first prompt).
pub const MAX_NOTES: usize = 8 * 1024;

fn memory_text(s: &Session) -> String {
    match &s.game {
        None => "game: unknown (no medium identified) – memory off\n".into(),
        Some(g) => {
            let m = &g.memory;
            let mut out = format!("game: {} ({})\n", g.name, g.fingerprint);
            if m.is_empty() {
                out.push_str("memory: empty (first time with this game)\n");
                return out;
            }
            if !m.score.is_empty() {
                out.push_str(&format!("score: {}\n", m.score));
            }
            if !m.lives.is_empty() {
                out.push_str(&format!("lives: {}\n", m.lives));
            }
            out.push_str(&format!(
                "notes:\n{}\n",
                if m.notes.is_empty() {
                    "  (none)"
                } else {
                    &m.notes
                }
            ));
            if !m.rules.is_empty() {
                out.push_str(&format!("rules:\n{}\n", m.rules.trim_end()));
            }
            if let Ok(p) = Path::parse(&m.path) {
                out.push_str(&format!(
                    "path: {} steps, place {} (action path shows it)\n",
                    p.len(),
                    p.place.text
                ));
            }
            out
        }
    }
}

pub fn rules_text(r: &Reflexes) -> String {
    if r.rules().rules.is_empty() {
        return "rules: none\n".into();
    }
    let mut out = String::from("rules (fired = times started):\n");
    for (i, rule) in r.rules().rules.iter().enumerate() {
        out.push_str(&format!("  {rule}   # fired {}\n", r.state()[i].fired));
    }
    if let Some(p) = &r.rules().path {
        out.push_str(&format!(
            "path for follow: {} steps, place {}, at step {}\n",
            p.len(),
            p.place.text,
            r.follow_cursor()
        ));
    }
    out
}

fn status(s: &mut Session, m: &C64) -> String {
    let mut out = String::new();
    if let Some(n) = s.note.take() {
        out.push_str(&format!("{n}\n"));
    }
    match &s.rec {
        Some(rec) => {
            let cycles = m.cpu.cycles.saturating_sub(rec.start_cycle());
            out.push_str(&format!(
                "recording: {:.1} s, {} input changes, {} checkpoints\n",
                cycles as f64 / 985_248.0,
                rec.events().len(),
                rec.checkpoints()
            ));
        }
        None => out.push_str("recording: off\n"),
    }
    if let Some(st) = &s.study {
        out.push_str(&format!(
            "study: {} frames{}\n",
            st.frames().len(),
            if st.truncated() {
                " (log full – later frames not studied)"
            } else {
                ""
            }
        ));
    }
    match &s.game {
        Some(g) => out.push_str(&format!(
            "game: {} – memory {}\n",
            g.name,
            if g.memory.is_empty() {
                "empty"
            } else {
                "kept (action memory)"
            }
        )),
        None => out.push_str("game: unknown – memory off\n"),
    }
    out.push_str(&rules_text(&s.reflexes));
    out.push_str(&format!("practice threads: {}\n", s.cores));
    out
}

/// Action `path`: build the player's way from the recording (with `place`), or
/// describe the current one.
fn path_tool(s: &mut Session, a: &Value) -> Result<String, String> {
    let Some(place) = get_str(a, "place") else {
        return Ok(match s.path() {
            None => "path: none – build one with place (and during/lives/cut)\n".into(),
            Some(p) => path_text(&p, s.reflexes.follow_cursor(), 40),
        });
    };
    let place = Cond::parse(place).map_err(|e| format!("place: {e}"))?;
    let mem = |k: &str| -> Result<Option<Cond>, String> {
        get_str(a, k)
            .map(|t| {
                let c = Cond::parse(t).map_err(|e| format!("{k}: {e}"))?;
                if c.memory_only() {
                    Ok(c)
                } else {
                    Err(format!("{k}: only memory ([addr]) and numbers here"))
                }
            })
            .transpose()
    };
    if !place.memory_only() {
        return Err("place: only memory ([addr]) and numbers here".into());
    }
    let spec = PathSpec {
        during: mem("during")?,
        lives: mem("lives")?,
        cut: get_u64(a, "cut")?.unwrap_or(100) as usize,
        from: get_u64(a, "from")?.unwrap_or(0) as usize,
        to: get_u64(a, "to")?.map(|t| t as usize),
    };
    let port = port_arg(a)?;
    let (st, _) = s.study()?;
    let path = Path::from_study(st, place, port, &spec);
    if path.is_empty() {
        return Err("no player frames left for the path (check during/from/to)".into());
    }
    let path = Arc::new(path);
    s.use_path(path.clone());
    s.built_path = Some(path.clone());
    let mut out = path_text(&path, 0, 40);
    if !s.reflexes.rules().rules.iter().any(|r| r.follow) {
        out.push_str("no rule follows it yet – add one, e.g. 'walk: 1 => follow' (rules above it override it)\n");
    }
    Ok(out)
}

/// The MCP tool `agent` as MCP content: `look` gives a picture, everything else
/// the text of [`tool`].
pub fn tool_content(s: &mut Session, m: &mut C64, a: &Value) -> Result<Value, String> {
    if get_str(a, "action") == Some("look") {
        return look(s, a);
    }
    tool(s, m, a).map(|t| serde_json::json!([{"type":"text","text":t}]))
}

/// Action `look`: the picture of a recorded frame.
fn look(s: &mut Session, a: &Value) -> Result<Value, String> {
    use base64::Engine;
    let (st, rec) = s.study()?;
    let n = st.frames().len();
    let f = (get_u64(a, "frame")?.ok_or("missing argument: frame")? as usize).min(n - 1);
    // The frame is complete at the start of the next one.
    let m = st
        .machine_at(rec, (f + 1).min(n - 1))
        .expect("frame in range");
    let t = m.bus.vic.timing();
    let crop = crate::screenshot::Crop::for_timing("visible", t)?;
    let png = crate::screenshot::png_of(&m.bus.vic.last_frame, t, crop, 1)?;
    let fr = &st.frames()[f];
    let text = format!(
        "frame {f} of {n} ({}), {} played, joystick 2 {}",
        secs(f),
        if fr.agent { "the agent" } else { "the player" },
        joy_text(fr.held[1])
    );
    Ok(serde_json::json!([
        {"type":"image","data":base64::engine::general_purpose::STANDARD.encode(&png),"mimeType":"image/png"},
        {"type":"text","text":text}
    ]))
}

/// Action `watch`: replay a stretch of the recording (its inputs, on a copy) under
/// the debugger and report which code reads, writes or runs at an address – the
/// game's own logic behind a byte (what kills, what moves, what scores).
fn watch_tool(s: &mut Session, a: &Value) -> Result<String, String> {
    use badline_core::c64::debug::{Debugger, Kind, Stop};
    use badline_core::machine::Machine;
    let kind = match get_str(a, "kind") {
        None => Kind::Write,
        Some(k) => match Kind::from_name(k) {
            Some(Kind::Raster) | None => {
                return Err(format!("kind '{k}': write, read, access or exec"));
            }
            Some(k) => k,
        },
    };
    let from = get_u64(a, "address")?
        .or(get_u64(a, "from")?)
        .ok_or("missing argument: address (or from/to)")? as u16;
    let to = get_u64(a, "to")?.map_or(from, |t| t as u16);
    let cond = get_str(a, "cond");
    let frames = get_u64(a, "frames")?.unwrap_or(250).clamp(1, 3000) as usize;
    let max = get_u64(a, "max")?.unwrap_or(6).clamp(1, 32) as usize;
    let before = get_u64(a, "before")?.unwrap_or(6).min(40) as usize;
    let (st, rec) = s.study()?;
    let n = st.frames().len();
    if n < 2 {
        return Err("nothing recorded yet".into());
    }
    let f0 = match get_u64(a, "frame")? {
        Some(f) => (f as usize).min(n - 2),
        None => n.saturating_sub(frames + 1),
    };
    let f1 = (f0 + frames).min(n - 1);
    let end = st.frames()[f1].cycle;
    let mut m = st.machine_at(rec, f0).expect("in range");
    let mut dbg = Debugger::new();
    dbg.history_len = before.max(1);
    dbg.stop_on_trap = false;
    dbg.add(kind, from, to, cond)?;
    let frame_of = |cycle: u64| {
        st.frames()
            .partition_point(|fr| fr.cycle <= cycle)
            .saturating_sub(1)
    };
    let events = rec.events();
    let mut next = events.partition_point(|(c, _)| *c <= m.cpu.cycles);
    let range = if from == to {
        format!("${from:04X}")
    } else {
        format!("${from:04X}-${to:04X}")
    };
    let mut out = format!(
        "{} {range}{} in frames {f0}..{f1} (replayed from the recording on a copy):\n",
        kind.name(),
        cond.map(|c| format!(" if {c}")).unwrap_or_default()
    );
    let mut hits = 0;
    let mut sites: std::collections::BTreeMap<u16, usize> = std::collections::BTreeMap::new();
    while m.cpu.cycles < end {
        // Run to the next input change of the recording (or the end), apply it.
        // The debugger stops at instruction boundaries; it hands over a little early
        // and plain ticks reach the event's exact cycle (as the study's replay does –
        // a late input would make the copy play differently). The instruction that
        // straddles an input change is not watched.
        let until = events.get(next).map_or(end, |(c, _)| (*c).min(end));
        if m.cpu.cycles + 16 < until {
            let budget = until - 16 - m.cpu.cycles;
            let stop = dbg.run(&mut m, budget);
            match stop {
                Stop::Limit => {}
                Stop::Jammed => {
                    out.push_str("the CPU jammed\n");
                    break;
                }
                stop => {
                    let pc = match stop {
                        Stop::Exec { pc, .. } | Stop::Mem { pc, .. } => pc,
                        _ => m.cpu.pc,
                    };
                    *sites.entry(pc).or_default() += 1;
                    if hits < max {
                        let f = frame_of(m.cpu.cycles);
                        out.push_str(&format!(
                            "hit {} – frame {f}, raster line {}: {}\n",
                            hits + 1,
                            m.bus.vic.line,
                            stop.describe()
                        ));
                        let h: Vec<_> = dbg.history().rev().take(before).collect();
                        for e in h.iter().rev() {
                            let b = e.bytes;
                            let (text, _) = badline_core::cpu::disasm::disassemble(e.pc, |x| {
                                b[x.wrapping_sub(e.pc) as usize % 3]
                            });
                            out.push_str(&format!(
                                "    ${:04X}  {text:<22} A={:02X} X={:02X} Y={:02X}\n",
                                e.pc, e.a, e.x, e.y
                            ));
                        }
                        let (text, _) =
                            badline_core::cpu::disasm::disassemble(m.cpu.pc, |x| m.peek(x));
                        out.push_str(&format!(
                            "  next ${:04X}  {text}   A={:02X} X={:02X} Y={:02X}\n",
                            m.cpu.pc, m.cpu.a, m.cpu.x, m.cpu.y
                        ));
                    }
                    hits += 1;
                    continue;
                }
            }
        }
        while m.cpu.cycles < until {
            m.tick();
        }
        if let Some((c, snap)) = events.get(next)
            && *c <= m.cpu.cycles
        {
            snap.apply(&mut m);
            next += 1;
        }
    }
    if hits == 0 {
        out.push_str("no hits\n");
    } else {
        let v: Vec<String> = sites
            .iter()
            .map(|(pc, k)| format!("${pc:04X}×{k}"))
            .collect();
        out.push_str(&format!(
            "{hits} hit(s) in all{}; by instruction: {}\n(disassemble around these addresses to read the logic)\n",
            if hits > max { format!(", first {max} shown") } else { String::new() },
            v.join(" ")
        ));
    }
    Ok(out)
}

/// Action `deaths`: every fall of `lives` in the recording, where and how.
fn deaths_tool(s: &mut Session, a: &Value) -> Result<String, String> {
    let lives = Cond::parse(
        get_str(a, "lives")
            .or(s
                .game
                .as_ref()
                .map(|g| g.memory.lives.as_str())
                .filter(|t| !t.is_empty()))
            .ok_or("missing argument: lives (expression; remember one with action remember lives=… to make it the default)")?,
    )?;
    let place = match get_str(a, "place") {
        Some(p) => Some(Cond::parse(p).map_err(|e| format!("place: {e}"))?),
        None => s.path().map(|p| p.place.clone()),
    };
    let before = get_u64(a, "before")?.unwrap_or(100).clamp(10, 1000) as usize;
    let max = get_u64(a, "max")?.unwrap_or(6) as usize;
    let port = port_arg(a)?;
    for c in [Some(&lives), place.as_ref()].into_iter().flatten() {
        if !c.memory_only() {
            return Err(format!("{}: only memory ([addr]) and numbers here", c.text));
        }
    }
    let (st, _) = s.study()?;
    let frames = st.frames();
    // Per frame: lives, place.
    let mut vals: Vec<(i64, i64)> = Vec::with_capacity(frames.len());
    st.walk_ram(|_, ram, _| {
        vals.push((
            lives.value_ram(ram),
            place.as_ref().map_or(0, |p| p.value_ram(ram)),
        ))
    });
    let deaths: Vec<usize> = (1..vals.len())
        .filter(|&i| vals[i].0 < vals[i - 1].0)
        .collect();
    let mut out = format!(
        "{} fall(s) of {} in {} frames ({}){}\n",
        deaths.len(),
        lives.text,
        frames.len(),
        secs(frames.len()),
        place
            .as_ref()
            .map(|p| format!("; place = {}", p.text))
            .unwrap_or_default()
    );
    if let Some(p) = &place {
        // Where it happens (place in the frame before the fall: respawns move it).
        let mut by: std::collections::BTreeMap<i64, (usize, usize)> = Default::default();
        for &d in &deaths {
            let e = by.entry(vals[d - 1].1).or_default();
            if frames[d].agent {
                e.1 += 1;
            } else {
                e.0 += 1;
            }
        }
        let mut v: Vec<_> = by.into_iter().collect();
        v.sort_by_key(|(pl, (h, ag))| (std::cmp::Reverse(h + ag), *pl));
        out.push_str(&format!("by place ({}, before the fall):\n", p.text));
        for (pl, (h, ag)) in v.iter().take(10) {
            out.push_str(&format!(
                "  place {pl}: {} (player {h}, agent {ag})\n",
                h + ag
            ));
        }
    }
    out.push_str(&format!(
        "last {} in detail (inputs on port {} before the fall):\n",
        max.min(deaths.len()),
        port + 1
    ));
    for &d in deaths.iter().rev().take(max).rev() {
        let from = d.saturating_sub(before);
        let mut runs: Vec<String> = Vec::new();
        let mut i = from;
        while i < d {
            let j0 = frames[i].held[port] & 0x1F;
            let mut n = 1;
            while i + n < d && frames[i + n].held[port] & 0x1F == j0 {
                n += 1;
            }
            runs.push(format!("{} {n}", joy_text(j0)));
            i += n;
        }
        out.push_str(&format!(
            "  frame {d} ({}) {}: lives {} → {}{}\n    inputs from frame {from}: {}\n    look: frames {} and {}\n",
            secs(d),
            if frames[d.saturating_sub(1)].agent { "agent" } else { "player" },
            vals[d - 1].0,
            vals[d].0,
            place
                .as_ref()
                .map(|_| format!(", place {} at frame {from} → {} just before", vals[from].1, vals[d - 1].1))
                .unwrap_or_default(),
            runs.join(", "),
            d.saturating_sub(25),
            d.saturating_sub(5)
        ));
    }
    Ok(out)
}

/// Joystick directions as text (`up+right`, `none`/`-` for nothing).
fn parse_joy(t: &str) -> Result<u8, String> {
    use badline_core::c64::input::{JOY_DOWN, JOY_FIRE, JOY_LEFT, JOY_RIGHT, JOY_UP};
    let mut bits = 0;
    for d in t.split('+') {
        bits |= match d.trim().to_ascii_lowercase().as_str() {
            "up" => JOY_UP,
            "down" => JOY_DOWN,
            "left" => JOY_LEFT,
            "right" => JOY_RIGHT,
            "fire" => JOY_FIRE,
            "none" | "-" | "" => 0,
            "rules" => return Ok(RULES),
            d => return Err(format!("unknown direction '{d}'")),
        };
    }
    Ok(bits)
}

fn seq_text(segs: &[Seg]) -> String {
    let v: Vec<String> = segs
        .iter()
        .map(|&(j, n)| {
            if j == RULES {
                format!("rules {n}")
            } else {
                format!("{} {n}", joy_text(j))
            }
        })
        .collect();
    v.join(", ")
}

/// Action `search`: beam search over held moves from a start, the rules playing on
/// afterwards; the best sequence that keeps all lives is appended to the path.
fn search_tool(s: &mut Session, m: &C64, a: &Value) -> Result<String, String> {
    let list = |k: &str| -> Option<Vec<String>> {
        a.get(k).and_then(Value::as_array).map(|v| {
            v.iter()
                .map(|x| match x {
                    Value::String(t) => t.clone(),
                    other => other.to_string(),
                })
                .collect()
        })
    };
    let moves = match list("moves") {
        Some(v) => v.iter().map(|t| parse_joy(t)).collect::<Result<_, _>>()?,
        None => default_moves(),
    };
    let lengths = match list("lengths") {
        Some(v) => v
            .iter()
            .map(|t| {
                t.parse::<u32>()
                    .map_err(|_| format!("lengths: bad frame count '{t}'"))
            })
            .collect::<Result<_, _>>()?,
        None => vec![4, 8, 14, 20, 30, 40],
    };
    let score = get_str(a, "score")
        .or(s
            .game
            .as_ref()
            .map(|g| g.memory.score.as_str())
            .filter(|t| !t.is_empty()))
        .ok_or(
            "missing argument: score (progress expression; the remembered one is the default)",
        )?;
    let search = Search {
        port: port_arg(a)?,
        moves,
        lengths,
        depth: get_u64(a, "depth")?.unwrap_or(3).clamp(1, 6) as usize,
        beam: get_u64(a, "beam")?.unwrap_or(6).clamp(1, 32) as usize,
        after: get_u64(a, "after")?.unwrap_or(150).min(3000),
        score: Cond::parse(score).map_err(|e| format!("score: {e}"))?,
        lives: get_str(a, "lives")
            .map(Cond::parse)
            .transpose()
            .map_err(|e| format!("lives: {e}"))?,
    };
    if search.moves.is_empty() || search.lengths.is_empty() {
        return Err("moves and lengths must not be empty".into());
    }
    let cores = get_u64(a, "cores")?.map_or(s.cores, |c| c as usize).max(1);
    let rules = s.reflexes.rules().clone();
    // Now: the running rules as they are (a follow rule keeps its place); a recorded
    // frame: the rules as they were there (current rules, with the state they had).
    let (root, label) = match get_u64(a, "start")? {
        None => (search.root_with(m, s.reflexes.clone()), "now".to_string()),
        Some(f) => {
            let (st, rec) = s.study()?;
            let f = (f as usize).min(st.frames().len() - 1);
            let (start, r) = st.start_at(rec, f).expect("in range");
            let root = match r {
                Some(mut r) => {
                    r.set_rules(rules.clone());
                    search.root_with(&start, r)
                }
                None => search.root(&start, &rules),
            };
            (root, format!("frame {f}"))
        }
    };
    let t0 = std::time::Instant::now();
    let opts = search.options();
    let mut beam = vec![root.clone()];
    let mut best: Vec<(Vec<Seg>, Verdict)> = Vec::new();
    let mut tried = 0;
    for _ in 0..search.depth {
        let jobs: Vec<(usize, Seg)> = (0..beam.len())
            .flat_map(|b| opts.iter().map(move |&o| (b, o)))
            .collect();
        tried += jobs.len();
        // (sequence, whether it is still alive at its own end, verdict)
        let mut judged: Vec<((usize, Seg), bool, Verdict)> = jobs
            .iter()
            .copied()
            .zip(par_map(&jobs, cores, |&(b, o)| {
                let n = search.extend(&beam[b], o);
                (n.alive, search.judge(&n))
            }))
            .map(|(j, (alive, v))| (j, alive, v))
            .collect();
        judged.sort_by_key(|(_, _, v)| std::cmp::Reverse(v.explore_key()));
        for ((b, o), _, v) in &judged {
            let mut segs = beam[*b].segs.clone();
            segs.push(*o);
            best.push((segs, *v));
        }
        // Go on from the best sequences that are alive at their end (even if the
        // rules die afterwards: a longer sequence may fix that); machines are rebuilt
        // for them only.
        let keep: Vec<(usize, Seg)> = judged
            .iter()
            .filter(|(_, alive, _)| *alive)
            .take(search.beam)
            .map(|(j, _, _)| *j)
            .collect();
        if keep.is_empty() {
            break;
        }
        beam = keep
            .iter()
            .map(|&(b, o)| search.extend(&beam[b], o))
            .filter(|n| n.alive)
            .collect();
        if beam.is_empty() {
            break;
        }
    }
    best.sort_by_key(|(_, v)| std::cmp::Reverse(v.key()));
    // The rules alone, for comparison.
    let plain = search.judge(&root);
    let mut out = format!(
        "searched {tried} sequences from {label} ({:.1} s on {cores} thread(s)); judged after {} frames of your rules by {}{}\n  your rules alone: {}, score {}\n",
        t0.elapsed().as_secs_f64(),
        search.after,
        search.score.text,
        search
            .lives
            .as_ref()
            .map(|l| format!(", a fall of {} = dead", l.text))
            .unwrap_or_default(),
        if plain.alive { "alive" } else { "DEAD" },
        plain.score
    );
    for (segs, v) in best.iter().take(5) {
        out.push_str(&format!(
            "  {}: score {} – {}\n",
            if v.alive { "alive" } else { "DEAD" },
            v.score,
            seq_text(segs)
        ));
    }
    let apply = a.get("apply").and_then(Value::as_bool).unwrap_or(true);
    let better = |v: &Verdict| v.alive && (v.alive, v.score) > (plain.alive, plain.score);
    let Some(path) = s.path() else {
        if apply && best.first().is_some_and(|(_, v)| better(v)) {
            out.push_str("no path to append to – build one with action path, then search again\n");
        }
        return Ok(out);
    };
    if !apply {
        return Ok(out);
    }
    // Check the best candidates the way they will play: appended to the path, the
    // follow rule playing them (it may leave a stretch differently than the forced
    // moves did). The first that still beats the rules alone wins.
    type Cand = (Vec<Seg>, Vec<(i64, u8)>);
    let cands: Vec<Cand> = best
        .iter()
        .filter(|(_, v)| better(v))
        .take(8)
        .map(|(segs, _)| (segs.clone(), search.steps(&root, segs, &path.place)))
        .collect();
    let checked = par_map(&cands, cores, |(segs, steps)| {
        let mut p = (*path).clone();
        p.append(steps);
        let mut set = rules.clone();
        set.path = Some(Arc::new(p));
        search.verify(&root, &set, segs.iter().map(|s| s.1 as u64).sum())
    });
    // It must live through its own stretch and get further than the rules alone; a
    // death after the stretch is the next place to fix.
    let held = |(through, v): &(bool, Verdict)| *through && v.score > plain.score;
    match cands.iter().zip(&checked).find(|(_, c)| held(c)) {
        Some(((segs, steps), (_, v))) => {
            let mut p = (*path).clone();
            p.append(steps);
            let p = Arc::new(p);
            s.use_path(p.clone());
            s.built_path = Some(p);
            let (lo, hi) = (
                steps.iter().map(|x| x.0).min().unwrap_or(0),
                steps.iter().map(|x| x.0).max().unwrap_or(0),
            );
            out.push_str(&format!(
                "appended {} ({} frames, places {lo}..{hi}) to the path – checked as the follow rule plays it: score {}{}\n",
                seq_text(segs),
                steps.len(),
                v.score,
                if v.alive {
                    ", alive".to_string()
                } else {
                    format!(
                        ", but DEAD within {} frames after it with the rules below follow (the next place to fix)",
                        search.after
                    )
                }
            ));
        }
        None if cands.is_empty() => {
            out.push_str("nothing better than your rules alone – path unchanged\n")
        }
        None => {
            let v: Vec<String> = checked
                .iter()
                .map(|(through, v)| {
                    format!(
                        "{} {}",
                        if !through {
                            "dead in its stretch"
                        } else if v.alive {
                            "alive"
                        } else {
                            "dead after it"
                        },
                        v.score
                    )
                })
                .collect();
            out.push_str(&format!(
                "{} candidate(s) beat your rules with forced moves, but none held when played from the path ({}) – path unchanged (try another start, or rules below follow that carry on after it)\n",
                cands.len(),
                v.join(", ")
            ))
        }
    }
    Ok(out)
}

fn path_text(p: &Path, cursor: usize, max: usize) -> String {
    let (n, lo, hi) = p.places();
    let mut out = format!(
        "path: {} steps ({}), port {}, place {} = {lo}..{hi} ({n} distinct), follow cursor at step {cursor}\n",
        p.len(),
        secs(p.len()),
        p.port + 1,
        p.place.text
    );
    let lines = p.summary(max);
    let more = lines.len() == max;
    for l in lines {
        out.push_str(&l);
        out.push('\n');
    }
    if more {
        out.push_str("  …\n");
    }
    out
}

fn practice_tool(s: &mut Session, m: &C64, a: &Value) -> Result<String, String> {
    let current = s.reflexes.rules().clone();
    let patch = a.get("patch").and_then(Value::as_bool).unwrap_or(false);
    let mut warnings = String::new();
    let variants: Vec<RuleSet> = match a.get("variants") {
        Some(Value::Array(v)) => v
            .iter()
            .enumerate()
            .map(|(i, t)| {
                let text = t.as_str().ok_or("variants: strings with rules")?;
                // An empty variant is the current rules (a baseline next to changes).
                if text.trim().is_empty() {
                    return Ok(current.clone());
                }
                let mut v =
                    RuleSet::parse(text).map_err(|e| format!("variant {}: {e}", i + 1))?;
                if patch {
                    v = patched(&current, v);
                } else if !current.rules.is_empty()
                    && v.rules.len() * 2 < current.rules.len()
                    && v.rules.iter().all(|r| current.rules.iter().any(|c| c.name == r.name))
                {
                    warnings.push_str(&format!(
                        "note: variant {} has {} of the current {} rules and plays WITHOUT the others \
                         (a variant is a whole rule set) – pass patch=true to replace only those rules\n",
                        i + 1,
                        v.rules.len(),
                        current.rules.len()
                    ));
                }
                v.path = s.path();
                Ok::<_, String>(v)
            })
            .collect::<Result<_, _>>()?,
        None => vec![current.clone()],
        Some(_) => return Err("variants: an array of rule texts".into()),
    };
    if variants.iter().all(|v| v.rules.is_empty()) {
        return Err("no rules to practise – set_rules first or pass variants".into());
    }
    let trial = Trial {
        frames: get_u64(a, "frames")?.unwrap_or(1500).min(150_000),
        score: Cond::parse(
            get_str(a, "score")
                .or(s
                    .game
                    .as_ref()
                    .map(|g| g.memory.score.as_str())
                    .filter(|t| !t.is_empty()))
                .ok_or(
                    "missing argument: score (expression, e.g. '[$FE] * 1000 + [$FC]' – value at the end minus at the start; remember one with action remember to make it the default)",
                )?,
        )?,
        until: get_str(a, "until").map(Cond::parse).transpose()?,
    };
    let cores = get_u64(a, "cores")?.map_or(s.cores, |c| c as usize).max(1);
    let repeats = get_u64(a, "repeats")?.unwrap_or(1).clamp(1, 8) as usize;
    // Starts: the current machine, or positions from the recorded session.
    let mut labels = Vec::new();
    let mut used: Vec<usize> = Vec::new();
    // Starts outside play (title, boot, a lost life) measure nothing but
    // garbage score bytes: the remembered lives expression keeps them out.
    let lives = s
        .game
        .as_ref()
        .map(|g| g.memory.lives.trim())
        .filter(|l| !l.is_empty())
        .and_then(|l| Cond::parse(l).ok());
    let starts: Vec<(C64, Option<Reflexes>)> = match a.get("starts") {
        None | Some(Value::Null) if repeats == 1 => {
            labels.push("now".to_string());
            vec![(m.clone(), Some(s.reflexes.clone()))]
        }
        v => {
            let (st, rec) = s.study()?;
            let n = st.frames().len();
            if n == 0 {
                return Err("nothing recorded yet to start from".into());
            }
            let base: Vec<usize> = match v {
                // repeats without starts: the latest recorded moments.
                None | Some(Value::Null) => vec![n.saturating_sub(1 + (repeats - 1) * REPEAT_STEP)],
                Some(Value::Number(k)) => {
                    let k = k.as_u64().unwrap_or(1).clamp(1, 32) as usize;
                    (0..k).map(|i| i * n / k).collect()
                }
                Some(Value::Array(fs)) => fs
                    .iter()
                    .map(|f| f.as_u64().map(|f| (f as usize).min(n - 1)))
                    .collect::<Option<_>>()
                    .ok_or("starts: frame numbers")?,
                Some(_) => return Err("starts: a count or an array of frame numbers".into()),
            };
            // Each start once more per repeat, REPEAT_STEP frames later: games are
            // chaotic, one start alone says little about a variant.
            for &f in &base {
                for r in 0..repeats {
                    used.push((f + r * REPEAT_STEP).min(n - 1));
                }
            }
            let mut skipped = Vec::new();
            let mut v = Vec::new();
            for &f in &used {
                let (c, r) = st.start_at(rec, f).expect("frame in range");
                if lives.as_ref().is_some_and(|l| l.value(&c) <= 0) {
                    skipped.push(f);
                    continue;
                }
                labels.push(format!("frame {f}"));
                v.push((c, r));
            }
            used.retain(|f| !skipped.contains(f));
            if !skipped.is_empty() {
                warnings += &format!(
                    "skipped {} start(s) outside play (lives expression 0): frames {:?}\n",
                    skipped.len(),
                    skipped
                );
            }
            if v.is_empty() {
                return Err(format!(
                    "{warnings}no start is in play – pick frames where the game runs"
                ));
            }
            v
        }
    };
    // MCP clients give up on a call after about a minute (the coach saw "operation
    // timed out" and lost the result): refuse what would clearly take longer.
    let runs = (variants.len() * starts.len()) as u64;
    let est = (runs * trial.frames) as f64 / (PRACTICE_FPS * cores.min(runs as usize) as f64);
    if est > PRACTICE_MAX_SECS && !a.get("long").and_then(Value::as_bool).unwrap_or(false) {
        return Err(format!(
            "practice: {} variant(s) × {} start(s) × {} frames would take about {est:.0} s – \
             MCP calls time out after about a minute. Use fewer variants, starts, repeats or \
             frames (about {} runs of {} frames fit), or long=true if your client waits longer",
            variants.len(),
            starts.len(),
            trial.frames,
            ((PRACTICE_MAX_SECS * PRACTICE_FPS * cores as f64) / trial.frames as f64) as u64,
            trial.frames
        ));
    }
    let t0 = std::time::Instant::now();
    let res = practice(&starts, &variants, &trial, cores);
    let mut out = warnings;
    out += &format!(
        "{} variant(s) × {} start(s), {} frames each, score {}{} – {:.1} s on {} thread(s)\n",
        variants.len(),
        starts.len(),
        trial.frames,
        trial.score.text,
        trial
            .until
            .as_ref()
            .map(|u| format!(", until {}", u.text))
            .unwrap_or_default(),
        t0.elapsed().as_secs_f64(),
        cores
    );
    let mut best = (i64::MIN, 0);
    for (v, row) in res.iter().enumerate() {
        let total: i64 = row.iter().map(|o| o.score).sum();
        let mean = total as f64 / row.len() as f64;
        let lo = row.iter().map(|o| o.score).min().unwrap_or(0);
        let hi = row.iter().map(|o| o.score).max().unwrap_or(0);
        let spread = if row.len() > 1 {
            format!(" (min {lo}, max {hi})")
        } else {
            String::new()
        };
        // Head to head against variant 1 on the same starts.
        let vs = if v > 0 && row.len() > 1 {
            let (w, l) = row.iter().zip(&res[0]).fold((0, 0), |(w, l), (a, b)| {
                (
                    w + (a.score > b.score) as u32,
                    l + (a.score < b.score) as u32,
                )
            });
            format!(
                " – vs variant 1: better on {w}, worse on {l} of {} starts",
                row.len()
            )
        } else {
            String::new()
        };
        if total > best.0 {
            best = (total, v);
        }
        let cells: Vec<String> = row
            .iter()
            .zip(&labels)
            .map(|(o, l)| {
                format!(
                    "{l}: {}{}",
                    o.score,
                    if o.ended {
                        format!(" (ended after {})", o.frames)
                    } else {
                        String::new()
                    }
                )
            })
            .collect();
        let presses: u32 = row.iter().map(|o| o.presses).sum();
        let gains: u32 = row.iter().map(|o| o.gains).sum();
        let aim = if presses > 0 {
            format!(
                "  fire pressed {presses}×, score rose {gains}× ({:.0} % – low = shots into nothing)",
                100.0 * gains as f64 / presses as f64
            )
        } else {
            String::new()
        };
        out.push_str(&format!(
            "  variant {}: mean {mean:.1}{spread}{vs}  [{}]{aim}\n",
            v + 1,
            cells.join(", ")
        ));
    }
    if !used.is_empty() {
        let fs: Vec<String> = used.iter().map(usize::to_string).collect();
        out.push_str(&format!(
            "starts (frames): [{}] – pass these as starts (repeats 1) to compare later variants on \
             the same moments; a count spreads over the recording as it is now, so it picks other \
             frames once more is recorded\n",
            fs.join(", ")
        ));
    }
    out.push_str(&format!(
        "best: variant {} (set it with set_rules to play with it)\n",
        best.1 + 1
    ));
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use badline_core::c64::Roms;
    use badline_core::machine::Machine;
    use badline_core::state::Blank;

    /// Port 2 right/left moves $FB once per frame.
    fn game() -> C64 {
        let mut m = C64::new(Roms::blank());
        m.run_cycles(20);
        m.poke(0x00, 0x2F);
        m.poke(0x01, 0x35);
        let code = [
            0x78, 0xAD, 0x12, 0xD0, 0xC9, 0xFA, 0xD0, 0xF9, 0xAD, 0x00, 0xDC, 0x85, 0xFD, 0x29,
            0x04, 0xD0, 0x02, 0xC6, 0xFB, 0xA5, 0xFD, 0x29, 0x08, 0xD0, 0x02, 0xE6, 0xFB, 0xAD,
            0x12, 0xD0, 0xC9, 0xFA, 0xF0, 0xF9, 0x4C, 0x01, 0xC0,
        ];
        m.load(0xC000, &code);
        m.poke(0xFB, 0x80);
        m.cpu.set_pc(0xC000);
        m
    }

    #[test]
    fn practice_is_independent_of_threads() {
        let m = game();
        let starts = vec![
            (m.clone(), None),
            (
                {
                    let mut b = m.clone();
                    b.run_cycles(300_000);
                    b
                },
                None,
            ),
        ];
        let variants: Vec<RuleSet> = ["r: 1 => joy2 right", "l: 1 => joy2 left", "n: 0 => none"]
            .iter()
            .map(|t| RuleSet::parse(t).unwrap())
            .collect();
        let trial = Trial {
            frames: 40,
            score: Cond::parse("[$FB]").unwrap(),
            until: None,
        };
        let one = practice(&starts, &variants, &trial, 1);
        let four = practice(&starts, &variants, &trial, 4);
        assert_eq!(one, four);
        assert_eq!(one[0][0].score, 40);
        assert_eq!(one[1][0].score, -40);
        assert_eq!(one[2][1].score, 0);
    }

    #[test]
    fn tool_records_studies_and_plays() {
        let mut m = game();
        let mut s = Session::default();
        let call = |s: &mut Session, m: &mut C64, v: Value| tool(s, m, &v);
        assert!(call(&mut s, &mut m, serde_json::json!({"action":"motion"})).is_err());
        call(&mut s, &mut m, serde_json::json!({"action":"record"})).unwrap();
        for f in 0..200 {
            m.bus.input.joy2 = if f % 40 < 20 {
                badline_core::c64::input::JOY_RIGHT
            } else {
                badline_core::c64::input::JOY_LEFT
            };
            s.observe(&m);
            m.run_cycles(19_656);
        }
        s.observe(&m);
        let out = call(&mut s, &mut m, serde_json::json!({"action":"motion"})).unwrap();
        assert!(out.contains("$00FB  port 2 horizontal"), "{out}");
        let out = call(
            &mut s,
            &mut m,
            serde_json::json!({"action":"set_rules","rules":"home: [$FB] < $90 => joy2 right"}),
        )
        .unwrap();
        assert!(out.contains("home:"));
        call(
            &mut s,
            &mut m,
            serde_json::json!({"action":"play","frames":100}),
        )
        .unwrap();
        assert!(m.peek(0xFB) >= 0x90 - 1);
        assert_eq!(m.bus.input.joy2, 0, "stick released after play");
        let out = call(
            &mut s,
            &mut m,
            serde_json::json!({"action":"practice","score":"[$FB]","frames":20,"starts":2,
                "variants":["a: 1 => joy2 right","b: 1 => joy2 left"]}),
        )
        .unwrap();
        assert!(out.contains("best: variant 1"), "{out}");
        // Repeats: every start again 50 frames later, frames listed for reuse,
        // head to head against variant 1.
        let out = call(
            &mut s,
            &mut m,
            serde_json::json!({"action":"practice","score":"[$FB]","frames":20,"starts":[0],
                "repeats":2,"variants":["a: 1 => joy2 right","b: 1 => joy2 left"]}),
        )
        .unwrap();
        assert!(out.contains("× 2 start(s)"), "{out}");
        assert!(out.contains("starts (frames): [0, 50]"), "{out}");
        assert!(
            out.contains("vs variant 1: better on 0, worse on 2 of 2"),
            "{out}"
        );
        // Calls that would outlast an MCP client's timeout are refused.
        let e = call(
            &mut s,
            &mut m,
            serde_json::json!({"action":"practice","score":"[$FB]","frames":150000}),
        )
        .unwrap_err();
        assert!(e.contains("time out"), "{e}");
        // "" = the current rules; a partial variant warns, patch replaces by name.
        call(
            &mut s,
            &mut m,
            serde_json::json!({"action":"set_rules","rules":"a: 1 => joy2 right\nb: [$FB] > $F0 => joy2 left\nc: 1 => joy2 fire"}),
        )
        .unwrap();
        let args = |patch: bool| {
            serde_json::json!({"action":"practice","score":"[$FB]","frames":20,"starts":[0],
                "patch":patch,"variants":["","a: 1 => joy2 left"]})
        };
        let out = call(&mut s, &mut m, args(false)).unwrap();
        assert!(
            out.contains("variant 2 has 1 of the current 3 rules"),
            "{out}"
        );
        let out = call(&mut s, &mut m, args(true)).unwrap();
        assert!(!out.contains("WITHOUT"), "{out}");
        assert!(out.contains("best: variant 1"), "{out}");
        let p = patched(
            &RuleSet::parse("a: 1 => joy2 right\nb: 1 => joy2 up").unwrap(),
            RuleSet::parse("n: 1 => joy2 fire\nb: 1 => joy2 down").unwrap(),
        );
        let names: Vec<&str> = p.rules.iter().map(|r| r.name.as_str()).collect();
        assert_eq!(names, ["n", "a", "b"]);
        assert!(p.to_string().contains("b: 1 => joy2 down"), "{p}");
        // Starts outside play (remembered lives expression 0) are skipped.
        let dir = std::env::temp_dir().join(format!("badline-agent-skip-{}", std::process::id()));
        let mut g = Game::load(&dir, "0123012301230123", "Skip");
        let (last, v0, v1) = {
            let (st, rec) = s.study().unwrap();
            let last = st.frames().len() - 1;
            let at = |f| st.machine_at(rec, f).unwrap().peek(0xFB);
            (last, at(0), at(last))
        };
        assert_ne!(v0, v1);
        g.memory.lives = format!("[$FB] == ${v1:02X}");
        s.game = Some(g);
        let out = call(
            &mut s,
            &mut m,
            serde_json::json!({"action":"practice","score":"[$FB]","frames":20,
                "starts":[0, last],"variants":[""]}),
        )
        .unwrap();
        assert!(out.contains("skipped 1 start(s) outside play"), "{out}");
        assert!(out.contains(&format!("starts (frames): [{last}]")), "{out}");
        s.game.as_mut().unwrap().memory.lives = "0".into();
        let e = call(
            &mut s,
            &mut m,
            serde_json::json!({"action":"practice","score":"[$FB]","frames":20,"starts":[0]}),
        )
        .unwrap_err();
        assert!(e.contains("no start is in play"), "{e}");
        s.game = None;
        let _ = std::fs::remove_dir_all(&dir);
        // The agent's play went into the recording as agent frames.
        let out = call(&mut s, &mut m, serde_json::json!({"action":"status"})).unwrap();
        assert!(out.contains("recording:"), "{out}");
    }

    #[test]
    fn path_is_built_followed_and_remembered() {
        use badline_core::c64::input::JOY_RIGHT;
        let dir = std::env::temp_dir().join(format!("badline-agent-path-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut m = game();
        m.poke(0xFB, 0x10);
        let start = m.clone();
        let mut s = Session::default();
        s.set_game(Some(Game::load(&dir, "0123456789abcdef", "Walker")));
        let call = |s: &mut Session, m: &mut C64, v: Value| tool(s, m, &v);
        assert!(
            call(
                &mut s,
                &mut m,
                serde_json::json!({"action":"set_rules","rules":"w: 1 => follow"})
            )
            .is_err(),
            "follow needs a path"
        );
        call(&mut s, &mut m, serde_json::json!({"action":"record"})).unwrap();
        // The player walks right 100 frames, rests 20, walks on.
        for f in 0..200 {
            m.bus.input.joy2 = if (100..120).contains(&f) {
                0
            } else {
                JOY_RIGHT
            };
            s.observe(&m);
            m.run_cycles(19_656);
        }
        s.observe(&m);
        let out = call(
            &mut s,
            &mut m,
            serde_json::json!({"action":"path","place":"[$FB]","port":2}),
        )
        .unwrap();
        assert!(out.contains("no rule follows it yet"), "{out}");
        call(
            &mut s,
            &mut m,
            serde_json::json!({"action":"set_rules","rules":"w: 1 => follow"}),
        )
        .unwrap();
        // From the start the rules walk the same way, resting where the player rested.
        let mut a = start.clone();
        s.reflexes.run_frames(&mut a, 110);
        let x = a.peek(0xFB);
        assert!(
            (0x70..=0x76).contains(&x),
            "rested at the player's place: ${x:02X}"
        );
        // A new session on the same game gets the path back.
        let mut t = Session::default();
        assert!(t.set_game(Some(Game::load(&dir, "0123456789abcdef", "Walker"))));
        assert_eq!(t.path().unwrap().len(), s.path().unwrap().len());
        let out = call(&mut t, &mut m, serde_json::json!({"action":"path"})).unwrap();
        assert!(out.contains("path: ") && out.contains("right"), "{out}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Walk right on port 2 ($FB = place); the pit at $40 costs a life ($FE) and
    /// sends the player back to $10 unless up is held there.
    fn pit_game() -> C64 {
        let mut m = game();
        let code = [
            0x78, 0xAD, 0x12, 0xD0, 0xC9, 0xFA, 0xD0, 0xF9, // wait line $FA
            0xAD, 0x00, 0xDC, 0x85, 0xFD, 0x29, 0x08, 0xD0, 0x02, 0xE6, 0xFB, // right
            0xA5, 0xFB, 0xC9, 0x40, 0xD0, 0x0C, // pit?
            0xA5, 0xFD, 0x29, 0x01, 0xF0, 0x06, // up held: safe
            0xC6, 0xFE, 0xA9, 0x10, 0x85, 0xFB, // lose a life, back to $10
            0xAD, 0x12, 0xD0, 0xC9, 0xFA, 0xF0, 0xF9, 0x4C, 0x01, 0xC0,
        ];
        m.load(0xC000, &code);
        m.poke(0xFB, 0x10);
        m.poke(0xFE, 3);
        m
    }

    #[test]
    fn search_finds_the_jump_and_the_path_keeps_it() {
        use badline_core::c64::input::JOY_RIGHT;
        let mut m = pit_game();
        let start = m.clone();
        let mut s = Session::default();
        let call = |s: &mut Session, m: &mut C64, v: Value| tool(s, m, &v);
        call(&mut s, &mut m, serde_json::json!({"action":"record"})).unwrap();
        // The player only ever walks right and dies at the pit.
        for _ in 0..100 {
            m.bus.input.joy2 = JOY_RIGHT;
            s.observe(&m);
            let f = m.bus.vic.frame;
            while m.bus.vic.frame == f {
                m.tick();
            }
        }
        s.observe(&m);
        assert!(m.peek(0xFE) < 3);
        call(
            &mut s,
            &mut m,
            serde_json::json!({"action":"path","place":"[$FB]"}),
        )
        .unwrap();
        call(
            &mut s,
            &mut m,
            serde_json::json!({"action":"set_rules","rules":"w: 1 => follow"}),
        )
        .unwrap();
        // Where and how the player died.
        let out = call(
            &mut s,
            &mut m,
            serde_json::json!({"action":"deaths","lives":"[$FE]"}),
        )
        .unwrap();
        assert!(out.starts_with("2 fall(s) of [$FE]"), "{out}");
        assert!(out.contains("place 63: 2 (player 2, agent 0)"), "{out}");
        assert!(out.contains("right 4"), "{out}");
        // Which code takes the life: the replayed copy dies the same two times.
        let out = call(
            &mut s,
            &mut m,
            serde_json::json!({"action":"watch","address":"$FE","frame":0,"frames":100}),
        )
        .unwrap();
        assert!(
            out.contains("2 hit(s) in all; by instruction: $C01F×2"),
            "{out}"
        );
        assert!(out.contains("DEC $FE"), "{out}");
        assert!(out.contains("CMP #$40"), "{out}");
        let out = call(
            &mut s,
            &mut m,
            serde_json::json!({"action":"watch","kind":"exec","address":"$C020","frame":0,"frames":100}),
        )
        .unwrap();
        assert!(out.contains("no hits"), "{out}");
        let pic = tool_content(
            &mut s,
            &mut m,
            &serde_json::json!({"action":"look","frame":40}),
        )
        .unwrap();
        assert_eq!(pic[0]["type"], "image");
        assert!(
            pic[1]["text"]
                .as_str()
                .unwrap()
                .contains("the player played")
        );
        let out = call(
            &mut s,
            &mut m,
            serde_json::json!({"action":"search","start":0,"score":"[$FB]","lives":"[$FE]",
                "moves":["right","up+right"],"lengths":[10,20,40],"depth":2,"after":60}),
        )
        .unwrap();
        assert!(out.contains("your rules alone: DEAD"), "{out}");
        assert!(out.contains("appended right 40, up+right 40"), "{out}");
        // From the start, the rules now jump the pit.
        let mut a = start.clone();
        let mut r = s.reflexes.clone();
        r.run_frames(&mut a, 90);
        assert_eq!(a.peek(0xFE), 3, "{out}");
        assert!(a.peek(0xFB) > 0x48, "${:02X}", a.peek(0xFB));
    }

    #[test]
    fn memory_is_kept_per_game() {
        let dir = std::env::temp_dir().join(format!("badline-agent-mem-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut m = game();
        let mut s = Session::default();
        let call = |s: &mut Session, m: &mut C64, v: Value| tool(s, m, &v);
        assert!(
            call(
                &mut s,
                &mut m,
                serde_json::json!({"action":"remember","notes":"x"})
            )
            .is_err()
        );
        assert!(!s.set_game(Some(Game::load(&dir, "00ff00ff00ff00ff", "Test Game"))));
        call(
            &mut s,
            &mut m,
            serde_json::json!({"action":"set_rules","rules":"home: [$FB] < $90 => joy2 right"}),
        )
        .unwrap();
        let out = call(
            &mut s,
            &mut m,
            serde_json::json!({"action":"remember","notes":"$FB = ship X","score":"[$FB]"}),
        )
        .unwrap();
        assert!(
            out.contains("$FB = ship X") && out.contains("score: [$FB]"),
            "{out}"
        );
        assert!(
            call(
                &mut s,
                &mut m,
                serde_json::json!({"action":"remember","score":"[$"})
            )
            .is_err()
        );
        // append adds a line; a replacement that drops most of long notes is refused
        // unless forced; lives is kept and is the default for deaths.
        let long = format!("$FB = ship X\n{}", "detail ".repeat(40));
        call(
            &mut s,
            &mut m,
            serde_json::json!({"action":"remember","notes":long}),
        )
        .unwrap();
        let out = call(
            &mut s,
            &mut m,
            serde_json::json!({"action":"remember","append":"pincers kill","lives":"[$FC]"}),
        )
        .unwrap();
        assert!(
            out.contains("detail \npincers kill") || out.contains("detail\npincers kill"),
            "{out}"
        );
        assert!(out.contains("lives: [$FC]"), "{out}");
        let e = call(
            &mut s,
            &mut m,
            serde_json::json!({"action":"remember","notes":"short"}),
        )
        .unwrap_err();
        assert!(e.contains("append"), "{e}");
        assert!(
            s.game
                .as_ref()
                .unwrap()
                .memory
                .notes
                .ends_with("pincers kill")
        );
        call(
            &mut s,
            &mut m,
            serde_json::json!({"action":"remember","notes":"$FB = ship X","force":true}),
        )
        .unwrap();
        assert!(
            call(
                &mut s,
                &mut m,
                serde_json::json!({"action":"remember","notes":"a","append":"b"})
            )
            .is_err()
        );
        assert!(
            call(
                &mut s,
                &mut m,
                serde_json::json!({"action":"remember","lives":"PC == 3"})
            )
            .is_err()
        );
        // A new session on the same game starts with the remembered rules.
        let mut t = Session::default();
        assert!(t.set_game(Some(Game::load(&dir, "00ff00ff00ff00ff", "Test Game"))));
        assert_eq!(t.reflexes.rules().rules.len(), 1);
        assert_eq!(t.game.as_ref().unwrap().memory.notes, "$FB = ship X");
        // Another game: no rules, empty memory.
        assert!(!t.set_game(Some(Game::load(&dir, "1111111111111111", "Other"))));
        assert!(t.reflexes.rules().rules.is_empty());
        let mut g = Game::load(&dir, "00ff00ff00ff00ff", "Test Game");
        g.forget();
        assert!(
            Game::load(&dir, "00ff00ff00ff00ff", "Test Game")
                .memory
                .is_empty()
        );
        let _ = std::fs::remove_dir_all(&dir);
        // A host-run recording cannot be dropped by the coach.
        t.host_records = true;
        assert!(call(&mut t, &mut m, serde_json::json!({"action":"record_stop"})).is_err());
    }
}
