//! Rewind (#49): while the machine runs, a copy of it is kept every [`EVERY`] frames
//! in a ring that holds the last few seconds; holding the rewind key steps back
//! through the copies (newest first) and the machine continues from the one shown
//! when the key is released. Copies are cheap (`C64` shares disk tracks and cartridge
//! ROM/flash until they are written), so this costs well under 1 % CPU; memory is
//! about 0.3 MB per copy (42 MB for the default 30 s, measured with a demo
//! loading from a true-drive disk).

use std::collections::VecDeque;

/// Frames between two copies (5 per second on PAL).
pub const EVERY: u64 = 10;

/// Default buffer length in seconds.
pub const DEFAULT_SECONDS: u32 = 30;

pub struct Rewind<T> {
    ring: VecDeque<Box<T>>,
    cap: usize,
    frames: u64,
}

impl<T: Clone> Rewind<T> {
    /// A ring for `seconds` of play at `fps` frames per second (0 s = off).
    pub fn new(seconds: u32, fps: f64) -> Self {
        let mut r = Rewind {
            ring: VecDeque::new(),
            cap: 0,
            frames: 0,
        };
        r.set_seconds(seconds, fps);
        r
    }

    pub fn set_seconds(&mut self, seconds: u32, fps: f64) {
        self.cap = (seconds as f64 * fps / EVERY as f64).round() as usize;
        while self.ring.len() > self.cap {
            self.ring.pop_front();
        }
    }

    pub fn enabled(&self) -> bool {
        self.cap > 0
    }

    /// A frame of `m` was completed: keep a copy every [`EVERY`] frames.
    pub fn frame(&mut self, m: &T) {
        if self.cap == 0 {
            return;
        }
        self.frames += 1;
        if self.frames.is_multiple_of(EVERY) {
            if self.ring.len() == self.cap {
                self.ring.pop_front();
            }
            self.ring.push_back(Box::new(m.clone()));
        }
    }

    /// The newest copy, taken out of the ring (`None` when it is empty: the oldest
    /// one is already shown).
    pub fn back(&mut self) -> Option<Box<T>> {
        self.frames = 0;
        self.ring.pop_back()
    }

    /// Forget everything (a new program, a loaded state).
    pub fn clear(&mut self) {
        self.ring.clear();
        self.frames = 0;
    }

    pub fn len(&self) -> usize {
        self.ring.len()
    }

    pub fn is_empty(&self) -> bool {
        self.ring.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_every_tenth_frame_up_to_the_cap() {
        let mut r = Rewind::new(2, 50.0);
        assert!(r.enabled());
        for f in 1..=300u32 {
            r.frame(&f);
        }
        // 2 s at 50 fps = 100 frames = 10 copies: frames 210, 220 … 300.
        assert_eq!(r.len(), 10);
        assert_eq!(*r.back().unwrap(), 300);
        assert_eq!(*r.back().unwrap(), 290);
        // Running on after stepping back: the next copy comes 10 frames later.
        for f in 1..=9u32 {
            r.frame(&(1000 + f));
        }
        assert_eq!(r.len(), 8);
        r.frame(&2000);
        assert_eq!(*r.back().unwrap(), 2000);
    }

    #[test]
    fn off_and_shrinking() {
        let mut r = Rewind::new(0, 50.0);
        assert!(!r.enabled());
        r.frame(&1u8);
        assert_eq!(r.len(), 0);
        let mut r = Rewind::new(10, 50.0);
        for f in 0..500u32 {
            r.frame(&f);
        }
        assert_eq!(r.len(), 50);
        r.set_seconds(1, 50.0);
        assert_eq!(r.len(), 5);
        assert_eq!(*r.back().unwrap(), 499);
        r.clear();
        assert!(r.back().is_none());
    }
}
