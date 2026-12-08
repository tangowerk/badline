//! Practice runs (#109, M46 S2): a rule set plays from a start position on a copy of
//! the machine and is scored by the coach's own expressions. Deterministic – the
//! front end spreads trials over threads, results do not depend on it.

use super::super::C64;
use super::super::debug::Cond;
use super::super::input::JOY_FIRE;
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
    /// Fire presses (frames where a joystick's fire went down) …
    pub presses: u32,
    /// … and frames where the score went up: together a rough hit rate.
    pub gains: u32,
}

/// Play `rules` from `start` (copied, no audio) under `trial`.
pub fn play(start: &C64, rules: &RuleSet, trial: &Trial) -> Outcome {
    play_from(start, None, rules, trial)
}

/// [`play`] continuing the rules' state `from` (hold/rest phases, `@n` history –
/// e.g. [`super::Recording::reflexes_at`]): rules that are textually the same keep
/// their state, so the current rules play on exactly as they did there.
pub fn play_from(start: &C64, from: Option<&Reflexes>, rules: &RuleSet, trial: &Trial) -> Outcome {
    let mut m = start.clone();
    if m.audio_rate() != 0 {
        m.set_audio_rate(0);
    }
    let s0 = trial.score.value(&m);
    let mut r = match from {
        Some(r) => {
            let mut r = r.clone();
            r.set_rules(rules.clone());
            r
        }
        None => Reflexes::new(rules.clone()),
    };
    let mut frames = 0;
    let mut ended = false;
    let (mut presses, mut gains) = (0, 0);
    let fire = |m: &C64| (m.bus.input.joy1 | m.bus.input.joy2) & JOY_FIRE != 0;
    let (mut was_fire, mut last) = (fire(&m), s0);
    while frames < trial.frames {
        r.run_frames(&mut m, 1);
        frames += 1;
        let f = fire(&m);
        presses += (f && !was_fire) as u32;
        was_fire = f;
        let s = trial.score.value(&m);
        gains += (s > last) as u32;
        last = s;
        if trial.until.as_ref().is_some_and(|u| u.eval(&m)) {
            ended = true;
            break;
        }
    }
    Outcome {
        score: trial.score.value(&m) - s0,
        frames,
        ended,
        presses,
        gains,
    }
}
