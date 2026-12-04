//! Auto-warp (backlog #36): warp while a program loads from disk or tape and the
//! picture stays calm, back to 100 % when the load ends, the picture comes alive,
//! BASIC waits for input or the user presses something.
//!
//! "Calm" keeps background loaders out: trackmo demos stream from disk while their
//! effects run and must not race. A loading picture with a scroller still counts as
//! calm (one char row ≈ 4 % of the display window per frame); border stripes are
//! outside the measured window. Pure per-frame state machine – the emulation thread
//! feeds it one [`Sample`] per emulated frame.
//!
//! Once the program has shown animation, later disk loads under music no longer
//! warp (KC 2026-12-04): a trackmo streaming a still slideshow with music would
//! race through it. A loading picture with music before anything moved (Hessian,
//! first loads) still warps; tape loads always do.

use badline_core::c64::C64;
use badline_core::c64::datasette::Button;

/// Frames with no load activity before a load counts as finished (the serial bus
/// pauses between blocks, tape loaders between pulses trains).
const HOLD: u32 = 50;
/// Frames with load activity (within the hold window) before warp starts.
const START: u32 = 10;
/// A spinning drive motor under a mostly frozen picture bridges longer quiet bus
/// phases of a load (seeks, decrunching between files) for up to this many frames
/// after the last bus activity. Loaders often leave the motor on, so this needs
/// the picture to stand still in at least 7 of 8 frames of the pause (a demo part
/// drawing slowly moves every frame) and is capped.
const MOTOR_HOLD: u32 = 300;
/// Per-frame picture change below which the picture counts as frozen (about 30
/// pixels: a blinking cursor or a small sprite).
const STILL: f32 = 0.0005;
/// Picture change summed over a pause of the bus (share of the display window)
/// that ends the load: a title screen fading in or a new demo part repaints much
/// of the screen while the bus is quiet; a decruncher's few dots do not.
const REPAINT: f32 = 0.2;
/// Picture change (share of the display window per frame, moving average): warp
/// starts only below `CALM_ON` (for `START` frames in a row) and stops above
/// `CALM_OFF` – the gap keeps pictures near the limit from flapping.
const CALM_ON: f32 = 0.05;
const CALM_OFF: f32 = 0.10;
/// Weight of the newest frame in the moving average.
const ALPHA: f32 = 0.15;
/// One frame adds at most this much change to the moving average: a single
/// switch (screen blanked or unblanked by the loader) is no motion and must not
/// stop the warp; a picture that keeps moving still does.
const SPIKE: f32 = 0.25;
/// Frames in a row outside a load with a moving picture (`motion` above
/// `MOTION`) that count as "the program showed animation". Small effects count:
/// Bunnies draws its logo line by line (0.2 % of the window per frame, every
/// second frame); a blinking cursor (one frame in 16) does not.
const ANIMATED: u32 = 50;
const MOTION: f32 = 0.4;
/// Weight of the newest frame in `motion`.
const MOTION_ALPHA: f32 = 1.0 / 16.0;
/// Music counts as playing for this many frames after the SID was last audible
/// (short rests between notes).
const MUSIC_HOLD: u32 = 100;

/// What one emulated frame looked like.
#[derive(Clone, Copy, Debug, Default)]
pub struct Sample {
    /// Serial bus or datasette activity in this frame.
    pub load: bool,
    /// The activity came from the datasette.
    pub tape: bool,
    /// The SID is audible (volume up, a voice's envelope above zero).
    pub music: bool,
    /// A disk drive's motor is running.
    pub motor: bool,
    /// Share of display-window pixels that changed against the previous frame.
    pub changed: f32,
    /// BASIC waits for input (editor key loop, empty keyboard buffer).
    pub prompt: bool,
    /// The user pressed a key or moved a joystick since the last frame.
    pub input: bool,
}

#[derive(Clone, Debug)]
pub struct AutoWarp {
    pub enabled: bool,
    on: bool,
    /// Frames since the last load activity.
    idle: u32,
    /// Frames with activity in the current load (reset after `HOLD` idle frames).
    active: u32,
    /// Moving average of the picture change.
    change: f32,
    /// Frames in a row with `change` below `CALM_ON`.
    calm: u32,
    /// Frames with a moving picture (not `STILL`) since the last load activity.
    moving: u32,
    /// Summed picture change since the last load activity.
    repaint: f32,
    /// The user stopped this load's warp by input: stay off until the load ends.
    blocked: bool,
    /// Moving average of "the picture moved" (0/1 per frame).
    motion: f32,
    /// Frames in a row outside a load with `motion` above `MOTION`.
    busy: u32,
    /// The program showed animation since the last reset or BASIC prompt.
    animated: bool,
    /// Frames since the SID was last audible.
    silent: u32,
    /// The last load activity came from the datasette.
    tape: bool,
}

