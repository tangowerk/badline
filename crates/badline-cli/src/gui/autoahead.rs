//! Automatic run-ahead (#148): measures the running program's input lag at its first
//! input changes and picks the run-ahead frames from it, per title.
//!
//! Each measurement starts from a copy of the machine at the start of the frame the
//! input arrived in ([`LagProbe`]), so it does not depend on the moment of the press.
//! The level is the minimum of the last [`WINDOW`] measurements: too little run-ahead
//! is harmless, too much makes the picture skip, and a title screen that reacts at
//! once drops out of the window once the game itself is played. Only the first
//! [`MAX_SAMPLES`] input changes of a session are measured; a level stored for the
//! title is used until then.

use std::collections::VecDeque;

use badline_core::c64::C64;
use badline_core::c64::lag::{Lag, LagProbe, run_ahead_for};

/// Measurements before a level is used.
pub const MIN_SAMPLES: usize = 3;
/// Measurements the level is taken from (the most recent ones).
pub const WINDOW: usize = 5;
/// Measurements per session and title.
pub const MAX_SAMPLES: usize = 10;

#[derive(Default)]
pub struct AutoAhead {
    probe: Option<LagProbe>,
    /// The machine at the start of the current frame (only while measuring).
    start: Option<Box<C64>>,
    /// Reaction frames of the last measurements.
    samples: VecDeque<u32>,
    taken: usize,
    title: Option<String>,
    /// Level stored for the title (used until measured).
    known: Option<u32>,
}

impl AutoAhead {
    /// Title of the measurements.
    pub fn title(&self) -> Option<&str> {
        self.title.as_deref()
    }

    /// Another program runs: start over, with its stored level if there is one.
    pub fn set_title(&mut self, title: Option<String>, known: Option<u32>) {
        *self = AutoAhead {
            title,
            known,
            ..AutoAhead::default()
        };
    }

    /// Still collecting measurements.
    pub fn measuring(&self) -> bool {
        self.taken < MAX_SAMPLES
    }

    /// The input is about to change (`set_input` applies the new one): start a
    /// measurement (a running one is dropped – the new change would blur it).
    pub fn input_changed(&mut self, m: &C64, set_input: impl FnOnce(&mut C64)) {
        self.probe = None;
        if let Some(start) = &self.start
            && self.measuring()
            && start.bus.vic.frame == m.bus.vic.frame
        {
            self.probe = Some(LagProbe::new(start, set_input));
        }
    }

    /// The machine was replaced or reset: a running measurement is meaningless.
    pub fn cancel(&mut self) {
        self.probe = None;
        self.start = None;
    }

    /// The machine completed a frame. Returns the level when this measurement set or
    /// changed it.
    pub fn frame(&mut self, m: &C64) -> Option<u32> {
        let changed = self.step_probe(m);
        // Keep the frame start for the next input change.
        self.start = self.measuring().then(|| Box::new(m.clone()));
        changed
    }

    fn step_probe(&mut self, m: &C64) -> Option<u32> {
        let probe = self.probe.as_mut()?;
        match probe.frame(m) {
            Lag::Pending => None,
            Lag::NoReaction => {
                self.probe = None;
                None
            }
            Lag::Reacted(n) => {
                self.probe = None;
                let before = self.level();
                self.samples.push_back(n);
                if self.samples.len() > WINDOW {
                    self.samples.pop_front();
                }
                self.taken += 1;
                let now = self.level();
                (self.measured().is_some() && now != before).then_some(now)
            }
        }
    }

    /// Level from the measurements, once there are enough.
    fn measured(&self) -> Option<u32> {
        if self.samples.len() < MIN_SAMPLES {
            return None;
        }
        self.samples.iter().copied().min().map(run_ahead_for)
    }

    /// Run-ahead frames to use now.
    pub fn level(&self) -> u32 {
        self.measured().or(self.known).unwrap_or(0)
    }

    /// Level worth storing for the title (measured in this session).
    pub fn learned(&self) -> Option<(String, u32)> {
        Some((self.title.clone()?, self.measured()?))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn with(samples: &[u32]) -> AutoAhead {
        let mut a = AutoAhead {
            title: Some("Game".into()),
            ..AutoAhead::default()
        };
        for &n in samples {
            a.samples.push_back(n);
            if a.samples.len() > WINDOW {
                a.samples.pop_front();
            }
            a.taken += 1;
        }
        a
    }

    #[test]
    fn level_is_the_minimum_of_the_recent_samples() {
        assert_eq!(with(&[3, 2]).level(), 0, "too few measurements");
        assert_eq!(with(&[3, 2, 3]).level(), 1);
        assert_eq!(with(&[1, 2, 3]).level(), 0, "same-frame reaction");
        assert_eq!(with(&[9, 9, 9]).level(), 4, "capped");
        assert_eq!(with(&[3, 2, 3]).learned(), Some(("Game".into(), 1)));
        // A title screen's instant reactions fall out of the window.
        assert_eq!(with(&[1, 1, 2, 2, 2, 2, 2]).level(), 1);
    }

    #[test]
    fn a_stored_level_holds_until_measured() {
        let mut a = AutoAhead::default();
        a.set_title(Some("Game".into()), Some(2));
        assert!(a.measuring());
        assert_eq!(a.level(), 2);
        assert_eq!(a.learned(), None);
        a.set_title(Some("Other".into()), None);
        assert_eq!(a.level(), 0);
        assert!(!with(&[2; MAX_SAMPLES]).measuring());
    }
}
