//! Run-time detection (#132): what the running program actually uses – which
//! joystick port it polls, whether it scans the keyboard itself, reads the POT lines
//! (mouse/paddles) or the light pen latch.
//!
//! Like the asset ripper, the probe observes from outside: it decodes each
//! instruction's data accesses at the instruction boundary (`rip::decode`) and runs
//! the plain `tick`, so the emulation's hot path stays untouched. The host samples a
//! few frames now and then; the machine runs exactly as without the probe.
//!
//! Reads by KERNAL code are ignored (its keyboard scan reads $DC01 in every IRQ);
//! BASIC ROM code counts, so `PEEK(56320)` in a BASIC game is seen.

use super::C64;
use super::pla::Target;

/// Flags of one frame (also used in `Usage` counts).
const JOY1: u8 = 1;
const JOY2: u8 = 2;
const KEYS: u8 = 4;
const POT1: u8 = 8;
const POT2: u8 = 16;
const PEN: u8 = 32;
/// $DC01 read with only row 7 selected – what the KERNAL leaves in $DC00: a port 1
/// poll that never set $DC00, or a SPACE/RUN STOP check. Counts as port 1 only in
/// frames without a real keyboard scan.
const ROW7: u8 = 64;

/// Sampled frames per decision window.
pub const WINDOW: u32 = 16;
/// Frames of a window that must show a use before it counts.
const MIN_FRAMES: u32 = 4;

/// Use counts over sampled frames: how many frames showed each kind of access.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Usage {
    pub frames: u32,
    /// Joystick polls of control port 1 / 2.
    pub joy: [u32; 2],
    /// Own keyboard scans (row select on CIA1 port A, column read on port B).
    pub keys: u32,
    /// POT register reads with control port 1 / 2 selected.
    pub pot: [u32; 2],
    /// Light pen register reads.
    pub pen: u32,
}

impl Usage {
    fn add(&mut self, mut f: u8) {
        if f & ROW7 != 0 && f & KEYS == 0 {
            f |= JOY1;
        }
        self.frames += 1;
        let c = |bit: u8| (f & bit != 0) as u32;
        self.joy[0] += c(JOY1);
        self.joy[1] += c(JOY2);
        self.keys += c(KEYS);
        self.pot[0] += c(POT1);
        self.pot[1] += c(POT2);
        self.pen += c(PEN);
    }

    /// The one control port the program polls for a joystick (0 = port 1), if it
    /// polls exactly one. Programs that read both (two players, "fire in either
    /// port") give no answer.
    pub fn joy_port(&self) -> Option<usize> {
        match self.joy {
            [a, 0] if a >= MIN_FRAMES => Some(0),
            [0, b] if b >= MIN_FRAMES => Some(1),
            _ => None,
        }
    }

    /// The program scans the keyboard itself and polls no joystick.
    pub fn keyboard_only(&self) -> bool {
        self.keys >= MIN_FRAMES && self.joy == [0, 0]
    }

    /// The control port whose POT lines the program reads (mouse or paddles).
    pub fn pot_port(&self) -> Option<usize> {
        match self.pot {
            [a, b] if a >= MIN_FRAMES && a >= b => Some(0),
            [_, b] if b >= MIN_FRAMES => Some(1),
            _ => None,
        }
    }

    /// The program reads the light pen latch.
    pub fn light_pen(&self) -> bool {
        self.pen >= MIN_FRAMES
    }
}

/// Instruction-level observer; call `run` for the frames to sample.
#[derive(Clone, Debug, Default)]
pub struct Probe {
    /// Flags of the instruction decoded at the last boundary, its PC and S.
    pending: Option<(u8, u16, u8)>,
    /// Flags of the frame in progress and its number.
    cur: u8,
    frame: Option<u64>,
    window: Usage,
}

impl Probe {
    pub fn new() -> Probe {
        Probe::default()
    }

    /// Run `m` up to `max` cycles or to the end of the current frame, observing every
    /// instruction. Returns the cycles run.
    pub fn run(&mut self, m: &mut C64, max: u64) -> u64 {
        let frame = m.bus.vic.frame;
        if self.frame != Some(frame) {
            // A sample of a new frame: what was pending belongs to an older one.
            self.pending = None;
            self.cur = 0;
            self.frame = Some(frame);
        }
        let mut n = 0;
        while n < max && m.bus.vic.frame == frame {
            self.tick(m);
            n += 1;
        }
        if m.bus.vic.frame != frame {
            self.window.add(self.cur);
            self.cur = 0;
            self.pending = None;
            self.frame = None;
        }
        n
    }

    /// A finished window of `WINDOW` sampled frames (the next one starts empty).
    pub fn take_window(&mut self) -> Option<Usage> {
        (self.window.frames >= WINDOW).then(|| std::mem::take(&mut self.window))
    }

    fn tick(&mut self, m: &mut C64) {
        let cpu = &m.cpu;
        let fresh = cpu.at_instruction_boundary()
            && self
                .pending
                .is_none_or(|(_, pc, s)| (pc, s) != (cpu.pc, cpu.s));
        if fresh {
            if let Some((f, _, s)) = self.pending
                && !interrupted(m, s)
            {
                self.cur |= f;
            }
            let f = classify(m);
            self.pending = Some((f, m.cpu.pc, m.cpu.s));
        }
        m.tick();
    }
}

/// The CPU went into an interrupt instead of running the instruction decoded at the
/// previous boundary (stack pointer `s` there).
fn interrupted(m: &C64, s: u8) -> bool {
    let vec = |a: u16| u16::from_le_bytes([m.bus.peek(a), m.bus.peek(a + 1)]);
    m.cpu.s == s.wrapping_sub(3) && (m.cpu.pc == vec(0xFFFE) || m.cpu.pc == vec(0xFFFA))
}

/// Flags for the data reads of the instruction at PC.
fn classify(m: &C64) -> u8 {
    let bus = &m.bus;
    if bus.map.read[0xD] != Target::Io {
        return 0;
    }
    let pc = m.cpu.pc;
    if bus.map.read[(pc >> 12) as usize] == Target::Kernal {
        return 0;
    }
    let mut f = 0;
    for (a, write) in super::rip::decode(m) {
        if write || a & 0xF000 != 0xD000 {
            continue;
        }
        match a & 0xFF00 {
            // CIA1 (registers mirror every 16 bytes).
            0xDC00 => match a & 0x0F {
                0 => f |= JOY2,
                // No keyboard row selected: the program polls joystick 1.
                1 => match bus.cia1.pa_out() {
                    0xFF => f |= JOY1,
                    0x7F => f |= ROW7,
                    _ => f |= KEYS,
                },
                _ => {}
            },
            0xD400..=0xD700 if matches!(a & 0x1F, 0x19 | 0x1A) => {
                // The 4066 switches select the port: PA6 = port 1, PA7 = port 2.
                let pa = bus.cia1.pa_out();
                if pa & 0x40 != 0 {
                    f |= POT1;
                }
                if pa & 0x80 != 0 {
                    f |= POT2;
                }
            }
            0xD000..=0xD300 if matches!(a & 0x3F, 0x13 | 0x14) => f |= PEN,
            _ => {}
        }
    }
    f
}
