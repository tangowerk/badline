//! What a recorded session tells about the game (#109, M46 S2).
//!
//! [`Study`] replays a [`Recording`] once and keeps, per frame, the inputs, who was in
//! control and the RAM bytes that changed since the previous frame (plus a full RAM
//! image every [`KEYFRAME`] frames). Every question the coach asks is then answered
//! from that log without emulating again:
//!
//! - [`Study::motion`]: RAM bytes that move with a joystick axis (player position),
//! - [`Study::counters`]: bytes that only fall now and then (lives, energy, time) or
//!   only rise (score, progress),
//! - [`Study::timeline`] / [`Study::ram_at`]: a byte's history, RAM at a frame,
//! - [`Study::inputs_when`]: what the player did in frames where a condition held.
//!
//! Memory: 4 bytes per changed byte per frame. The log stops growing at
//! [`MAX_CHANGES`] (≈ 20-60 min of typical play); [`Study::truncated`] says so.
//!
//! The RAM seen here is the plain 64 KiB RAM (`C64Bus::ram`), not the CPU view: under
//! ROM or I/O it is what the program wrote there.

use super::super::C64;
use super::super::debug::Cond;
use super::super::input::{JOY_DOWN, JOY_FIRE, JOY_LEFT, JOY_RIGHT, JOY_UP};
use super::{Recording, Replayer};

/// A full RAM image is kept every this many frames (seek cost: at most this many
/// frames of change log).
pub const KEYFRAME: usize = 256;
/// Change log cap (4 bytes each).
pub const MAX_CHANGES: usize = 16 << 20;
/// Longest reaction delay searched by [`Study::motion`], in frames.
pub const MAX_LAG: usize = 4;

const RAM: usize = 0x10000;

/// One studied frame: the state at its first cycle.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Frame {
    pub cycle: u64,
    pub joy: [u8; 2],
    /// Joystick input held longest during the frame (a player changes it anywhere in
    /// a frame; the game reads it at its own time). Equals `joy` for the last frame
    /// until the next one is studied.
    pub held: [u8; 2],
    pub matrix: [u8; 8],
    pub agent: bool,
    /// First entry of this frame's changes in the log (changes since the previous
    /// frame).
    first_change: u32,
}

/// A joystick axis.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Axis {
    Horizontal,
    Vertical,
}

impl Axis {
    /// -1, 0, +1 for left/up, none, right/down.
    fn of(self, joy: u8) -> i32 {
        let (neg, pos) = match self {
            Axis::Horizontal => (JOY_LEFT, JOY_RIGHT),
            Axis::Vertical => (JOY_UP, JOY_DOWN),
        };
        (joy & pos != 0) as i32 - (joy & neg != 0) as i32
    }

    pub fn name(self) -> &'static str {
        match self {
            Axis::Horizontal => "horizontal",
            Axis::Vertical => "vertical",
        }
    }
}

/// A byte that follows a joystick axis.
#[derive(Clone, Debug, PartialEq)]
pub struct MotionHit {
    pub addr: u16,
    /// 0 = port 1, 1 = port 2.
    pub port: usize,
    pub axis: Axis,
    /// Frames between the input and the move.
    pub lag: usize,
    /// -1..1: share of pressed frames where the byte moved the pressed way (positive:
    /// right/down increases it), minus the share of unpressed frames where it moved.
    pub score: f64,
    pub min: u8,
    pub max: u8,
}

/// A byte that only falls or only rises, now and then.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Counter {
    pub addr: u16,
    pub falls: u32,
    pub rises: u32,
    /// Separate events: runs of changes in consecutive frames count once (a score
    /// rises in events, an animation in one long run).
    pub events: u32,
    /// First changes: (frame, new value).
    pub history: Vec<(usize, u8)>,
    pub first: u8,
    pub last: u8,
}

/// Counters split by direction.
#[derive(Clone, Debug, Default)]
pub struct Counters {
    /// Mostly falling, few changes: lives, energy, time left.
    pub falling: Vec<Counter>,
    /// Only rising: score, progress, level.
    pub rising: Vec<Counter>,
}

/// The study of one recording.
#[derive(Clone)]
pub struct Study {
    replay: Replayer,
    ram0: Box<[u8]>,
    ram: Box<[u8]>,
    frames: Vec<Frame>,
    /// `addr << 8 | value`.
    changes: Vec<u32>,
    keyframes: Vec<Box<[u8]>>,
    truncated: bool,
}