impl Default for AutoWarp {
    fn default() -> Self {
        AutoWarp {
            enabled: true,
            on: false,
            idle: HOLD,
            active: 0,
            change: 0.0,
            calm: 0,
            moving: 0,
            repaint: 0.0,
            blocked: false,
            motion: 0.0,
            busy: 0,
            animated: false,
            silent: MUSIC_HOLD,
            tape: false,
        }
    }
}

impl AutoWarp {
    pub fn new(enabled: bool) -> AutoWarp {
        AutoWarp {
            enabled,
            ..AutoWarp::default()
        }
    }

    pub fn on(&self) -> bool {
        self.on
    }

    /// Forget the current load (power cycle, new machine, state load).
    pub fn reset(&mut self) {
        *self = AutoWarp::new(self.enabled);
    }

    /// Feed one frame; returns whether auto-warp is on afterwards.
    pub fn frame(&mut self, s: Sample) -> bool {
        self.change += ALPHA * (s.changed.min(SPIKE) - self.change);
        let moved = (s.changed >= STILL) as u32 as f32;
        self.motion += MOTION_ALPHA * (moved - self.motion);
        self.silent = if s.music {
            0
        } else {
            self.silent.saturating_add(1)
        };
        if s.load {
            self.tape = s.tape;
            self.idle = 0;
            self.moving = 0;
            self.repaint = 0.0;
            self.active = self.active.saturating_add(1);
        } else {
            self.idle = self.idle.saturating_add(1);
        }
        // BASIC's prompt ends a load at once (READY. after LOAD): the program
        // started afterwards must not inherit the hold window.
        if s.prompt {
            self.idle = MOTOR_HOLD.max(HOLD);
            self.animated = false;
            self.busy = 0;
        }
        if !s.load {
            self.moving += (s.changed >= STILL) as u32;
            self.repaint += s.changed;
            if self.repaint > REPAINT {
                self.idle = MOTOR_HOLD.max(HOLD);
            }
        }
        let bridged = s.motor && self.moving * 8 <= self.idle && self.idle < MOTOR_HOLD;
        let loading = self.idle < HOLD || bridged;
        if !loading {
            self.active = 0;
            self.blocked = false;
        }
        // Animation counts only while nothing loads: a loading picture with a
        // scroller is still a wait.
        self.busy = if !loading && self.motion > MOTION {
            self.busy.saturating_add(1)
        } else {
            0
        };
        self.animated |= self.busy >= ANIMATED;
        self.calm = if self.change < CALM_ON {
            self.calm.saturating_add(1)
        } else {
            0
        };
        let calm = if self.on {
            self.change < CALM_OFF
        } else {
            self.calm >= START
        };
        if s.input && self.on {
            self.blocked = true;
        }
        // The picture came alive while the bus was quiet: the program runs (title
        // screen, next demo part) – the load is over, not just paused.
        if self.on && !calm && !s.load {
            self.idle = MOTOR_HOLD.max(HOLD);
            self.active = 0;
        }
        // A disk load under music after the program has shown animation is part
        // of the show (trackmo slideshow), not a wait.
        let show = self.animated && self.silent < MUSIC_HOLD && !self.tape;
        self.on = self.enabled
            && loading
            && !show
            && calm
            && !s.prompt
            && !s.input
            && !self.blocked
            && (self.on || self.active >= START);
        self.on
    }
}

/// Measures a [`Sample`] at each frame end.
#[derive(Clone, Debug, Default)]
pub struct Probe {
    /// `C64Bus::iec_toggles` at the last frame end.
    iec_mark: u32,
    /// Display window of the previous frame (empty = none yet).
    prev: Vec<u8>,
    cur: Vec<u8>,
}

/// Line changes of the C64's serial bus outputs per frame that count as a load
/// (VIC bank switches through $DD00 keep the IEC bits and don't count).
const IEC_MIN: u32 = 4;

impl Probe {
    /// Start over on a new or swapped machine.
    pub fn reset(&mut self, c64: &C64) {
        self.iec_mark = c64.bus.iec_toggles;
        self.prev.clear();
    }

