//! AI agent session on the host side (#109, M46 S2): the recording of the current
//! play session, its study, the running rule set, practice runs on worker threads and
//! the MCP tool `agent` the coach works with.

use std::sync::atomic::{AtomicUsize, Ordering};

use badline_core::c64::C64;
use badline_core::c64::agent::practice::{Outcome, Trial, play};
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
}

impl Memory {
    pub fn is_empty(&self) -> bool {
        self.notes.is_empty() && self.rules.is_empty() && self.score.is_empty()
    }

    fn to_json(&self, g: &Game) -> String {
        let v = serde_json::json!({
            "name": g.name,
            "fingerprint": g.fingerprint,
            "notes": self.notes,
            "rules": self.rules,
            "score": self.score,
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
            && !rec.observe(m)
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
            rec.set_control(m, agent);
        }
    }

    /// A new game is on the machine (`None` = unknown program): its remembered
    /// rules replace the current ones. Returns whether there was a memory.
    pub fn set_game(&mut self, game: Option<Game>) -> bool {
        let known = game.as_ref().is_some_and(|g| !g.memory.is_empty());
        let rules = game
            .as_ref()
            .and_then(|g| RuleSet::parse(&g.memory.rules).ok())
            .unwrap_or_default();
        self.reflexes.set_rules(rules);
        self.game = game;
        known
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
        }
    }

    /// Take a study back from a detached copy (kept only if it belongs to the
    /// current recording and no newer one was made meanwhile).
    pub fn attach_study(&mut self, from: Session) {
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

/// Run every variant from every start under `trial` on up to `cores` threads.
/// `result[v][s]` = variant v from start s; independent of the thread count.
pub fn practice(
    starts: &[C64],
    variants: &[RuleSet],
    trial: &Trial,
    cores: usize,
) -> Vec<Vec<Outcome>> {
    let jobs = starts.len() * variants.len();
    let next = AtomicUsize::new(0);
    let mut results: Vec<Option<Outcome>> = vec![None; jobs];
    let chunks: Vec<Vec<(usize, Outcome)>> = std::thread::scope(|s| {
        let workers: Vec<_> = (0..cores.clamp(1, jobs.max(1)))
            .map(|_| {
                s.spawn(|| {
                    let mut done = Vec::new();
                    loop {
                        let j = next.fetch_add(1, Ordering::Relaxed);
                        if j >= jobs {
                            break;
                        }
                        let (v, st) = (j / starts.len(), j % starts.len());
                        done.push((j, play(&starts[st], &variants[v], trial)));
                    }
                    done
                })
            })
            .collect();
        workers
            .into_iter()
            .map(|w| w.join().expect("practice worker"))
            .collect()
    });
    for (j, o) in chunks.into_iter().flatten() {
        results[j] = Some(o);
    }
    results
        .chunks(starts.len().max(1))
        .map(|c| c.iter().map(|o| o.expect("every job ran")).collect())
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
            let set = RuleSet::parse(text)?;
            s.reflexes.set_rules(set);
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
        "memory" => Ok(memory_text(s)),
        "remember" => {
            let g = s
                .game
                .as_mut()
                .ok_or("no known game on the machine – nothing to remember it by")?;
            let notes = get_str(a, "notes");
            let score = get_str(a, "score");
            if notes.is_none() && score.is_none() {
                return Err("pass notes (replaces the notes) and/or score".into());
            }
            if let Some(sc) = score {
                Cond::parse(sc).map_err(|e| format!("score: {e}"))?;
                g.memory.score = sc.trim().to_string();
            }
            if let Some(n) = notes {
                if n.len() > MAX_NOTES {
                    return Err(format!(
                        "notes: {} bytes, at most {MAX_NOTES} – keep them short",
                        n.len()
                    ));
                }
                g.memory.notes = n.trim().to_string();
            }
            s.save_memory();
            Ok(memory_text(s))
        }
        _ => Err(format!(
            "unknown action '{action}' (status, record, record_stop, motion, counters, timeline, ram, inputs_when, rules, set_rules, play, practice, memory, remember)"
        )),
    }
}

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

fn practice_tool(s: &mut Session, m: &C64, a: &Value) -> Result<String, String> {
    let variants: Vec<RuleSet> = match a.get("variants") {
        Some(Value::Array(v)) => v
            .iter()
            .enumerate()
            .map(|(i, t)| {
                RuleSet::parse(t.as_str().ok_or("variants: strings with rules")?)
                    .map_err(|e| format!("variant {}: {e}", i + 1))
            })
            .collect::<Result<_, _>>()?,
        None => vec![s.reflexes.rules().clone()],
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
    // Starts: the current machine, or positions from the recorded session.
    let mut labels = Vec::new();
    let starts: Vec<C64> = match a.get("starts") {
        None | Some(Value::Null) => {
            labels.push("now".to_string());
            vec![m.clone()]
        }
        Some(v) => {
            let (st, rec) = s.study()?;
            let n = st.frames().len();
            let frames: Vec<usize> = match v {
                Value::Number(k) => {
                    let k = k.as_u64().unwrap_or(1).clamp(1, 32) as usize;
                    (0..k).map(|i| i * n / k).collect()
                }
                Value::Array(fs) => fs
                    .iter()
                    .map(|f| f.as_u64().map(|f| (f as usize).min(n - 1)))
                    .collect::<Option<_>>()
                    .ok_or("starts: frame numbers")?,
                _ => return Err("starts: a count or an array of frame numbers".into()),
            };
            frames
                .iter()
                .map(|&f| {
                    labels.push(format!("frame {f}"));
                    st.machine_at(rec, f).expect("frame in range")
                })
                .collect()
        }
    };
    let t0 = std::time::Instant::now();
    let res = practice(&starts, &variants, &trial, cores);
    let mut out = format!(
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
        out.push_str(&format!(
            "  variant {}: mean {mean:.1}  [{}]\n",
            v + 1,
            cells.join(", ")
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
        let starts = vec![m.clone(), {
            let mut b = m.clone();
            b.run_cycles(300_000);
            b
        }];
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
        // The agent's play went into the recording as agent frames.
        let out = call(&mut s, &mut m, serde_json::json!({"action":"status"})).unwrap();
        assert!(out.contains("recording:"), "{out}");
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
