//! Practice runs (#109, M46 S2): a rule set plays from a start position on a copy of
//! the machine and is scored by the coach's own expressions. Deterministic – the
//! front end spreads trials over threads, results do not depend on it.

use super::super::C64;
use super::super::debug::Cond;
use super::{Reflexes, RuleSet};

/// How a trial runs and is judged.
#[derive(Clone, Debug)]
pub struct Trial {
    /// Frames per run (the run stops earlier when `until` holds).
    pub frames: u64,
    /// Score: its value at the end minus its value at the start (e.g.
    /// `[$0400] * 100 + [$0401] - [$0402] * 1000` for score digits minus lives).
    pub score: Cond,
    /// Stop condition checked at every frame start (e.g. game over).
    pub until: Option<Cond>,
}

/// Result of one run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Outcome {
    pub score: i64,
    /// Frames played.
    pub frames: u64,
    /// Stopped by `until`.
    pub ended: bool,
}

/// Play `rules` from `start` (copied, no audio) under `trial`.
pub fn play(start: &C64, rules: &RuleSet, trial: &Trial) -> Outcome {
    let mut m = start.clone();
    if m.audio_rate() != 0 {
        m.set_audio_rate(0);
    }
    let s0 = trial.score.value(&m);
    let mut r = Reflexes::new(rules.clone());
    let mut frames = 0;
    let mut ended = false;
    while frames < trial.frames {
        r.run_frames(&mut m, 1);
        frames += 1;
        if trial.until.as_ref().is_some_and(|u| u.eval(&m)) {
            ended = true;
            break;
        }
    }
    Outcome {
        score: trial.score.value(&m) - s0,
        frames,
        ended,
    }
}