impl Study {
    /// Start studying `rec` (nothing is replayed yet – call [`update`](Self::update)).
    pub fn new(rec: &Recording) -> Study {
        let replay = Replayer::new(rec);
        let ram: Box<[u8]> = rec.start_machine().bus.ram.to_vec().into_boxed_slice();
        Study {
            replay,
            ram0: ram.clone(),
            ram,
            frames: Vec::new(),
            changes: Vec::new(),
            keyframes: Vec::new(),
            truncated: false,
        }
    }

    /// Catch up with the recording (it may have grown since the last call). Returns
    /// the number of new frames.
    pub fn update(&mut self, rec: &Recording) -> usize {
        let before = self.frames.len();
        while !self.truncated && self.replay.next_frame(rec) {
            let m = self.replay.machine().expect("stepped");
            let first_change = self.changes.len() as u32;
            for (a, (old, &new)) in self.ram.iter_mut().zip(m.bus.ram.iter()).enumerate() {
                if *old != new {
                    *old = new;
                    self.changes.push((a as u32) << 8 | new as u32);
                }
            }
            let i = m.bus.input.clone();
            let cycle = m.cpu.cycles;
            if let Some(prev) = self.frames.last_mut() {
                prev.held = held_longest(rec, prev.cycle, cycle, prev.joy);
            }
            self.frames.push(Frame {
                cycle,
                joy: [i.joy1, i.joy2],
                held: [i.joy1, i.joy2],
                matrix: i.matrix,
                agent: rec.agent_at(m.cpu.cycles),
                first_change,
            });
            if self.frames.len().is_multiple_of(KEYFRAME) {
                self.keyframes.push(self.ram.clone());
            }
            if self.changes.len() >= MAX_CHANGES {
                self.truncated = true;
            }
        }
        self.frames.len() - before
    }

    pub fn frames(&self) -> &[Frame] {
        &self.frames
    }

    /// The change log hit [`MAX_CHANGES`]: later frames are not studied.
    pub fn truncated(&self) -> bool {
        self.truncated
    }

    fn changes_of(&self, f: usize) -> &[u32] {
        let a = self.frames[f].first_change as usize;
        let b = self
            .frames
            .get(f + 1)
            .map_or(self.changes.len(), |n| n.first_change as usize);
        &self.changes[a..b]
    }

    /// RAM at the first cycle of frame `f` (index into [`frames`](Self::frames)).
    pub fn ram_at(&self, f: usize) -> Box<[u8]> {
        let f = f.min(self.frames.len().saturating_sub(1));
        // Keyframe k holds RAM after frame (k+1)·KEYFRAME − 1.
        let k = (f + 1) / KEYFRAME;
        let (mut ram, from) = if k == 0 {
            (self.ram0.clone(), 0)
        } else {
            (self.keyframes[k - 1].clone(), k * KEYFRAME)
        };
        for g in from..=f {
            if g >= self.frames.len() {
                break;
            }
            for &c in self.changes_of(g) {
                ram[(c >> 8) as usize] = c as u8;
            }
        }
        ram
    }

    /// Walk the frames with the RAM at each frame's start: `f(index, ram, frame)`.
    pub fn walk_ram(&self, mut f: impl FnMut(usize, &[u8], &Frame)) {
        self.walk(|i, ram, fr, _| f(i, ram, fr));
    }

    /// Walk the frames with the RAM at each frame's start: `f(index, ram, frame)`.
    fn walk(&self, mut f: impl FnMut(usize, &[u8], &Frame, &[u32])) {
        let mut ram = self.ram0.clone();
        for (i, fr) in self.frames.iter().enumerate() {
            let ch = self.changes_of(i);
            for &c in ch {
                ram[(c >> 8) as usize] = c as u8;
            }
            f(i, &ram, fr, ch);
        }
    }

