//! Search for inputs where the rules fail (#109 follow-up): from a start position,
//! try sequences of joystick moves (`up+right` for 14 frames, then `right` for 8, …)
//! on copies of the machine while the rules keep running, then let the rules play on
//! for a while and judge the outcome. A beam search keeps the best few sequences per
//! depth. The winner's frames become path steps ([`Search::steps`]) that a `follow`
//! rule plays from then on.
//!
//! The core does one candidate at a time ([`Search::extend`], [`Search::judge`]);
//! the front end spreads them over threads. Deterministic like everything here.

use super::super::C64;
use super::super::debug::Cond;
use super::super::input::{JOY_FIRE, JOY_LEFT, JOY_RIGHT, JOY_UP};
use super::{Reflexes, RuleSet};

/// A move held for some frames: `(joystick bits, frames)`; [`RULES`] = the rules
/// play these frames themselves (wait for the right moment).
pub type Seg = (u8, u32);

/// The "move" that leaves the joystick to the rules.
pub const RULES: u8 = 0xFF;

/// What to search and how to judge it.
#[derive(Clone, Debug)]
pub struct Search {
    /// Port the moves are for (0 = port 1, 1 = port 2).
    pub port: usize,
    /// Joystick moves to try.
    pub moves: Vec<u8>,
    /// How long each move may be held (frames).
    pub lengths: Vec<u32>,
    /// Moves per sequence.
    pub depth: usize,
    /// Sequences kept per depth.
    pub beam: usize,
    /// Frames the rules play alone after a sequence before it is judged.
    pub after: u64,
    /// Progress: higher is better (value at the end minus at the start).
    pub score: Cond,
    /// Lives (or energy): a fall ends the candidate as failed.
    pub lives: Option<Cond>,
}

/// The default moves for a platform or action game.
pub fn default_moves() -> Vec<u8> {
    vec![
        RULES,
        JOY_RIGHT,
        JOY_RIGHT | JOY_UP,
        0,
        JOY_UP,
        JOY_LEFT,
        JOY_LEFT | JOY_UP,
        JOY_RIGHT | JOY_FIRE,
    ]
}

/// The outcome of a candidate: alive beats dead, then higher score, then fewer
/// frames of forced input.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Verdict {
    pub alive: bool,
    pub score: i64,
    pub frames: u32,
}

impl Verdict {
    /// Sort key for the result: larger is better (shorter sequences win ties).
    pub fn key(&self) -> (bool, i64, std::cmp::Reverse<u32>) {
        (self.alive, self.score, std::cmp::Reverse(self.frames))
    }

    /// Sort key for going on: at an obstacle most sequences tie on progress, and
    /// the way past often needs a long wait first – longer sequences reach further
    /// in time, so they win ties here.
    pub fn explore_key(&self) -> (bool, i64, u32) {
        (self.alive, self.score, self.frames)
    }
}

/// A sequence played so far, with the machine after it.
#[derive(Clone)]
pub struct Node {
    pub segs: Vec<Seg>,
    m: Box<C64>,
    r: Reflexes,
    lives0: i64,
    score0: i64,
    pub alive: bool,
}

impl Search {
    /// The empty sequence at `start` (copied, no audio), the rules starting fresh.
    pub fn root(&self, start: &C64, rules: &RuleSet) -> Node {
        self.root_with(start, Reflexes::new(rules.clone()))
    }

    /// The empty sequence at `start` with rules that are already running there (a
    /// `follow` rule keeps its place in the path – the result then carries over to
    /// the real run exactly).
    pub fn root_with(&self, start: &C64, mut r: Reflexes) -> Node {
        r.force_joy = None;
        let mut m = Box::new(start.clone());
        if m.audio_rate() != 0 {
            m.set_audio_rate(0);
        }
        Node {
            segs: Vec::new(),
            lives0: self.lives.as_ref().map_or(0, |l| l.value(&m)),
            score0: self.score.value(&m),
            m,
            r,
            alive: true,
        }
    }

    /// Every next move to try after `n`.
    pub fn options(&self) -> Vec<Seg> {
        self.moves
            .iter()
            .flat_map(|&j| self.lengths.iter().map(move |&l| (j, l)))
            .collect()
    }

    fn lost(&self, n: &Node) -> bool {
        self.lives
            .as_ref()
            .is_some_and(|l| l.value(&n.m) < n.lives0)
    }

    /// `n` with one more move played (stops early when a life is lost).
    pub fn extend(&self, n: &Node, seg: Seg) -> Node {
        let mut c = n.clone();
        c.segs.push(seg);
        c.r.force_joy = (seg.0 != RULES).then_some((self.port, seg.0));
        for _ in 0..seg.1 {
            c.r.run_frames(&mut c.m, 1);
            if self.lost(&c) {
                c.alive = false;
                break;
            }
        }
        c.r.force_joy = None;
        c
    }

    /// Let the rules play on from `n` and judge.
    pub fn judge(&self, n: &Node) -> Verdict {
        let frames = n.segs.iter().map(|s| s.1).sum();
        let mut c = n.clone();
        let mut alive = c.alive;
        if alive {
            for _ in 0..self.after {
                c.r.run_frames(&mut c.m, 1);
                if self.lost(&c) {
                    alive = false;
                    break;
                }
            }
        }
        Verdict {
            alive,
            score: self.score.value(&c.m) - c.score0,
            frames,
        }
    }

    /// Judge `rules` (normally with the candidate's steps appended to their path)
    /// from `root`, nothing forced – how the candidate will really play: whether it
    /// lives through its own `stretch` frames, then the verdict after `after` more.
    pub fn verify(&self, root: &Node, rules: &RuleSet, stretch: u64) -> (bool, Verdict) {
        let mut n = root.clone();
        n.r = Reflexes::new(rules.clone());
        for _ in 0..stretch {
            n.r.run_frames(&mut n.m, 1);
            if self.lost(&n) {
                n.alive = false;
                let v = Verdict {
                    alive: false,
                    score: self.score.value(&n.m) - n.score0,
                    frames: 0,
                };
                return (false, v);
            }
        }
        let mut v = self.judge(&n);
        v.frames = 0;
        (true, v)
    }

    /// The frames of `segs` from `root` as path steps `(place, joystick)`.
    pub fn steps(&self, root: &Node, segs: &[Seg], place: &Cond) -> Vec<(i64, u8)> {
        let mut n = root.clone();
        let mut out = Vec::new();
        for &(joy, frames) in segs {
            n.r.force_joy = (joy != RULES).then_some((self.port, joy));
            for _ in 0..frames {
                let at = place.value(&n.m);
                n.r.run_frames(&mut n.m, 1);
                // What was pressed this frame (the rules' output for RULES).
                out.push((at, n.r.output().joy[self.port] & 0x1F));
            }
        }
        out
    }
}
