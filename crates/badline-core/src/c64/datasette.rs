//! Datasette (C2N / 1530): tape transport, read pulses on CIA1 FLAG, recording from
//! the 6510 port.
//!
//! Wiring: port bit 5 low switches the motor on, bit 4 reads the sense switch (low
//! while PLAY, RECORD, F.FWD or REW is pressed), bit 3 is the write line. Every read
//! pulse (one full wave of the recorded signal) is a falling edge on CIA1 FLAG.
//! Recording ends a pulse at every rising edge of the write line (VICE `tap204060`).
//!
//! The transport is event driven: the position is integrated lazily from the tape
//! speed, which only changes at scheduled speed steps (motor ramps, wow & flutter) or
//! at outside events (port writes, buttons). [`Datasette::next_event`] is the next
//! cycle that needs [`Datasette::service`]: a read pulse in PLAY or a speed step.
//!
//! Positions are in q16 machine cycles of tape time (1 << 16 = one cycle at nominal speed).

use crate::c64::sid::ClockHz;
use crate::media::tap::{NTSC_HZ, PAL_HZ, Tap};

/// Nominal tape speed (q16 per C64 cycle).
pub const NOMINAL: u32 = 1 << 16;
/// Spin-up from standstill to nominal speed (100 ms, verify).
pub const RAMP_UP_CYCLES: u64 = 98_525;
/// Coast-down from nominal speed to standstill (50 ms, verify).
pub const RAMP_DOWN_CYCLES: u64 = 49_262;
/// Speed is updated this often while it changes (≈ 1 ms).
pub const SPEED_STEP: u64 = 985;
/// F.FWD / REW speed in multiples of the play speed (verify; a C60 side winds in ~1 min).
pub const WIND_FACTOR: u32 = 30;
/// Wow & flutter: peak speed deviation (q16, ≈ 0.25 %, verify) and steps per new target.
const WOW_PEAK: i32 = 164;
const WOW_STEPS: u32 = 20;

/// Mechanical parameters ([`TapeConfig::default`] = real-feel, [`TapeConfig::ideal`]
/// for reproducible runs).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TapeConfig {
    /// Motor spin-up / coast-down ramps instead of an instant start/stop.
    pub inertia: bool,
    /// Seeded wow & flutter.
    pub wow: bool,
    pub seed: u64,
}

impl Default for TapeConfig {
    fn default() -> Self {
        TapeConfig {
            inertia: true,
            wow: true,
            seed: 0x1530,
        }
    }
}

impl TapeConfig {
    /// Constant nominal speed, instant motor.
    pub fn ideal() -> Self {
        TapeConfig {
            inertia: false,
            wow: false,
            seed: 0x1530,
        }
    }
}

/// The transport keys (mechanically interlocked: one at a time; RECORD includes PLAY).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Button {
    #[default]
    Stop,
    Play,
    Record,
    FastForward,
    Rewind,
}

impl Button {
    pub fn name(self) -> &'static str {
        match self {
            Button::Stop => "stop",
            Button::Play => "play",
            Button::Record => "record",
            Button::FastForward => "ffwd",
            Button::Rewind => "rewind",
        }
    }
}

/// A recording in progress: new pulses replace the old ones under the head.
#[derive(Clone, Debug)]
struct Recording {
    /// Index of the old pulse the recording started in and the tape time already
    /// elapsed in it (merged into the first new pulse: there is no edge there).
    first_idx: usize,
    carry: u64,
    /// Position of the last pulse end (or the recording start).
    prev: u64,
    /// New pulses (machine cycles).
    pulses: Vec<u32>,
}

#[derive(Clone, Debug)]
pub struct Datasette {
    /// Pulse lengths in machine cycles (converted from the image clock on insert).
    pulses: Vec<u32>,
    /// Machine clock (PAL/NTSC; not saved – the machine sets it, see
    /// [`Datasette::set_clock`]).
    clock: ClockHz,
    inserted: bool,
    /// Machine/video bytes of the inserted image (kept for export).
    machine: u8,
    /// Current pulse and the tape position where it starts.
    idx: usize,
    start: u64,
    /// Tape position (q16 machine cycles).
    pos: u64,
    /// Cycle up to which `pos` is integrated.
    last: u64,
    button: Button,
    /// Motor line from the port (bit 5 low).
    motor_line: bool,
    /// Current and target transport speed (q16 per cycle, 0 = standing).
    speed: u32,
    /// Wow & flutter deviation (q16) and its target.
    wow: i32,
    wow_target: i32,
    wow_count: u32,
    rng: u64,
    /// Next speed step (u64::MAX when the speed is steady).
    next_step: u64,
    /// Write line (port bit 3 level).
    write_line: bool,
    rec: Option<Recording>,
    /// Tape contents changed since insert (recording).
    pub modified: bool,
    pub cfg: TapeConfig,
}