    /// Bytes that move with a joystick axis, best first (at most `top` per port and
    /// axis, only axes the player pressed in at least 10 frames). Frames where the
    /// agent was in control count only with `agent_too`.
    pub fn motion(&self, top: usize, agent_too: bool) -> Vec<MotionHit> {
        let mut out = Vec::new();
        for port in 0..2 {
            for axis in [Axis::Horizontal, Axis::Vertical] {
                let input: Vec<i32> = self
                    .frames
                    .iter()
                    .map(|f| {
                        if f.agent && !agent_too {
                            i32::MIN
                        } else {
                            axis.of(f.joy[port])
                        }
                    })
                    .collect();
                let pressed = input.iter().filter(|&&h| h != 0 && h != i32::MIN).count();
                let idle = input.iter().filter(|&&h| h == 0).count();
                if pressed < 10 {
                    continue;
                }
                // with[a·LAG + l]: Σ input·sign(move); idle_moves: moves while unpressed.
                let mut with = vec![0i32; RAM * MAX_LAG];
                let mut idle_moves = vec![0u32; RAM * MAX_LAG];
                let mut min = vec![u8::MAX; RAM];
                let mut max = vec![0u8; RAM];
                let mut prev = self.ram0.clone();
                for (t, _) in self.frames.iter().enumerate() {
                    for &c in self.changes_of(t) {
                        let a = (c >> 8) as usize;
                        let new = c as u8;
                        let d = new.wrapping_sub(prev[a]) as i8;
                        prev[a] = new;
                        min[a] = min[a].min(new);
                        max[a] = max[a].max(new);
                        // Moves of more than a few pixels are jumps (screen wrap, respawn).
                        if d == 0 || d.unsigned_abs() > 16 {
                            continue;
                        }
                        let s = d.signum() as i32;
                        for l in 1..=MAX_LAG {
                            let Some(&h) = t.checked_sub(l).and_then(|f| input.get(f)) else {
                                continue;
                            };
                            if h == i32::MIN {
                                continue;
                            }
                            if h != 0 {
                                with[a * MAX_LAG + l - 1] += h * s;
                            } else {
                                idle_moves[a * MAX_LAG + l - 1] += 1;
                            }
                        }
                    }
                }
                let mut hits: Vec<MotionHit> = (0..RAM)
                    .filter_map(|a| {
                        (0..MAX_LAG)
                            .map(|l| {
                                let w = with[a * MAX_LAG + l] as f64 / pressed as f64;
                                let drift = idle_moves[a * MAX_LAG + l] as f64 / idle.max(1) as f64;
                                let score = w.signum() * (w.abs() - drift).max(0.0);
                                (l, score)
                            })
                            .max_by(|x, y| x.1.abs().total_cmp(&y.1.abs()))
                            .filter(|(_, s)| s.abs() >= 0.2)
                            .map(|(l, score)| MotionHit {
                                addr: a as u16,
                                port,
                                axis,
                                lag: l + 1,
                                score,
                                min: min[a],
                                max: max[a],
                            })
                    })
                    .collect();
                hits.sort_by(|x, y| {
                    y.score
                        .abs()
                        .total_cmp(&x.score.abs())
                        .then(x.addr.cmp(&y.addr))
                });
                hits.truncate(top);
                out.extend(hits);
            }
        }
        out
    }

    /// Bytes that change rarely, in one direction, in separate events (changes in
    /// consecutive frames form one event). Falling: falls only (lives, energy, time),
    /// at most `max_changes` changes. Rising: rises only, at least two events, each
    /// event short (score, progress). A single fall to 0 is tolerated in rising bytes
    /// (reset at game start). Most events first; at most `top` each.
    pub fn counters(&self, top: usize, max_changes: u32) -> Counters {
        let mut falls = vec![0u32; RAM];
        let mut rises = vec![0u32; RAM];
        let mut to_zero = vec![0u32; RAM];
        let mut events = vec![0u32; RAM];
        let mut last_frame = vec![usize::MAX; RAM];
        let mut hist: Vec<Vec<(usize, u8)>> = vec![Vec::new(); RAM];
        let mut prev = self.ram0.clone();
        for (t, _) in self.frames.iter().enumerate() {
            for &c in self.changes_of(t) {
                let a = (c >> 8) as usize;
                let new = c as u8;
                if new < prev[a] {
                    falls[a] += 1;
                    if new == 0 {
                        to_zero[a] += 1;
                    }
                } else {
                    rises[a] += 1;
                }
                if last_frame[a] == usize::MAX || last_frame[a] + 1 < t {
                    events[a] += 1;
                }
                last_frame[a] = t;
                if hist[a].len() < 12 {
                    hist[a].push((t, new));
                }
                prev[a] = new;
            }
        }
        let mut out = Counters::default();
        for a in 0..RAM {
            let (f, r, e) = (falls[a], rises[a], events[a]);
            if f + r == 0 {
                continue;
            }
            // Events of at most 3 changes on average: counters step, they don't sweep.
            let short = (f + r) <= e * 3;
            let c = Counter {
                addr: a as u16,
                falls: f,
                rises: r,
                events: e,
                history: std::mem::take(&mut hist[a]),
                first: self.ram0[a],
                last: prev[a],
            };
            if f >= 1 && r == 0 && f <= max_changes && short {
                out.falling.push(c);
            } else if r >= 2 && e >= 2 && short && (f == 0 || f == 1 && to_zero[a] == 1) {
                out.rising.push(c);
            }
        }
        out.falling
            .sort_by_key(|c| (std::cmp::Reverse(c.events), c.last, c.addr));
        out.falling.truncate(top);
        out.rising
            .sort_by_key(|c| (std::cmp::Reverse(c.events), c.addr));
        out.rising.truncate(top);
        out
    }