    /// Measure the frame that just ended (`vic.last_frame`).
    pub fn sample(&mut self, c64: &C64, input: bool) -> Sample {
        let bus = &c64.bus;
        let iec = bus.iec_toggles.wrapping_sub(self.iec_mark) >= IEC_MIN;
        self.iec_mark = bus.iec_toggles;
        let motor = (8..=9).any(|d| c64.drive(d).is_some_and(|d| d.motor()));
        // The datasette plays, or the KERNAL's tape code waits with PLAY pressed
        // and the motor off (FOUND screen: ~10 s at 100 % otherwise).
        let play = bus.tape.inserted() && bus.tape.button() == Button::Play;
        // $F72C-$FCDF tape routines, $E4E0-$E4EB the FOUND delay loop.
        let pc = c64.cpu.pc;
        let kernal_tape = (0xF72C..=0xFCDF).contains(&pc) || (0xE4E0..=0xE4EB).contains(&pc);
        let tape = play && (bus.tape.motor_running() || kernal_tape);
        let sid = &bus.sid;
        let music = sid.mode_vol & 0x0F != 0 && sid.voices.iter().any(|v| v.env != 0);
        // The 320×200 display window (the "window" crop); border stripes stay out.
        let t = bus.vic.timing();
        let x0 = t.column_of_x(24);
        self.cur.clear();
        for y in 0x33..0x33 + 200 {
            let row = y * t.fb_width + x0;
            self.cur
                .extend_from_slice(&bus.vic.last_frame[row..row + 320]);
        }
        let changed = if self.prev.is_empty() {
            0.0
        } else {
            changed_share(&self.prev, &self.cur)
        };
        std::mem::swap(&mut self.prev, &mut self.cur);
        // BASIC's editor key loop with an empty keyboard buffer.
        let prompt = (0xE5CD..=0xE5D6).contains(&c64.cpu.pc) && bus.ram[0xC6] == 0;
        Sample {
            load: iec || tape,
            tape: tape && !iec,
            music,
            motor,
            changed,
            prompt,
            input,
        }
    }
}