impl Default for Datasette {
    fn default() -> Self {
        Self::new(TapeConfig::default())
    }
}

impl Datasette {
    pub fn new(cfg: TapeConfig) -> Self {
        Datasette {
            pulses: Vec::new(),
            clock: ClockHz(PAL_HZ as u64),
            inserted: false,
            machine: 0,
            idx: 0,
            start: 0,
            pos: 0,
            last: 0,
            button: Button::Stop,
            motor_line: false,
            speed: 0,
            wow: 0,
            wow_target: 0,
            wow_count: 0,
            rng: cfg.seed | 1,
            next_step: u64::MAX,
            write_line: false,
            rec: None,
            modified: false,
            cfg,
        }
    }

    pub fn inserted(&self) -> bool {
        self.inserted
    }

    /// Recorded since insert or the last save, including a recording that is not
    /// spliced into the tape yet (RECORD still down).
    pub fn unsaved(&self) -> bool {
        self.modified || self.rec.as_ref().is_some_and(|r| !r.pulses.is_empty())
    }

    pub fn button(&self) -> Button {
        self.button
    }

    /// Sense line: a key that closes the sense switch is down.
    pub fn sense(&self) -> bool {
        self.button != Button::Stop
    }

    /// The motor actually turns.
    pub fn motor_running(&self) -> bool {
        self.speed > 0
    }

    pub fn motor_line(&self) -> bool {
        self.motor_line
    }

    /// The head is past the last pulse.
    pub fn at_end(&self) -> bool {
        self.idx >= self.pulses.len()
    }

    /// Tape position in seconds.
    pub fn seconds(&self) -> f64 {
        (self.pos >> 16) as f64 / self.clock.0 as f64
    }

    /// Total length of the tape contents in seconds.
    pub fn length_seconds(&self) -> f64 {
        self.pulses.iter().map(|&p| p as u64).sum::<u64>() as f64 / self.clock.0 as f64
    }

    /// Three-digit tape counter (take-up reel revolutions through the counter gear;
    /// C60-like reel model, verify against a real C2N).
    pub fn counter(&self) -> u32 {
        // Take-up hub radius 11 mm, tape 12 µm thick, 47.6 mm/s, gear 1:2.
        let len_mm = self.seconds() * 47.625;
        let (r0, d) = (11.0f64, 0.012f64);
        let revs = ((r0 * r0 + len_mm * d / std::f64::consts::PI).sqrt() - r0) / d;
        (revs / 2.0) as u32 % 1000
    }

    /// Insert a tape at its start (ejects the old one; a recording in progress ends).
    pub fn insert(&mut self, tap: &Tap, now: u64) {
        self.eject(now);
        self.pulses = rescale(&tap.pulses, tap.clock_hz() as u64, self.clock.0);
        self.machine = tap.machine;
        self.inserted = true;
        self.modified = false;
    }

    /// Insert a blank tape (for recording).
    pub fn insert_blank(&mut self, now: u64) {
        self.insert(&Tap::blank(), now);
    }

    /// Eject: the transport stops (STOP/EJECT key).
    pub fn eject(&mut self, now: u64) {
        self.press(Button::Stop, now);
        self.pulses.clear();
        self.inserted = false;
        self.idx = 0;
        self.start = 0;
        self.pos = 0;
    }

    /// The tape contents (with a recording in progress applied).
    pub fn to_tap(&mut self, now: u64) -> Tap {
        self.advance(now);
        self.finish_recording();
        if self.button == Button::Record {
            self.start_recording();
        }
        Tap {
            version: 1,
            machine: self.machine,
            video: if self.clock.0 == NTSC_HZ as u64 { 1 } else { 0 },
            pulses: self.pulses.clone(),
        }
    }

