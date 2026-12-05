//! Input-lag measurement for automatic run-ahead (#148).
//!
//! When the input changes, two copies start from the machine as it was at the start
//! of the current frame: one keeps the old input, the other has the new input from
//! that frame start on. Both run on frame by frame; the first completed frame whose
//! pictures differ shows the program's reaction. Taking the frame start makes the
//! result independent of where in the frame the input arrived (an input after the
//! program's joystick read would otherwise count one frame more).
//!
//! Nothing runs in the background: the copies only advance when the machine itself
//! completes a frame, and only until they differ or [`MAX_FRAMES`] passed.

use super::C64;

/// Frames a reaction may take before a change counts as "no visible effect".
pub const MAX_FRAMES: u32 = 5;

/// Outcome of one measurement step.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lag {
    /// Not decided yet: call [`LagProbe::frame`] again after the next frame.
    Pending,
    /// The `n`-th completed frame was the first to differ (1 = the frame the input
    /// arrived in).
    Reacted(u32),
    /// No visible difference within [`MAX_FRAMES`] frames.
    NoReaction,
}

/// One running measurement.
#[derive(Clone)]
pub struct LagProbe {
    old: Box<C64>,
    new: Box<C64>,
    frames: u32,
}

impl LagProbe {
    /// Start a measurement from `start`, the machine at the start of the current
    /// frame (with the old input); `set_input` applies the new input to a copy.
    pub fn new(start: &C64, set_input: impl FnOnce(&mut C64)) -> LagProbe {
        let mut old = Box::new(start.clone());
        old.set_audio_rate(0);
        let mut new = old.clone();
        set_input(&mut new);
        LagProbe {
            old,
            new,
            frames: 0,
        }
    }

    /// The machine completed a frame: run both copies to the same frame and compare.
    pub fn frame(&mut self, m: &C64) -> Lag {
        // The machine was replaced (state load, rewind): nothing to compare.
        let (a, b) = (self.old.bus.vic.frame, m.bus.vic.frame);
        if a >= b || b - a > MAX_FRAMES as u64 {
            return Lag::NoReaction;
        }
        while self.old.bus.vic.frame != b {
            self.old.tick();
        }
        while self.new.bus.vic.frame != b {
            self.new.tick();
        }
        self.frames += 1;
        if self.old.bus.vic.last_frame != self.new.bus.vic.last_frame {
            Lag::Reacted(self.frames)
        } else if self.frames >= MAX_FRAMES {
            Lag::NoReaction
        } else {
            Lag::Pending
        }
    }
}

/// Run-ahead frames for a measured reaction: input arrives during a frame and the
/// picture is shown when that frame completes, so a reaction in the `n`-th completed
/// frame is `n − 1` frames late. Never more than 4.
pub fn run_ahead_for(reacted: u32) -> u32 {
    reacted.saturating_sub(1).min(4)
}