    /// Changes of the byte at `addr`: (frame, new value), the value at frame 0 first.
    pub fn timeline(&self, addr: u16, max: usize) -> Vec<(usize, u8)> {
        let mut out = vec![(0, self.ram0[addr as usize])];
        for t in 0..self.frames.len() {
            if out.len() >= max {
                break;
            }
            for &c in self.changes_of(t) {
                if (c >> 8) as u16 == addr {
                    if t == 0 {
                        out[0] = (0, c as u8);
                    } else {
                        out.push((t, c as u8));
                    }
                }
            }
        }
        out
    }

    /// The player's joystick input on `port` (0/1) in the frames where `cond` holds
    /// (evaluated on RAM, see [`Cond::value_ram`]): `(input bits, frames)`, most
    /// frequent first, plus the number of matching frames. Agent frames are skipped.
    pub fn inputs_when(&self, cond: &Cond, port: usize) -> (Vec<(u8, usize)>, usize) {
        let mut count = [0usize; 32];
        let mut total = 0;
        self.walk(|_, ram, fr, _| {
            if !fr.agent && cond.value_ram(ram) != 0 {
                count[(fr.joy[port] & 0x1F) as usize] += 1;
                total += 1;
            }
        });
        let mut v: Vec<(u8, usize)> = (0..32u8)
            .map(|b| (b, count[b as usize]))
            .filter(|&(_, n)| n > 0)
            .collect();
        v.sort_by_key(|&(b, n)| (std::cmp::Reverse(n), b));
        (v, total)
    }

    /// The machine at the start of frame `f`, rebuilt from the recording.
    pub fn machine_at(&self, rec: &Recording, f: usize) -> Option<C64> {
        self.frames.get(f).map(|fr| rec.machine_at(fr.cycle))
    }

    /// The machine at frame `f` and the rules' state there
    /// ([`Recording::reflexes_at`]).
    pub fn start_at(&self, rec: &Recording, f: usize) -> Option<(C64, Option<super::Reflexes>)> {
        self.frames.get(f).map(|fr| rec.reflexes_at(fr.cycle))
    }
}

/// Per port, the joystick input held for most cycles in `from..to` (starting with
/// `joy`, changed by the recording's events).
fn held_longest(rec: &Recording, from: u64, to: u64, joy: [u8; 2]) -> [u8; 2] {
    let ev = rec.events();
    let first = ev.partition_point(|(c, _)| *c <= from);
    let mut out = joy;
    for port in 0..2 {
        let mut time = [0u64; 32];
        let (mut cur, mut at) = (joy[port] & 0x1F, from);
        for (c, snap) in ev[first..].iter().take_while(|(c, _)| *c < to) {
            time[cur as usize] += c - at;
            (cur, at) = (snap.joy[port] & 0x1F, *c);
        }
        time[cur as usize] += to - at;
        // Most cycles; ties go to the input the frame started with.
        let best = (0..32u8)
            .max_by_key(|&b| (time[b as usize], b == joy[port] & 0x1F))
            .unwrap_or(0);
        out[port] = best | (joy[port] & !0x1F);
    }
    out
}

/// Joystick bits as text: `left+fire`, `-` for none.
pub fn joy_text(bits: u8) -> String {
    let names = [
        (JOY_UP, "up"),
        (JOY_DOWN, "down"),
        (JOY_LEFT, "left"),
        (JOY_RIGHT, "right"),
        (JOY_FIRE, "fire"),
    ];
    let v: Vec<&str> = names
        .iter()
        .filter(|(b, _)| bits & b != 0)
        .map(|(_, n)| *n)
        .collect();
    if v.is_empty() {
        "-".into()
    } else {
        v.join("+")
    }
}