    /// Machine clock in Hz. `rescale`: convert the pulses of the inserted tape from the
    /// old clock (a power cycle into another machine model); `false` after loading a
    /// state, whose pulses are already in the machine's cycles.
    pub fn set_clock(&mut self, hz: u64, rescale_pulses: bool) {
        if rescale_pulses && hz != self.clock.0 {
            self.pulses = rescale(&self.pulses, self.clock.0, hz);
            self.idx = 0;
            self.start = 0;
            self.pos = 0;
        }
        self.clock = ClockHz(hz);
    }

    /// Press a transport key before cycle `now` (host side, between ticks; STOP
    /// releases the others). Keys need an inserted tape, except STOP.
    pub fn press(&mut self, b: Button, now: u64) {
        self.advance(now);
        if b != Button::Stop && !self.inserted {
            return;
        }
        if self.button == Button::Record {
            self.finish_recording();
        }
        self.button = b;
        if b == Button::Record {
            self.start_recording();
        }
        self.retarget(now);
    }

    /// Rewind to the start (host shortcut, no winding time).
    pub fn rewind_to_start(&mut self, now: u64) {
        self.advance(now);
        self.finish_recording();
        self.idx = 0;
        self.start = 0;
        self.pos = 0;
        if self.button == Button::Record {
            self.start_recording();
        }
    }

    /// New port pin levels (bit 5 motor, bit 3 write line) written in cycle `now`;
    /// they act from cycle `now + 1`.
    pub fn port_pins(&mut self, pins: u8, now: u64) {
        let motor = pins & 0x20 == 0;
        let write = pins & 0x08 != 0;
        if motor == self.motor_line && write == self.write_line {
            return;
        }
        // The CPU writes during cycle `now`: the tape moved through it at the old speed.
        self.advance(now + 1);
        if write && !self.write_line {
            self.write_edge();
        }
        self.write_line = write;
        if motor != self.motor_line {
            self.motor_line = motor;
            self.retarget(now);
        }
    }

    /// Move to a machine whose cycle counter is at `now` (power cycle: the datasette
    /// keeps its tape, position and keys; the new port's pins follow).
    pub fn rebase(&mut self, now: u64) {
        self.last = now;
        if self.next_step != u64::MAX {
            self.next_step = now + SPEED_STEP;
        }
    }

    /// Next cycle that needs [`Datasette::service`] (u64::MAX = none).
    pub fn next_event(&self) -> u64 {
        let edge = if self.button == Button::Play && self.speed > 0 && self.idx < self.pulses.len()
        {
            let end = self.start + ((self.pulses[self.idx] as u64) << 16);
            let left = end.saturating_sub(self.pos);
            self.last + left.div_ceil(self.speed as u64).max(1) - 1
        } else {
            u64::MAX
        };
        let step = if self.next_step == u64::MAX {
            u64::MAX
        } else {
            self.next_step - 1
        };
        edge.min(step)
    }

    /// Bring the transport to cycle `now`; returns the number of read pulses (FLAG
    /// edges) that happened up to and including `now`.
    pub fn service(&mut self, now: u64) -> u32 {
        let pulses = self.advance(now + 1);
        if self.next_step <= now + 1 {
            self.speed_step(now + 1);
        }
        pulses
    }

    /// Integrate the position up to (not including) cycle `until`; counts read pulses.
    fn advance(&mut self, until: u64) -> u32 {
        if until <= self.last {
            return 0;
        }
        let dt = until - self.last;
        self.last = until;
        if self.speed == 0 || !self.inserted {
            return 0;
        }
        let delta = dt * self.speed as u64;
        match self.button {
            Button::Rewind => {
                self.pos = self.pos.saturating_sub(delta);
                while self.pos < self.start && self.idx > 0 {
                    self.idx -= 1;
                    self.start -= (self.pulses[self.idx] as u64) << 16;
                }
                0
            }
            Button::Stop => 0,
            _ => {
                self.pos += delta;
                let mut edges = 0;
                while self.idx < self.pulses.len() {
                    let end = self.start + ((self.pulses[self.idx] as u64) << 16);
                    if end > self.pos {
                        break;
                    }
                    self.start = end;
                    self.idx += 1;
                    edges += 1;
                }
                if self.button == Button::Play {
                    edges
                } else {
                    0
                }
            }
        }
    }