/// Share of pixels that differ between two equally sized frames' windows.
pub fn changed_share(a: &[u8], b: &[u8]) -> f32 {
    if a.is_empty() || a.len() != b.len() {
        return 1.0;
    }
    let n = a.iter().zip(b).filter(|(x, y)| x != y).count();
    n as f32 / a.len() as f32
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(w: &mut AutoWarp, n: u32, s: Sample) -> bool {
        let mut on = false;
        for _ in 0..n {
            on = w.frame(s);
        }
        on
    }

    const LOAD: Sample = Sample {
        load: true,
        tape: false,
        music: false,
        motor: false,
        changed: 0.0,
        prompt: false,
        input: false,
    };

    #[test]
    fn calm_load_warps_until_the_load_ends() {
        let mut w = AutoWarp::default();
        assert!(!run(&mut w, START - 1, LOAD));
        assert!(w.frame(LOAD));
        // Gaps between blocks keep the warp.
        assert!(run(&mut w, HOLD - 1, Sample::default()));
        assert!(run(&mut w, 5, LOAD));
        assert!(!run(&mut w, HOLD, Sample::default()));
    }

    #[test]
    fn busy_picture_does_not_warp() {
        let mut w = AutoWarp::default();
        let busy = Sample {
            changed: 0.3,
            ..LOAD
        };
        assert!(!run(&mut w, 200, busy));
        // A scroller over a still picture is calm.
        let scroller = Sample {
            changed: 0.04,
            ..LOAD
        };
        w.reset();
        assert!(run(&mut w, 30, scroller));
        // The intro starts while the drive still spins down: warp ends.
        assert!(!run(&mut w, 10, busy));
    }

    #[test]
    fn flicker_near_the_limit_does_not_flap() {
        let mut w = AutoWarp::default();
        let mut flips = 0;
        let mut last = false;
        for i in 0..500 {
            let changed = if i % 2 == 0 { 0.0 } else { 0.17 };
            let on = w.frame(Sample { changed, ..LOAD });
            flips += (on != last) as u32;
            last = on;
        }
        assert!(flips <= 1, "{flips} flips");
    }

    #[test]
    fn input_stops_until_the_load_ends() {
        let mut w = AutoWarp::default();
        assert!(run(&mut w, 20, LOAD));
        assert!(!w.frame(Sample {
            input: true,
            ..LOAD
        }));
        assert!(!run(&mut w, 100, LOAD));
        assert!(!run(&mut w, HOLD, Sample::default()));
        assert!(run(&mut w, START, LOAD));
    }

    #[test]
    fn prompt_and_switch_off() {
        let mut w = AutoWarp::default();
        assert!(run(&mut w, 20, LOAD));
        assert!(!w.frame(Sample {
            prompt: true,
            ..LOAD
        }));
        w.enabled = false;
        assert!(!run(&mut w, 20, LOAD));
    }

    #[test]
    fn spinning_motor_bridges_quiet_bus_phases() {
        let mut w = AutoWarp::default();
        assert!(run(&mut w, 20, LOAD));
        let spin = Sample {
            motor: true,
            ..Sample::default()
        };
        assert!(run(&mut w, MOTOR_HOLD - 21, spin));
        assert!(run(&mut w, 5, LOAD));
        // Capped: a motor left running does not warp forever.
        assert!(!run(&mut w, MOTOR_HOLD, spin));
        // Only under a frozen picture: a demo part drawing slowly ends it.
        w.reset();
        assert!(run(&mut w, 20, LOAD));
        let drawing = Sample {
            changed: 0.002,
            ..spin
        };
        assert!(!run(&mut w, HOLD, drawing));
        // A title fading in step by step under a running motor ends it too.
        w.reset();
        assert!(run(&mut w, 20, LOAD));
        let fade = Sample {
            changed: 0.06,
            ..spin
        };
        assert!(run(&mut w, 3, spin));
        assert!(run(&mut w, 3, fade));
        assert!(!w.frame(fade));
        assert!(!run(&mut w, 100, spin));
    }

    #[test]
    fn picture_coming_alive_ends_a_quiet_load() {
        let mut w = AutoWarp::default();
        assert!(run(&mut w, 20, LOAD));
        let title = Sample {
            changed: 0.9,
            ..Sample::default()
        };
        assert!(!w.frame(title));
        // Calm again (static title), still inside the hold window: no warp.
        assert!(!run(&mut w, 30, Sample::default()));
        // A single switch while the bus is busy (screen blanked) keeps the warp,
        // a picture that keeps moving stops it.
        w.reset();
        assert!(run(&mut w, 20, LOAD));
        assert!(w.frame(Sample {
            changed: 0.9,
            ..LOAD
        }));
        assert!(run(&mut w, 30, LOAD));
        assert!(!run(
            &mut w,
            10,
            Sample {
                changed: 0.9,
                ..LOAD
            }
        ));
    }

    #[test]
    fn prompt_ends_the_hold_window() {
        let mut w = AutoWarp::default();
        assert!(run(&mut w, 20, LOAD));
        assert!(!w.frame(Sample {
            prompt: true,
            ..Sample::default()
        }));
        // RUN: the program starts within what used to be the hold window.
        assert!(!run(&mut w, 30, Sample::default()));
    }

    #[test]
    fn music_after_animation_stops_disk_warp() {
        let busy = Sample {
            changed: 0.3,
            ..Sample::default()
        };
        let music = Sample {
            music: true,
            ..LOAD
        };
        // Loading picture with music before anything moved: warps.
        let mut w = AutoWarp::default();
        assert!(run(&mut w, 20, music));
        // The program shows animation, then streams the next still picture
        // under music: no warp.
        assert!(!run(&mut w, ANIMATED + 30, busy));
        assert!(!run(&mut w, 200, music));
        // The music stops: loading warps again.
        assert!(run(&mut w, MUSIC_HOLD + START, LOAD));
        // A scroller on the loading picture is no animation, small effects
        // outside a load (every second frame) are.
        w.reset();
        assert!(run(
            &mut w,
            300,
            Sample {
                changed: 0.04,
                ..music
            }
        ));
        assert!(!run(&mut w, HOLD, Sample::default()));
        assert!(run(&mut w, 20, music));
        w.reset();
        for i in 0..2 * (ANIMATED + 30) {
            let changed = if i % 2 == 0 { 0.002 } else { 0.0 };
            w.frame(Sample {
                changed,
                ..Sample::default()
            });
        }
        assert!(!run(&mut w, 100, music));
        // Tape loads always warp.
        w.reset();
        run(&mut w, ANIMATED + 30, busy);
        assert!(run(
            &mut w,
            40,
            Sample {
                tape: true,
                ..music
            }
        ));
        // The BASIC prompt forgets the animation.
        w.reset();
        run(&mut w, ANIMATED + 30, busy);
        w.frame(Sample {
            prompt: true,
            ..Sample::default()
        });
        assert!(run(&mut w, 40, music));
    }

    #[test]
    fn changed_share_counts_pixels() {
        assert_eq!(changed_share(&[1, 2, 3, 4], &[1, 2, 0, 0]), 0.5);
        assert_eq!(changed_share(&[], &[]), 1.0);
    }
}