    /// Target speed for the current key and motor line.
    fn target(&self) -> u32 {
        if !self.motor_line || self.button == Button::Stop || !self.inserted {
            return 0;
        }
        let base = match self.button {
            Button::FastForward | Button::Rewind => NOMINAL * WIND_FACTOR,
            _ => NOMINAL,
        };
        (base as i64 + if self.cfg.wow { self.wow as i64 } else { 0 }) as u32
    }

    /// Something changed the target speed: jump there (no inertia) or start ramping.
    fn retarget(&mut self, now: u64) {
        let target = self.target();
        if !self.cfg.inertia {
            self.speed = target;
            self.next_step = if self.cfg.wow && target > 0 {
                now + SPEED_STEP
            } else {
                u64::MAX
            };
            return;
        }
        if self.speed != target || (self.cfg.wow && target > 0) {
            if self.next_step == u64::MAX {
                self.next_step = now + SPEED_STEP;
            }
        } else {
            self.next_step = u64::MAX;
        }
    }

    /// Scheduled speed update at cycle `now` (position already integrated).
    fn speed_step(&mut self, now: u64) {
        if self.cfg.wow {
            if self.wow_count == 0 {
                self.wow_count = WOW_STEPS;
                let r = rand(&mut self.rng);
                self.wow_target = (r % (2 * WOW_PEAK as u64 + 1)) as i32 - WOW_PEAK;
            }
            self.wow_count -= 1;
            // First-order smoothing toward the target.
            self.wow += (self.wow_target - self.wow) / 4;
        }
        let target = self.target();
        if self.cfg.inertia {
            let up = (NOMINAL as u64 * SPEED_STEP / RAMP_UP_CYCLES) as u32;
            let down = (NOMINAL as u64 * SPEED_STEP / RAMP_DOWN_CYCLES) as u32;
            // Winding ramps scale with the higher speed.
            let scale = if matches!(self.button, Button::FastForward | Button::Rewind) {
                WIND_FACTOR
            } else {
                1
            };
            self.speed = if self.speed < target {
                (self.speed + up * scale).min(target)
            } else {
                self.speed.saturating_sub(down * scale).max(target)
            };
        } else {
            self.speed = target;
        }
        self.next_step = if self.speed != target || (self.cfg.wow && target > 0) {
            now + SPEED_STEP
        } else {
            u64::MAX
        };
    }

    fn start_recording(&mut self) {
        // Position inside the pulse under the head (past the end of the tape: none).
        self.rec = Some(Recording {
            first_idx: self.idx,
            carry: if self.idx < self.pulses.len() {
                self.pos - self.start
            } else {
                0
            },
            prev: self.pos,
            pulses: Vec::new(),
        });
    }

    fn write_edge(&mut self) {
        if let Some(r) = &mut self.rec {
            let len = r.carry + (self.pos - r.prev);
            if len >> 16 > 0 {
                r.pulses
                    .push(((len + (1 << 15)) >> 16).min(u32::MAX as u64) as u32);
                r.carry = 0;
                r.prev = self.pos;
            }
        }
    }

    /// Splice the recorded pulses into the tape.
    fn finish_recording(&mut self) {
        let Some(r) = self.rec.take() else {
            return;
        };
        // The old pulse under the head now (its rest continues after the recording).
        let mut tail = r.carry + (self.pos - r.prev);
        let resume = if self.idx < self.pulses.len() {
            let end = self.start + ((self.pulses[self.idx] as u64) << 16);
            tail += end - self.pos;
            self.idx + 1
        } else {
            self.pulses.len()
        };
        if r.pulses.is_empty() && self.pos == r.prev {
            // Nothing written and the tape did not move: unchanged.
            return;
        }
        let mut new = Vec::with_capacity(self.pulses.len() + r.pulses.len());
        new.extend_from_slice(&self.pulses[..r.first_idx.min(self.pulses.len())]);
        new.extend_from_slice(&r.pulses);
        let tail_cycles = ((tail + (1 << 15)) >> 16) as u32;
        // Position of the head inside the merged tail pulse.
        let head_start = self.pos - (r.carry + (self.pos - r.prev));
        let idx = new.len();
        if tail_cycles > 0 {
            new.push(tail_cycles);
        }
        new.extend_from_slice(&self.pulses[resume.min(self.pulses.len())..]);
        self.pulses = new;
        self.idx = idx;
        self.start = head_start;
        self.modified = true;
    }
}

/// xorshift64* step (deterministic, seeded).
fn rand(s: &mut u64) -> u64 {
    *s ^= *s >> 12;
    *s ^= *s << 25;
    *s ^= *s >> 27;
    s.wrapping_mul(0x2545_F491_4F6C_DD1D)
}

crate::fields!(TapeConfig { inertia, wow, seed });
crate::unit_enum!(Button {
    Stop,
    Play,
    Record,
    FastForward,
    Rewind
});
crate::fields!(Recording {
    first_idx,
    carry,
    prev,
    pulses
});

impl crate::state::Blank for Recording {
    fn blank() -> Self {
        Recording {
            first_idx: 0,
            carry: 0,
            prev: 0,
            pulses: Vec::new(),
        }
    }
}

/// Pulse lengths from cycles of clock `from` to cycles of clock `to` (never 0).
fn rescale(pulses: &[u32], from: u64, to: u64) -> Vec<u32> {
    if from == to {
        return pulses.to_vec();
    }
    pulses
        .iter()
        .map(|&p| ((p as u64 * to + from / 2) / from).max(1) as u32)
        .collect()
}

crate::fields!(Datasette {
    pulses,
    clock,
    inserted,
    machine,
    idx,
    start,
    pos,
    last,
    button,
    motor_line,
    speed,
    wow,
    wow_target,
    wow_count,
    rng,
    next_step,
    write_line,
    rec,
    modified,
    cfg,
});

#[cfg(test)]
mod tests {
    use super::*;

    fn tape(pulses: &[u32]) -> Tap {
        Tap {
            version: 1,
            machine: 0,
            video: 0,
            pulses: pulses.to_vec(),
        }
    }

    /// Run cycle by cycle like `C64::tick` and collect the cycles of read pulses.
    fn run(d: &mut Datasette, from: u64, to: u64) -> Vec<u64> {
        let mut out = Vec::new();
        for now in from..to {
            if now >= d.next_event() {
                for _ in 0..d.service(now) {
                    out.push(now);
                }
            }
        }
        out
    }

    #[test]
    fn plays_pulses_at_exact_cycles() {
        let mut d = Datasette::new(TapeConfig::ideal());
        d.insert(&tape(&[100, 200, 50]), 0);
        d.port_pins(0x00, 10); // motor on
        d.press(Button::Play, 10);
        assert!(d.sense());
        let e = run(&mut d, 10, 1000);
        assert_eq!(e, vec![110, 310, 360]);
    }

    #[test]
    fn motor_off_pauses_the_tape() {
        let mut d = Datasette::new(TapeConfig::ideal());
        d.insert(&tape(&[100, 100]), 0);
        d.press(Button::Play, 0);
        d.port_pins(0x00, 0);
        let mut e = run(&mut d, 0, 50);
        d.port_pins(0x20, 50); // motor off for 1000 cycles
        e.extend(run(&mut d, 50, 1050));
        d.port_pins(0x00, 1050);
        e.extend(run(&mut d, 1050, 2000));
        assert_eq!(e, vec![1100, 1200]);
    }

    #[test]
    fn no_sense_or_motion_without_play() {
        let mut d = Datasette::new(TapeConfig::ideal());
        d.insert(&tape(&[100]), 0);
        d.port_pins(0x00, 0);
        assert!(!d.sense());
        assert!(run(&mut d, 0, 500).is_empty());
        assert_eq!(d.next_event(), u64::MAX);
    }

    #[test]
    fn ntsc_tapes_are_rescaled() {
        let mut d = Datasette::new(TapeConfig::ideal());
        let mut t = tape(&[1_022_727]);
        t.video = 1;
        d.insert(&t, 0);
        assert_eq!(d.pulses, vec![PAL_HZ]);
    }

    #[test]
    fn inertia_delays_and_wow_varies_but_order_holds() {
        let pulses = vec![400u32; 2000];
        let mut ideal = Datasette::new(TapeConfig::ideal());
        ideal.insert(&tape(&pulses), 0);
        ideal.port_pins(0, 0);
        ideal.press(Button::Play, 0);
        let a = run(&mut ideal, 0, 1_000_000);
        let mut real = Datasette::new(TapeConfig::default());
        real.insert(&tape(&pulses), 0);
        real.port_pins(0, 0);
        real.press(Button::Play, 0);
        let b = run(&mut real, 0, 1_000_000);
        assert_eq!(a.len(), 2000);
        assert_eq!(b.len(), 2000);
        // Once at speed, spin-up has cost about half the ramp time.
        let lag = b[1000] as i64 - a[1000] as i64;
        let half = RAMP_UP_CYCLES as i64 / 2;
        assert!((half - 3000..half + 3000).contains(&lag), "lag {lag}");
        // Steady-state pulse lengths stay within wow & flutter.
        for w in b[1500..].windows(2) {
            let p = w[1] - w[0];
            assert!((398..=402).contains(&p), "pulse {p}");
        }
        // Deterministic from the seed.
        let mut again = Datasette::new(TapeConfig::default());
        again.insert(&tape(&pulses), 0);
        again.port_pins(0, 0);
        again.press(Button::Play, 0);
        assert_eq!(run(&mut again, 0, 1_000_000), b);
    }

    #[test]
    fn wind_and_rewind() {
        let mut d = Datasette::new(TapeConfig::ideal());
        d.insert(&tape(&[1000; 100]), 0);
        d.port_pins(0, 0);
        d.press(Button::FastForward, 0);
        assert!(
            run(&mut d, 0, 2000).is_empty(),
            "no read pulses while winding"
        );
        // Moving from cycle 1: 1999 cycles at 30x.
        d.press(Button::Stop, 2000);
        assert_eq!(d.idx, 59);
        d.press(Button::Rewind, 2000);
        let _ = run(&mut d, 2000, 3000);
        d.press(Button::Stop, 3000);
        assert_eq!(d.pos, 29_970 << 16);
        assert_eq!((d.idx, d.start), (29, 29_000 << 16));
    }

    #[test]
    fn records_pulses_between_rising_write_edges() {
        let mut d = Datasette::new(TapeConfig::ideal());
        d.insert_blank(0);
        d.port_pins(0x00, 0);
        d.press(Button::Record, 0);
        let mut t = 100;
        for len in [256u64, 512, 768, 512] {
            d.port_pins(0x08, t); // rise ends a pulse
            d.port_pins(0x00, t + len / 2);
            t += len;
        }
        d.port_pins(0x08, t);
        assert!(
            !d.modified && d.unsaved(),
            "pending recording counts as unsaved"
        );
        d.press(Button::Stop, t + 50);
        let tap = d.to_tap(t + 50);
        assert_eq!(tap.pulses, vec![100, 256, 512, 768, 512, 49]);
        assert!(d.modified);
        // Play it back.
        d.rewind_to_start(t + 100);
        d.press(Button::Play, t + 100);
        let e = run(&mut d, t + 100, t + 10_000);
        let gaps: Vec<u64> = e.windows(2).map(|w| w[1] - w[0]).collect();
        assert_eq!(gaps, vec![256, 512, 768, 512, 49]);
    }

    #[test]
    fn recording_overwrites_in_place() {
        let mut d = Datasette::new(TapeConfig::ideal());
        d.insert(&tape(&[1000; 10]), 0);
        d.port_pins(0, 0);
        d.press(Button::Play, 0);
        let _ = run(&mut d, 0, 2500); // head 500 cycles into pulse 2
        d.press(Button::Record, 2500);
        d.port_pins(0x08, 2600); // first pulse: 500 + 100
        d.port_pins(0x00, 2700);
        d.port_pins(0x08, 2900); // 300
        d.press(Button::Stop, 3200); // rest: 300 + tail of old pulse 3 (800)
        let tap = d.to_tap(3200);
        assert_eq!(
            tap.pulses,
            vec![
                1000, 1000, 600, 300, 1100, 1000, 1000, 1000, 1000, 1000, 1000
            ]
        );
        assert_eq!(tap.pulses.iter().sum::<u32>(), 10_000);
    }
}
