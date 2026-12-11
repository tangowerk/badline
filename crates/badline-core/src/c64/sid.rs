//! SID 6581/8580 – digital part (M6a/M6b): three oscillators (24-bit phase
//! accumulators, hard sync, ring modulation), waveform generators with combined
//! waveforms measured on real chips (slow/fast tables, SPEC "SID combined waveforms"),
//! 23-bit noise LFSR, ADSR envelope generators with the 15-bit rate counter (ADSR delay
//! bug) and the piecewise exponential decay, OSC3/ENV3 readback, and a mono mixer with
//! master volume. The filter (M6c) is in `sid_filter.rs`. Sources: MOS 6581 datasheet,
//! Yannes interview, Codebase64; constants marked (verify) are calibrated against the U64 rig.
//!
//! Clocking is lazy: the chip remembers the cycle it has run up to and catches up in a
//! tight loop on every register access and when the host drains samples – bit-identical
//! to ticking every φ2 cycle.

use super::sid_filter::{FILTER_6581, FILTER_8580, Filter};
use super::sid_output::{OUTPUT_6581, OUTPUT_8580, Output, UNIT};

/// PAL φ2 clock.
/// Mixer DC of the digi boost (U, 2^20 per U): about the 6581's idle mixer DC, so
/// $D418 digis come out at 6581-like levels on an 8580 (verify against a modded board).
const DIGIBOOST_DC: i32 = 1 << 20;

pub const CLOCK_HZ: u64 = 985_248;

/// The chip's φ2 clock in Hz (PAL [`CLOCK_HZ`], NTSC 1 022 727). Derived from the
/// machine model, not saved: the machine sets it after loading a state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ClockHz(pub u64);

impl crate::state::Field for ClockHz {
    fn field(&mut self, _s: &mut crate::state::Snap) {}
}

/// Rate counter periods per ADSR nibble (cycles per envelope step = period + 1).
/// Datasheet attack times scaled to the measured counter behaviour (verify with the
/// U64 rig, ENV3 sampling).
const RATE_PERIOD: [u16; 16] = [
    8, 31, 62, 94, 148, 219, 266, 312, 391, 976, 1953, 3125, 3906, 11719, 19531, 31249,
];

/// Last written value stays on the SID's data bus for reads of write-only registers
/// for about this many cycles (verify).
const BUS_DECAY_CYCLES: u64 = 0x2000;

/// Output sample level of 1 U (one voice from $000 to $FFF at envelope $FF, volume 15).
const OUTPUT_LEVEL: f64 = 0.4;

/// C64 board audio stage behind SID pin 27 (schematics 251138 for assembly 250407,
/// 250469 rev. B): pull-down 1 kΩ, 10 kΩ + 1000 pF low-pass into a 2SC1815 emitter
/// follower (1 kΩ), 10 µF coupling capacitor to the A/V jack. Both boards have the same
/// values; the 250469's 470 pF base-emitter capacitor is bootstrapped by the follower
/// (gain ≈ 1) and does nothing audible, its missing pull-down on 8580 boards only moves
/// the DC bias. So both boards share one linear model.
const BOARD_LP_HZ: f64 = 1.0 / (2.0 * std::f64::consts::PI * 10_000.0 * 1000e-12);
/// Coupling capacitor into the load at the jack: 10 µF into an assumed 10 kΩ input
/// (monitor/amplifier; not on the schematic – verify). Also used without a board stage
/// as the DC blocker.
const BOARD_HP_HZ: f64 = 1.0 / (2.0 * std::f64::consts::PI * 10e-6 * 10_000.0);

/// First-order RC low-pass at the sample rate (on top of the boxcar average of the
/// cycles). A matched pole alone falls short near Nyquist (−1.7 instead of −3 dB at
/// 15.9 kHz at 48 kHz), so one pole + one zero: gain 1 at DC, the analog magnitude at
/// the corner and at Nyquist.
#[derive(Clone, Copy, Debug, Default)]
struct BoardLp {
    on: bool,
    b0: f64,
    b1: f64,
    a1: f64,
    x1: f64,
    y1: f64,
}

impl BoardLp {
    fn new(fc: f64, rate: f64) -> BoardLp {
        let analog = |f: f64| 1.0 / (1.0 + (f / fc) * (f / fc));
        let gn = analog(rate / 2.0).sqrt();
        // H(z) = b0 (1 + β z⁻¹) / (1 − α z⁻¹): DC 1 and Nyquist gn fix b0 and β for a
        // given α; bisect α for |H(fc)|² = 1/2.
        let coeffs = |a: f64| {
            // b0 (1 + β) = 1 − α, b0 (1 − β) = gn (1 + α).
            let b0 = ((1.0 - a) + gn * (1.0 + a)) / 2.0;
            let beta = (1.0 - a) / b0 - 1.0;
            (b0, beta)
        };
        let mag2 = |a: f64, f: f64| {
            let (b0, beta) = coeffs(a);
            let w = 2.0 * std::f64::consts::PI * f / rate;
            let (c, s) = (w.cos(), w.sin());
            let num = (1.0 + beta * c).powi(2) + (beta * s).powi(2);
            let den = (1.0 - a * c).powi(2) + (a * s).powi(2);
            b0 * b0 * num / den
        };
        let (mut lo, mut hi) = (-0.99, 0.99);
        for _ in 0..60 {
            let mid = (lo + hi) / 2.0;
            // A larger α (pole closer to 1) lowers the corner gain.
            if mag2(mid, fc) > 0.5 {
                lo = mid;
            } else {
                hi = mid;
            }
        }
        let a1 = (lo + hi) / 2.0;
        let (b0, beta) = coeffs(a1);
        BoardLp {
            on: true,
            b0,
            b1: b0 * beta,
            a1,
            x1: 0.0,
            y1: 0.0,
        }
    }

    #[inline(always)]
    fn run(&mut self, x: f64) -> f64 {
        let y = self.b0 * x + self.b1 * self.x1 + self.a1 * self.y1;
        self.x1 = x;
        self.y1 = y;
        y
    }

    fn clear(&mut self) {
        self.x1 = 0.0;
        self.y1 = 0.0;
    }
}

/// Board output stage selection (`audio.board`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Board {
    /// 6581 → 250407 (breadbin), 8580 → 250469 (C64C).
    #[default]
    Auto,
    B250407,
    B250469,
    /// The chip's pin output, only AC coupled (no board low-pass).
    Off,
}

impl Board {
    pub fn name(self) -> &'static str {
        match self {
            Board::Auto => "auto",
            Board::B250407 => "250407",
            Board::B250469 => "250469",
            Board::Off => "off",
        }
    }

    pub fn parse(s: &str) -> Option<Board> {
        match s {
            "auto" => Some(Board::Auto),
            "250407" => Some(Board::B250407),
            "250469" => Some(Board::B250469),
            "off" => Some(Board::Off),
            _ => None,
        }
    }

    /// The board actually used with `model` (`Auto` resolved).
    pub fn resolve(self, model: SidModel) -> Board {
        match (self, model) {
            (Board::Auto, SidModel::Mos6581) => Board::B250407,
            (Board::Auto, SidModel::Mos8580) => Board::B250469,
            (b, _) => b,
        }
    }
}

/// The envelope logic sees a gate change this many cycles after the write. Together
/// with the late rate-period/bypass flags in `clock_env` this is the best fit to the
/// VICE env_test real-HW tables (1237/1344 cells; ra_* still one cycle late – verify).
const GATE_DELAY: u8 = 3;

/// Chip revision.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum SidModel {
    #[default]
    Mos6581 = 0,
    Mos8580 = 1,
}

impl SidModel {
    pub fn name(self) -> &'static str {
        match self {
            SidModel::Mos6581 => "6581",
            SidModel::Mos8580 => "8580",
        }
    }

    /// Cycles a combined waveform's table index must stay unchanged before the slow
    /// (settled) table applies: fits of the U64 frequency series (SPEC "SID combined
    /// waveforms"; 6581 1, 8580 3).
    #[inline(always)]
    fn settle(self) -> u8 {
        match self {
            SidModel::Mos6581 => 1,
            SidModel::Mos8580 => 3,
        }
    }

    /// Test bit held this long fills the noise register with 1s. Our U64 chips (warm,
    /// OSC3 per frame, `xtask/probes/sid-digital.asm`): 6581 bit by bit within 1-13
    /// frames; 8580 6-12 s (the VICE wb_testsuite waits 10 s, "all 10 chips"). Real
    /// bits fill one by one and the times drift with temperature (verify).
    #[inline(always)]
    fn noise_fill_cycles(self) -> u32 {
        match self {
            SidModel::Mos6581 => 260_000,
            SidModel::Mos8580 => 8_000_000,
        }
    }

    /// Waveform 0 holds the last output for about this long before it reads 0. Our U64
    /// chips: 6581 gone after 1-2.5 frames; 8580 bit by bit after 5.3-6.2 s (VICE
    /// osc3-wave0 only requires < 255 frames / < 1536 frames).
    #[inline(always)]
    fn wave0_fade_cycles(self) -> u32 {
        match self {
            SidModel::Mos6581 => 40_000,
            SidModel::Mos8580 => 5_800_000,
        }
    }

    pub fn parse(s: &str) -> Option<SidModel> {
        match s {
            "6581" => Some(SidModel::Mos6581),
            "8580" => Some(SidModel::Mos8580),
            _ => None,
        }
    }
}

/// 12-bit output of a combination from its measured OSC3 byte `e` at table index `i`
/// (pulse high): the low nibble is not observable via OSC3 – it follows the plain AND
/// of the selected waveforms where the byte's lowest bit is set (verify).
const fn widen(e: u8, i: usize, combo: usize) -> u16 {
    let acc = (i as u32) << 12;
    let tri = if acc & 0x80_0000 != 0 { !acc } else { acc };
    let tri = ((tri >> 11) & 0xFFF) as u16;
    let saw = i as u16;
    // combo 0..3 = ST, PT, PS, PST
    let and = match combo {
        0 => tri & saw,
        1 => tri,
        2 => saw,
        _ => tri & saw,
    };
    let e = e as u16;
    (e << 4) | if e & 1 != 0 { and & 0xF } else { 0 }
}

/// File layout: slow ST, PT, PS, PST, then fast ST, PT, PS, PST → `[combo][slow, fast]`.
const fn split_tables(b: &[u8; 8 * 4096]) -> [[[u16; 4096]; 2]; 4] {
    let mut t = [[[0u16; 4096]; 2]; 4];
    let mut i = 0;
    while i < 8 * 4096 {
        let k = i / 4096;
        t[k % 4][k / 4][i % 4096] = widen(b[i], i % 4096, k % 4);
        i += 1;
    }
    t
}

/// Combined waveforms per model, 12-bit, by accumulator bits 23..12 (pulse high):
/// OSC3 majority of the real-chip sweeps (`cargo xtask u64-waves`, SPEC "SID combined
/// waveforms"). `[combo][0]` = index stable ("slow"), `[combo][1]` = index changing
/// every cycle ("fast": pull-downs not settled yet).
static WAVES: [[[[u16; 4096]; 2]; 4]; 2] = [
    split_tables(include_bytes!("sid_waves/6581.bin")),
    split_tables(include_bytes!("sid_waves/8580.bin")),
];

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum EnvState {
    Attack,
    Decay,
    #[default]
    Release,
}

#[derive(Clone, Debug)]
pub struct Voice {
    pub freq: u16,
    /// 12-bit pulse width.
    pub pw: u16,
    pub ctrl: u8,
    pub ad: u8,
    pub sr: u8,
    /// 24-bit phase accumulator.
    pub acc: u32,
    /// 23-bit noise shift register.
    pub lfsr: u32,
    /// Shift phase 1 result (each bit latches its predecessor's output).
    noise_latch: u32,
    /// Noise shift pipeline: 1 = phase 1 due this cycle, 2 = phase 2 due.
    noise_pipe: u8,
    /// Cycles the test bit has been held (noise register bits fade to 1).
    test_cycles: u32,
    /// Cycles since waveform 0 was selected (held output fades to 0).
    wave0_cycles: u32,
    /// Accumulator MSB went 0 → 1 this cycle (sync source).
    msb_rising: bool,
    /// Last waveform output (12 bit); held when no waveform is selected.
    pub out: u16,
    pub env: u8,
    pub state: EnvState,
    rate_cnt: u16,
    exp_cnt: u8,
    exp_period: u8,
    hold_zero: bool,
    /// Gate bit history (bit k = gate k cycles ago) – the envelope logic sees it late.
    gate_hist: u8,
    gate_seen: bool,
    /// Envelope value of the previous cycle (ENV3 read latency).
    env_prev: u8,
    att_hist: u8,
    rel_hist: u8,
    // Cached decode of `ctrl` (hot path, see `update_sel`).
    m_tri: u16,
    m_saw: u16,
    m_pulse: u16,
    m_noise: u16,
    /// Ring modulation selected (0/1).
    ring: u8,
    /// Selected tri/saw/pulse combination + 1 (`WAVES[model][table - 1]`), 0 = none.
    /// Kept small: `Voice` must stay within one 64-byte cache line (hot path).
    table: u8,
    /// 6581 sawtooth combination: zero output bit 11 clears the accumulator MSB.
    saw_pulldown: bool,
    noise_combo: bool,
    model: SidModel,
    noise_cache: u16,
    /// Phase 1 in the test-release cycle: the test line still feeds the feedback.
    release_phase: bool,
    period: u16,
    period_dirty: bool,
    /// Cycles left in which the gate/state pipelines still move.
    busy: u8,
    /// Pulse comparator output of the previous cycle (the 6581's pulse output).
    pulse_prev: bool,
}

impl Default for Voice {
    fn default() -> Self {
        let mut v = Voice {
            freq: 0,
            pw: 0,
            ctrl: 0,
            ad: 0,
            sr: 0,
            // Power-up values (VICE oscinit, real 6581): accumulator $555555 (odd bits
            // stored inverted), noise output reads $FE.
            acc: 0x55_5555,
            lfsr: 0x7F_FFFE,
            noise_latch: 0x7F_FFFE,
            noise_pipe: 0,
            test_cycles: 0,
            wave0_cycles: 0,
            msb_rising: false,
            out: 0,
            env: 0,
            state: EnvState::Release,
            rate_cnt: 0,
            exp_cnt: 0,
            exp_period: 1,
            hold_zero: true,
            gate_hist: 0,
            gate_seen: false,
            env_prev: 0,
            att_hist: 0,
            rel_hist: 0xFF,
            m_tri: 0xFFF,
            m_saw: 0xFFF,
            m_pulse: 0xFFF,
            m_noise: 0xFFF,
            ring: 0,
            table: 0,
            saw_pulldown: false,
            noise_combo: false,
            model: SidModel::Mos6581,
            noise_cache: 0,
            release_phase: false,
            period: RATE_PERIOD[0],
            period_dirty: true,
            busy: 8,
            pulse_prev: false,
        };
        v.noise_cache = v.noise_out();
        v
    }
}

const GATE: u8 = 0x01;
const SYNC: u8 = 0x02;
const RING: u8 = 0x04;
const TEST: u8 = 0x08;
const TRI: u8 = 0x10;
const SAW: u8 = 0x20;
const PULSE: u8 = 0x40;
const NOISE: u8 = 0x80;

impl Voice {
    #[inline]
    fn noise_out(&self) -> u16 {
        let s = self.lfsr;
        ((((s >> 20) & 1) << 11)
            | (((s >> 18) & 1) << 10)
            | (((s >> 14) & 1) << 9)
            | (((s >> 11) & 1) << 8)
            | (((s >> 9) & 1) << 7)
            | (((s >> 5) & 1) << 6)
            | (((s >> 2) & 1) << 5)
            | ((s & 1) << 4)) as u16
    }

    /// Shift phase 1: every bit latches its predecessor (bit 0 the feedback). With a
    /// combined waveform the output lines pull the latched tap bits low (writeback,
    /// "noise lockup") – only while shifting (VICE noisewriteback readme).
    #[inline]
    fn noise_phase1(&mut self) {
        let out = self.out;
        self.noise_phase1_with(out);
    }

    #[inline]
    fn noise_phase1_with(&mut self, out: u16) {
        self.noise_phase1_split(out, out);
    }

    /// Tap bits (register positions) whose output line is low in `out` – only with a
    /// combined waveform (pure noise never pulls).
    #[inline]
    fn noise_pull(&self, out: u16) -> u32 {
        const MAP: [(u32, u32); 8] = [
            (11, 20),
            (10, 18),
            (9, 14),
            (8, 11),
            (7, 9),
            (6, 5),
            (5, 2),
            (4, 0),
        ];
        let mut pull = 0u32;
        for (o, bit) in MAP {
            if (out >> o) & 1 == 0 {
                pull |= 1 << bit;
            }
        }
        pull
    }

    /// Phase 1 with separate output lines for the shift source (`src_out`) and the
    /// latched destination (`dst_out`). They differ only in the test-bit release cycle
    /// (see `write_ctrl`).
    #[inline]
    fn noise_phase1_split(&mut self, src_out: u16, dst_out: u16) {
        // Output lines pulled low by a combined waveform: they hold the tap bits low
        // both as shift source and as latched destination.
        let (src_pull, dst_pull) = if self.noise_combo {
            (self.noise_pull(src_out), self.noise_pull(dst_out))
        } else {
            (0, 0)
        };
        let r = self.lfsr & !src_pull;
        // Test bit is ORed into the bit-22 feedback input (noise-reset diagram in VICE
        // testprogs: test + reset OR → EOR).
        let test = (self.ctrl & TEST != 0 || self.release_phase) as u32;
        let fb = (((r >> 22) | test) ^ (r >> 17)) & 1;
        let l = (((r << 1) & 0x7F_FFFF) | fb) & !dst_pull;
        self.noise_latch = l;
    }

    /// Noise shifter for one cycle (VICE noisewriteback readme: two-phase shift,
    /// test bit repeats phase 1 until released).
    #[inline]
    fn clock_noise(&mut self, bit19_rose: bool) {
        if self.noise_pipe == 0 && !bit19_rose && self.ctrl & TEST == 0 {
            return;
        }
        if self.ctrl & TEST != 0 {
            self.noise_phase1();
            if self.test_cycles < self.model.noise_fill_cycles() {
                self.test_cycles += 1;
            } else if self.lfsr != 0x7F_FFFF {
                self.lfsr = 0x7F_FFFF;
                self.noise_cache = self.noise_out();
            }
            return;
        }
        match self.noise_pipe {
            1 => {
                self.noise_phase1();
                self.noise_pipe = 2;
            }
            2 => {
                self.lfsr = self.noise_latch;
                self.noise_cache = self.noise_out();
                self.noise_pipe = 0;
            }
            _ => {}
        }
        if bit19_rose {
            self.noise_pipe = 1;
        }
    }

    /// 12-bit waveform output for the current accumulator (ring-modulation source
    /// accumulator `src_acc`). Combinations of triangle, sawtooth and pulse come from
    /// the measured per-chip tables (upper 8 bits = OSC3 majority over the U64
    /// sweeps; the low nibble follows the plain AND where the table's bit 4 is set –
    /// not observable via OSC3, verify).
    #[inline(always)]
    fn compute(&self, src_acc: u32, settled: bool, high: bool) -> u16 {
        let acc = self.acc;
        // Ring: MSB EOR NOT source MSB (VICE ringmod readme, real HW).
        let flip = !src_acc & ((self.ring as u32) << 23);
        let saw = (acc >> 12) as u16;
        let pulse = if high { 0xFFF } else { 0 };
        let v = if self.table == 0 {
            let msb = (acc ^ flip) >> 23 & 1;
            let tri = (((acc ^ 0u32.wrapping_sub(msb)) >> 11) & 0xFFF) as u16;
            (tri | self.m_tri) & (saw | self.m_saw) & (pulse | self.m_pulse)
        } else {
            let t = &WAVES[self.model as usize][(self.table - 1) as usize & 3];
            // Index = accumulator as the triangle sees it (ring flips its MSB); a low
            // pulse pulls every combination to 0.
            t[!settled as usize][(((acc ^ flip) >> 12) & 0xFFF) as usize] & (pulse | self.m_pulse)
        };
        v & (self.noise_cache | self.m_noise)
    }

    /// Pulse comparator for the current accumulator (the test bit forces it high).
    #[inline(always)]
    fn pulse_cmp(&self) -> bool {
        self.ctrl & TEST != 0 || (self.acc >> 12) as u16 >= self.pw
    }

    /// Pulse output this cycle given the comparator `cmp`. 6581: the output lags the
    /// accumulator by one cycle (latched comparator; VICE waveforms-40-6581 and
    /// oscsample1-6581 real-HW references, our U64 6581).
    #[inline(always)]
    fn pulse_high(&self, cmp: bool) -> bool {
        if self.model == SidModel::Mos6581 {
            self.pulse_prev
        } else {
            cmp
        }
    }

    /// The table index (accumulator bits 23..12) has not changed for `settle` cycles:
    /// the low 12 bits have advanced by at least that many steps since the last carry.
    #[inline(always)]
    fn settled(&self) -> bool {
        self.acc & 0xFFF >= self.freq as u32 * self.model.settle() as u32
    }

    /// Waveform output for this cycle. 6581: a combined waveform with sawtooth that
    /// outputs 0 in bit 11 pulls the accumulator MSB low (VICE osc_topbit; the real
    /// 6581 sweeps never show the upper half – SPEC M6b).
    #[inline(always)]
    fn clock_wave(&mut self, src_acc: u32) {
        let cmp = self.pulse_cmp();
        let high = self.pulse_high(cmp);
        self.pulse_prev = cmp;
        if self.ctrl & 0xF0 == 0 {
            if self.wave0_cycles < self.model.wave0_fade_cycles() {
                self.wave0_cycles += 1;
            } else {
                self.out = 0;
            }
            return;
        }
        self.wave0_cycles = 0;
        let v = self.compute(src_acc, self.settled(), high);
        if self.saw_pulldown && v & 0x800 == 0 {
            self.acc &= !0x80_0000;
        }
        self.out = v;
    }

    /// Waveform output for the current accumulator without side effects.
    fn wave_value(&self, src_acc: u32) -> u16 {
        if self.ctrl & 0xF0 == 0 {
            return self.out;
        }
        self.compute(src_acc, self.settled(), self.pulse_high(self.pulse_cmp()))
    }

    /// Decode the waveform selection after a control register write.
    fn update_sel(&mut self) {
        let sel = self.ctrl & 0xF0;
        let m = |bit: u8| if sel & bit != 0 { 0 } else { 0xFFF };
        self.m_tri = m(TRI);
        self.m_saw = m(SAW);
        self.m_pulse = m(PULSE);
        self.m_noise = m(NOISE);
        self.ring = (self.ctrl & RING != 0) as u8;
        let combo = sel & 0x70;
        self.table = match combo {
            0x30 => 1,
            0x50 => 2,
            0x60 => 3,
            0x70 => 4,
            _ => 0,
        };
        self.saw_pulldown = self.model == SidModel::Mos6581 && sel & SAW != 0 && sel != SAW;
        self.noise_combo = sel & NOISE != 0 && sel != NOISE;
    }

    #[inline]
    fn env_step(&mut self, bypass: bool) {
        if self.state == EnvState::Attack {
            self.exp_cnt = 0;
            self.env = self.env.wrapping_add(1);
            if self.env == 0xFF {
                self.state = EnvState::Decay;
                self.busy = 8;
            }
        } else {
            if !bypass {
                self.exp_cnt = self.exp_cnt.wrapping_add(1);
                if self.exp_cnt != self.exp_period {
                    return;
                }
            }
            self.exp_cnt = 0;
            if self.hold_zero {
                return;
            }
            match self.state {
                EnvState::Decay => {
                    if self.env != (self.sr >> 4) * 0x11 {
                        self.env = self.env.wrapping_sub(1);
                    }
                }
                _ => self.env = self.env.wrapping_sub(1),
            }
        }
        self.exp_period = match self.env {
            0xFF => 1,
            0x5D => 2,
            0x36 => 4,
            0x1A => 8,
            0x0E => 16,
            0x06 => 30,
            0x00 => {
                // Only counting down freezes the counter at zero: an attack that starts
                // at $FF (gate retriggered during sustain F with a slow release) wraps
                // to $00 and climbs on, and decay/release must still count afterwards
                // (else the voice sticks at $FF – Giana Sisters' jump sound).
                if self.state != EnvState::Attack {
                    self.hold_zero = true;
                }
                1
            }
            _ => self.exp_period,
        };
    }

    #[inline]
    fn clock_env(&mut self) {
        self.env_prev = self.env;
        // Gate and state flag pipelines only move for a few cycles after a change.
        if self.busy > 0 {
            self.busy -= 1;
            self.gate_hist = (self.gate_hist << 1) | (self.ctrl & GATE);
            let g = (self.gate_hist >> GATE_DELAY) & 1 != 0;
            if g != self.gate_seen {
                self.gate_seen = g;
                if g {
                    self.hold_zero = false;
                    self.state = EnvState::Attack;
                } else {
                    self.state = EnvState::Release;
                }
                self.busy = 8;
            }
            // Flag histories (bit k = k cycles ago).
            self.att_hist = (self.att_hist << 1) | (self.state == EnvState::Attack) as u8;
            self.rel_hist = (self.rel_hist << 1) | (self.state == EnvState::Release) as u8;
            self.period_dirty = true;
        }
        // The rate period follows the state late: release by 1 cycle, attack by 2 –
        // a note start spends one cycle at the decay rate (env_test_ra_0100).
        if self.period_dirty {
            self.period_dirty = false;
            let att = (self.att_hist >> 2) & 1 != 0;
            let rel = (self.rel_hist >> 1) & 1 != 0;
            let nib = if att {
                self.ad >> 4
            } else if rel {
                self.sr & 0x0F
            } else {
                self.ad & 0x0F
            };
            self.period = RATE_PERIOD[nib as usize];
        }
        let period = self.period;
        // Counts 0..=period (period + 1 cycles per step); a period lowered below the
        // counter makes it run through $7FFF and wrap first (ADSR delay bug).
        if self.rate_cnt != period {
            self.rate_cnt = (self.rate_cnt + 1) & 0x7FFF;
            return;
        }
        self.rate_cnt = 0;
        // The exponential counter is bypassed while the attack flag (1 cycle late)
        // is still set: a release can step at once (env_test_ar_1).
        let bypass = (self.att_hist >> 1) & 1 != 0;
        self.env_step(bypass);
    }

    fn write_ctrl(&mut self, v: u8) {
        let old = self.ctrl;
        self.ctrl = v;
        self.update_sel();
        if (old ^ v) & GATE != 0 {
            self.busy = 8;
        }
        if v & TEST != 0 {
            self.acc = 0;
        } else if old & TEST != 0 {
            // Release: phase 1 still runs in this cycle, then phase 2 follows (the
            // latch becomes active). The latched destination already sees the new
            // waveform's output lines; the shift source does not (wb_testsuite real-HW
            // references + samplings of two chips each: 8→9 shifts unpulled and pulls
            // the result, 9→B pulls source and result).
            // 6581: the source sees only the waveforms selected both before and after
            // the write (9→A unpulled, 9→B pulled). 8580: a source line is pulled when
            // both the old and the new output pull it (9→A and A→9 pulled, 9→8 not).
            let dst = self.wave_value(0);
            let src = if !self.noise_combo {
                dst
            } else if self.model == SidModel::Mos8580 {
                self.out | dst
            } else {
                self.ctrl = (old & v & 0xF0) | (v & 0x0F);
                self.update_sel();
                let src = if self.noise_combo {
                    self.wave_value(0)
                } else {
                    0xFFF
                };
                self.ctrl = v;
                self.update_sel();
                src
            };
            self.release_phase = true;
            self.noise_phase1_split(src, dst);
            self.release_phase = false;
            self.test_cycles = 0;
            self.noise_pipe = 2;
        }
    }
}

#[derive(Clone, Debug)]
pub struct Sid {
    pub voices: [Voice; 3],
    /// Voice 3 waveform output of the previous cycle (the 8580's OSC3 shows it).
    osc3_prev: u16,
    pub fc: u16,
    pub res_filt: u8,
    pub mode_vol: u8,
    /// Voice 3 off ($D418 bit 7) and not routed to the filter.
    v3_mute: bool,
    /// 8580 digi boost (hardware mod): extra mixer DC so $D418 writes are audible.
    digiboost: bool,
    /// POT inputs (M6d S3, measured on the U64 with real paddles/1351): counts the
    /// external circuit produces now (255 = open). The chip measures in 512-cycle
    /// periods (256 discharge, 256 count); the register takes the counter value the
    /// moment the capacitor reaches the threshold (255 at the end of a count without a
    /// trip). An input change mid-count keeps charging from the reached level:
    /// RC charging makes the remaining time (1 − progress) × new count. State per axis
    /// as of `pot_t` (lazy, see [`PotAxis`]).
    pot_in: [u8; 2],
    pot_axis: [PotAxis; 2],
    pot_t: u64,
    /// Mask for voice 3's waveform output into the mixer (0 while muted).
    v3_keep: usize,
    /// Some voice uses hard sync or ring modulation (voices clocked in lockstep).
    lockstep: bool,
    /// Static analog output: DACs, voice/mixer DC, mixer load, volume stage.
    pub output: Output,
    pub filter: Filter,
    /// Voice output masks (0 / −1): unfiltered into the mixer, routed into the filter.
    direct_mask: [i32; 3],
    filter_mask: [i32; 3],
    filter_on: bool,
    /// DC of the current routing: direct path (unrouted voices + mixer) and filter input.
    direct_dc: i32,
    routed_dc: i32,
    /// Unfiltered mixer input summed since the last `flush_mix`, and its cycle count.
    direct: i64,
    mix_n: u32,
    /// `mix_n` up to which the direct-path DC is already in `direct`.
    dc_mark: u32,
    /// Cycle the chip has been clocked up to (exclusive).
    pub time: u64,
    bus_value: u8,
    bus_time: u64,
    /// Output sample rate (Hz), 0 = no samples collected.
    rate: u32,
    phase: u64,
    clock: ClockHz,
    /// Volume-stage output summed over the cycles of the current sample (U · 2^20).
    sum: f64,
    n: u32,
    hp_a: f64,
    hp_x: f64,
    hp_y: f64,
    /// Board stage selection and its low-pass (coefficient 0 = no low-pass).
    board: Board,
    lp: BoardLp,
    samples: Vec<f32>,
    /// Per-voice tap for an oscilloscope (off unless the host asks).
    pub scope: Scope,
    /// Voice mixer (#40): the host's mute/solo and panorama, and what follows from it.
    mixer: Mixer,
    tap: Tap,
}

/// Host-side voice mixer (#40): mute/solo per voice and for digis, stereo panorama.
/// A listening aid, not machine state – never saved, and with everything audible and
/// no panorama the output is exactly the chip's.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Mixer {
    /// Audible parts: bits 0-2 = voices 1-3, bit 3 = digis (off = the volume stage
    /// stays at 15: $D418 digis and volume fades are gone).
    pub on: u8,
    /// Panorama per voice, −1 (left) … 1 (right); `None` = mono.
    pub pan: Option<[f32; 3]>,
}

impl Default for Mixer {
    fn default() -> Mixer {
        Mixer { on: 0xF, pan: None }
    }
}

/// What the mixer makes of the routing (recomputed lazily, never saved): effective
/// voice masks, the side signal (L − R) / 2 of the panorama and its output stage.
#[derive(Clone, Debug)]
struct Tap {
    stale: bool,
    direct_mask: [i32; 3],
    filter_mask: [i32; 3],
    stereo: bool,
    /// Pan per voice in 1/256 (−256 … 256), and of the filter output (mean of the
    /// audible routed voices – the analog filter can't be split).
    pan: [i64; 3],
    filter_pan: f64,
    /// Side input of the direct path since the last flush (× 256), side sample sum.
    side: i64,
    sum: f64,
    hp_x: f64,
    hp_y: f64,
    lp: BoardLp,
    samples: Vec<f32>,
}

impl Default for Tap {
    fn default() -> Tap {
        Tap {
            stale: true,
            direct_mask: [0; 3],
            filter_mask: [0; 3],
            stereo: false,
            pan: [0; 3],
            filter_pan: 0.0,
            side: 0,
            sum: 0.0,
            hp_x: 0.0,
            hp_y: 0.0,
            lp: BoardLp::default(),
            samples: Vec::new(),
        }
    }
}

impl crate::state::Field for Mixer {
    fn field(&mut self, _: &mut crate::state::Snap) {}
}

impl crate::state::Field for Tap {
    fn field(&mut self, _: &mut crate::state::Snap) {}
}

/// Oscilloscope tap (#39): each voice's digital output (waveform × envelope, before
/// the mixer and filter) once per output sample. A view of the chip, not machine
/// state – never saved, off by default, so the sound path is unchanged.
#[derive(Clone, Debug, Default)]
pub struct Scope {
    pub on: bool,
    pub voices: [Vec<i16>; 3],
}

impl crate::state::Field for Scope {
    fn field(&mut self, _: &mut crate::state::Snap) {}
}

impl Default for Sid {
    fn default() -> Self {
        Sid::new()
    }
}

impl Sid {
    pub fn new() -> Sid {
        let mut sid = Sid {
            voices: Default::default(),
            osc3_prev: 0,
            fc: 0,
            res_filt: 0,
            mode_vol: 0,
            v3_mute: false,
            digiboost: false,
            pot_in: [0xFF; 2],
            pot_axis: [PotAxis::POWER_ON; 2],
            pot_t: 0,
            v3_keep: usize::MAX,
            lockstep: false,
            output: Output::new(OUTPUT_6581),
            filter: Filter::new(FILTER_6581),
            direct_mask: [-1; 3],
            filter_mask: [0; 3],
            filter_on: false,
            direct_dc: 0,
            routed_dc: 0,
            direct: 0,
            mix_n: 0,
            dc_mark: 0,
            time: 0,
            bus_value: 0,
            bus_time: 0,
            rate: 0,
            phase: 0,
            clock: ClockHz(CLOCK_HZ),
            sum: 0.0,
            n: 0,
            hp_a: 0.0,
            hp_x: 0.0,
            hp_y: 0.0,
            board: Board::Auto,
            lp: BoardLp::default(),
            samples: Vec::new(),
            scope: Scope::default(),
            mixer: Mixer::default(),
            tap: Tap::default(),
        };
        let scale = [0, 1, 2].map(|i| sid.output.out_scale(i));
        sid.filter.set_out_scale(scale);
        sid.update_routing();
        sid
    }

    /// RES line: registers and voice state cleared; time base, profiles and the sample
    /// stream keep going.
    pub fn reset(&mut self) {
        let keep = (
            self.time,
            self.clock,
            self.rate,
            self.phase,
            self.hp_a,
            self.lp,
            self.board,
            self.digiboost,
        );
        let samples = std::mem::take(&mut self.samples);
        let scope = std::mem::take(&mut self.scope);
        let mixer = self.mixer;
        let model = self.model();
        let filter = *self.filter.profile;
        let output = self.output.clone();
        *self = Sid::new();
        (
            self.time,
            self.clock,
            self.rate,
            self.phase,
            self.hp_a,
            self.lp,
            self.board,
            self.digiboost,
        ) = keep;
        self.filter = Filter::new(filter);
        self.output = output;
        self.samples = samples;
        self.scope = scope;
        self.mixer = mixer;
        self.set_model(model);
    }

    pub fn model(&self) -> SidModel {
        self.voices[0].model
    }

    /// Switch the chip revision (a different chip in the socket; the host power-cycles
    /// for a clean start).
    pub fn set_model(&mut self, model: SidModel) {
        for v in &mut self.voices {
            v.model = model;
            v.update_sel();
        }
        let (profile, filter) = match model {
            SidModel::Mos6581 => (OUTPUT_6581, FILTER_6581),
            SidModel::Mos8580 => (OUTPUT_8580, FILTER_8580),
        };
        self.output = Output::new(profile);
        self.filter = Filter::new(filter);
        // The new filter starts at the PAL clock: keep the cutoff in Hz on NTSC.
        self.filter.set_clock(self.clock.0);
        self.filter
            .set(self.fc, self.res_filt >> 4, (self.mode_vol >> 4) & 7);
        self.filter
            .set_out_scale([0, 1, 2].map(|i| self.output.out_scale(i)));
        self.update_routing();
        self.update_board();
    }

    /// New POT input counts from `now` on (only call on a change).
    pub fn set_pot_input(&mut self, v: [u8; 2], now: u64) {
        if v != self.pot_in {
            for axis in 0..2 {
                self.pot_axis[axis] =
                    self.pot_axis[axis].advance(self.pot_in[axis], self.pot_t, now);
            }
            self.pot_in = v;
            self.pot_t = now;
        }
    }

    /// POTX (0) / POTY (1) as read at `now`.
    fn pot(&self, axis: usize, now: u64) -> u8 {
        self.pot_axis[axis]
            .advance(self.pot_in[axis], self.pot_t, now)
            .reg
    }

    /// Digi boost (the common 8580 hardware mod, a DC into the mixer so volume-register
    /// digis play); off by default, works on both models.
    pub fn set_digiboost(&mut self, on: bool) {
        if on != self.digiboost {
            self.digiboost = on;
            self.update_routing();
        }
    }

    pub fn digiboost(&self) -> bool {
        self.digiboost
    }

    /// Select the board output stage (`Auto` follows the chip model).
    pub fn set_board(&mut self, board: Board) {
        self.board = board;
        self.update_board();
    }

    pub fn board(&self) -> Board {
        self.board
    }

    /// Low-pass for the current board and sample rate.
    fn update_board(&mut self) {
        self.lp = match self.board.resolve(self.model()) {
            Board::Off => BoardLp::default(),
            _ if self.rate == 0 => BoardLp::default(),
            _ => BoardLp::new(BOARD_LP_HZ, self.rate as f64),
        };
        self.tap.lp = self.lp;
    }

    /// Chip clock in Hz.
    pub fn clock_hz(&self) -> u64 {
        self.clock.0
    }

    /// Set the chip clock (Hz): output sample timing and the filter's cutoff follow.
    pub fn set_clock(&mut self, hz: u64) {
        if self.clock.0 != hz {
            self.clock = ClockHz(hz);
            self.phase %= hz;
            self.filter.set_clock(hz);
        }
    }

    /// Output sample rate (0 = not collecting).
    pub fn sample_rate(&self) -> u32 {
        self.rate
    }

    /// Start (rate > 0) or stop (0) collecting output samples at `rate` Hz.
    pub fn set_sample_rate(&mut self, rate: u32) {
        self.rate = rate;
        if rate > 0 {
            let rc = 1.0 / (2.0 * std::f64::consts::PI * BOARD_HP_HZ);
            let dt = 1.0 / rate as f64;
            self.hp_a = rc / (rc + dt);
        }
        self.update_board();
        self.hp_x = 0.0;
        self.hp_y = 0.0;
        self.lp.clear();
        self.phase = 0;
        self.direct = 0;
        self.mix_n = 0;
        self.dc_mark = 0;
        self.filter.take();
        self.sum = 0.0;
        self.n = 0;
        self.tap.hp_x = 0.0;
        self.tap.hp_y = 0.0;
        self.tap.side = 0;
        self.tap.sum = 0.0;
    }

    /// Change a running sample rate slightly (host drift control) without resetting
    /// the output filter or the sample phase, so the stream stays click-free.
    pub fn retune_sample_rate(&mut self, rate: u32) {
        if self.rate > 0 && rate > 0 {
            self.rate = rate;
        }
    }

    /// Take over `other`'s time base and sample grid (rate, phase): from here on both
    /// chips emit their samples in the same cycles (an extra SID next to the first).
    pub fn follow_timing(&mut self, other: &Sid) {
        self.set_clock(other.clock.0);
        self.set_sample_rate(other.rate);
        self.time = other.time;
        self.phase = other.phase;
        self.pot_t = other.time;
    }

    /// Collected samples (mono, -1..1); the host drains them regularly.
    pub fn take_samples(&mut self) -> Vec<f32> {
        std::mem::take(&mut self.samples)
    }

    /// The side signal (L − R) / 2 of the samples taken last (empty while mono):
    /// left = sample + side, right = sample − side.
    pub fn take_side(&mut self) -> Vec<f32> {
        std::mem::take(&mut self.tap.samples)
    }

    pub fn mixer(&self) -> Mixer {
        self.mixer
    }

    /// Set the voice mixer (#40); takes effect from the next cycle.
    pub fn set_mixer(&mut self, m: Mixer) {
        if m != self.mixer {
            self.mixer = m;
            self.tap.stale = true;
        }
    }

    /// Effective masks and panorama from the routing and the mixer.
    #[cold]
    fn refresh_tap(&mut self) {
        let t = &mut self.tap;
        t.stale = false;
        let on = self.mixer.on;
        for i in 0..3 {
            let keep = if on & (1 << i) != 0 { -1 } else { 0 };
            t.direct_mask[i] = self.direct_mask[i] & keep;
            t.filter_mask[i] = self.filter_mask[i] & keep;
        }
        let stereo = self.mixer.pan.is_some();
        if stereo && !t.stereo {
            t.side = 0;
            t.sum = 0.0;
            t.hp_x = 0.0;
            t.hp_y = 0.0;
            t.lp = self.lp;
            t.lp.clear();
        }
        t.stereo = stereo;
        if !stereo {
            t.samples = Vec::new();
        }
        let pan = self.mixer.pan.unwrap_or([0.0; 3]);
        // A voice at p goes (1 − p) left, (1 + p) right: side = −p · voice.
        t.pan = pan.map(|p| (-p.clamp(-1.0, 1.0) * 256.0).round() as i64);
        let routed: Vec<f32> = (0..3)
            .filter(|&i| t.filter_mask[i] != 0)
            .map(|i| pan[i].clamp(-1.0, 1.0))
            .collect();
        t.filter_pan = if routed.is_empty() {
            0.0
        } else {
            -(routed.iter().sum::<f32>() as f64) / routed.len() as f64
        };
    }

    /// One φ2 cycle; `SAMPLE` = collect output samples, `STEREO` = the side signal too.
    #[inline(always)]
    fn clock<const SAMPLE: bool, const STEREO: bool>(&mut self) {
        self.osc3_prev = self.voices[2].out;
        if self.lockstep {
            self.clock_lockstep();
        } else {
            // No hard sync / ring modulation: the voices are independent.
            for v in &mut self.voices {
                if v.ctrl & TEST != 0 {
                    v.clock_noise(false);
                } else {
                    let old = v.acc;
                    v.acc = (old + v.freq as u32) & 0xFF_FFFF;
                    v.clock_noise(old & 0x08_0000 == 0 && v.acc & 0x08_0000 != 0);
                }
                v.clock_wave(0);
                v.clock_env();
            }
        }
        if SAMPLE {
            self.mix::<STEREO>();
        }
    }

    /// One cycle of all voices in lockstep (hard sync, ring modulation).
    #[inline(always)]
    fn clock_lockstep(&mut self) {
        // Oscillators.
        for v in &mut self.voices {
            if v.ctrl & TEST != 0 {
                v.msb_rising = false;
                v.clock_noise(false);
                continue;
            }
            let old = v.acc;
            v.acc = (old + v.freq as u32) & 0xFF_FFFF;
            v.msb_rising = old & 0x80_0000 == 0 && v.acc & 0x80_0000 != 0;
            v.clock_noise(old & 0x08_0000 == 0 && v.acc & 0x08_0000 != 0);
        }
        // Hard sync: voice i is synced by voice (i + 2) % 3.
        let rising = [
            self.voices[0].msb_rising,
            self.voices[1].msb_rising,
            self.voices[2].msb_rising,
        ];
        for i in 0..3 {
            if self.voices[i].ctrl & SYNC != 0 && rising[(i + 2) % 3] {
                self.voices[i].acc = 0;
            }
        }
        let accs = [self.voices[0].acc, self.voices[1].acc, self.voices[2].acc];
        for (i, v) in self.voices.iter_mut().enumerate() {
            v.clock_wave(accs[(i + 2) % 3]);
            v.clock_env();
        }
    }

    /// `k` cycles have been mixed; emit a sample if one is due.
    #[inline(always)]
    fn sample(&mut self, k: u32) {
        self.mix_n += k;
        self.n += k;
        self.phase += k as u64 * self.rate as u64;
        if self.phase >= self.clock.0 {
            self.phase -= self.clock.0;
            self.flush_mix();
            let mut x = self.sum / (self.n as f64 * UNIT) * OUTPUT_LEVEL;
            // Board stage: RC low-pass, then the coupling capacitor (high-pass).
            if self.lp.on {
                x = self.lp.run(x);
            }
            self.hp_y = self.hp_a * (self.hp_y + x - self.hp_x);
            self.hp_x = x;
            self.samples.push(self.hp_y as f32);
            if self.tap.stereo {
                self.side_sample();
            }
            if self.scope.on {
                self.tap_scope();
            }
            self.sum = 0.0;
            self.n = 0;
        }
    }

    /// The side signal's sample: same scale and board stages as the sum.
    #[cold]
    #[inline(never)]
    fn side_sample(&mut self) {
        let t = &mut self.tap;
        let mut x = t.sum / (self.n as f64 * UNIT) * OUTPUT_LEVEL;
        if t.lp.on {
            x = t.lp.run(x);
        }
        t.hp_y = self.hp_a * (t.hp_y + x - t.hp_x);
        t.hp_x = x;
        t.samples.push(t.hp_y as f32);
        t.sum = 0.0;
    }

    /// One oscilloscope point per voice: waveform centred, scaled by the envelope.
    #[cold]
    #[inline(never)]
    fn tap_scope(&mut self) {
        for (v, buf) in self.voices.iter().zip(&mut self.scope.voices) {
            let x = (v.out as i32 & 0xFFF) - 2048;
            buf.push(((x * v.env as i32) >> 4) as i16);
        }
    }

    /// Fold the accumulated mixer input (unfiltered voices + mixer DC + filter output)
    /// through the mixer load and the volume stage into the sample sum. Both are linear
    /// (affine) for a fixed register setting, so this runs once per sample and before
    /// every write that changes them.
    fn flush_mix(&mut self) {
        let n = std::mem::take(&mut self.mix_n);
        let dc = self.direct_dc as i64 * (n - std::mem::take(&mut self.dc_mark)) as i64;
        let filtered = self.filter.take();
        let total = std::mem::take(&mut self.direct) + dc + filtered;
        let p = &self.output.profile;
        // Digis muted: the volume stage stays at 15, so $D418 writes are inaudible
        // (volume fades too – the voices' zero levels go through the same stage).
        let vol = if self.mixer.on & 8 != 0 {
            (self.mode_vol & 0x0F) as usize
        } else {
            15
        };
        if n == 0 {
            return;
        }
        // The mixer compresses its (mean) input level – per flush segment, which is
        // close enough at ~20 cycles per sample.
        let nf = n as f64 * UNIT;
        let inv = self.output.inv_load((self.mode_vol >> 4) & 7);
        let u0 = total as f64 * inv / nf;
        let u = self.output.compress(u0);
        self.sum += (p.vol_gain[vol] * u + p.vol_offset[vol]) * p.out_gain * nf;
        if self.tap.stereo {
            let t = &mut self.tap;
            let side = std::mem::take(&mut t.side) as f64 / 256.0 + filtered as f64 * t.filter_pan;
            let du = side * inv / nf;
            let o = &self.output;
            let half = (o.compress(u0 + du) - o.compress(u0 - du)) / 2.0;
            t.sum += p.vol_gain[vol] * half * p.out_gain * nf;
        }
    }

    /// Add this cycle's mixer input: unfiltered voices to `direct`, routed
    /// voices into the filter. Voice 3 off (unrouted voice 3 only) forces its waveform
    /// to zero – the envelope term and the voice DC stay (6581 level measurements).
    #[inline(always)]
    fn mix<const STEREO: bool>(&mut self) {
        let out = &self.output;
        let v = &self.voices;
        let x3 = v[2].out as usize & self.v3_keep;
        let o = [
            out.env[v[0].env as usize] as i32 * out.wave[v[0].out as usize & 0xFFF] as i32,
            out.env[v[1].env as usize] as i32 * out.wave[v[1].out as usize & 0xFFF] as i32,
            out.env[v[2].env as usize] as i32 * out.wave[x3 & 0xFFF] as i32,
        ];
        // The direct-path DC and the cycle count are added per segment (`clock_to`,
        // `flush_mix`).
        let [m0, m1, m2] = self.tap.direct_mask;
        let d = [o[0] & m0, o[1] & m1, o[2] & m2];
        self.direct += (d[0] + d[1] + d[2]) as i64;
        if STEREO {
            let p = self.tap.pan;
            self.tap.side += d[0] as i64 * p[0] + d[1] as i64 * p[1] + d[2] as i64 * p[2];
        }
        if self.filter_on {
            let [f0, f1, f2] = self.tap.filter_mask;
            // Block count per segment (`clock_to`).
            self.filter
                .clock_free(self.routed_dc + (o[0] & f0) + (o[1] & f1) + (o[2] & f2));
        } else if !self.filter.idle() {
            // Nothing routed: the states decay, then the filter is skipped.
            self.filter.clock(0);
        } else {
            self.filter.clear();
        }
    }

    /// Recompute the routing masks after $D417/$D418 writes or a model change.
    fn update_routing(&mut self) {
        let routed = self.res_filt & 7;
        for i in 0..3 {
            let on = routed & (1 << i) != 0;
            self.filter_mask[i] = if on { -1 } else { 0 };
            self.direct_mask[i] = if on { 0 } else { -1 };
        }
        // Voice 3 off: the 6581 forces the waveform to 0 (envelope term and DC stay),
        // the 8580 drops the whole voice signal (M6d S1, `dc1` 3off_*).
        let full_mute = self.model() == SidModel::Mos8580;
        self.v3_keep = if self.v3_mute && !full_mute {
            0
        } else {
            usize::MAX
        };
        if self.v3_mute && full_mute {
            self.direct_mask[2] = 0;
        }
        let n = routed.count_ones();
        // Cycles mixed so far keep the old direct-path DC.
        self.direct += self.direct_dc as i64 * (self.mix_n - self.dc_mark) as i64;
        self.dc_mark = self.mix_n;
        self.direct_dc =
            self.output.direct_dc[3 - n as usize] + if self.digiboost { DIGIBOOST_DC } else { 0 };
        self.routed_dc = n as i32 * self.output.filter_dc;
        self.filter_on = routed != 0;
        self.filter.set_routed(routed.count_ones() as u8);
        self.tap.stale = true;
    }

    /// Run all cycles before `now`.
    #[inline]
    pub fn clock_to(&mut self, now: u64) {
        if self.time >= now {
            return;
        }
        let n = now - self.time;
        if self.tap.stale {
            self.refresh_tap();
        }
        if self.rate == 0 {
            for _ in 0..n {
                self.clock::<false, false>();
            }
        } else {
            // Segments up to the next output sample: no sample bookkeeping per cycle.
            let rate = self.rate as u64;
            let mut left = n;
            while left > 0 {
                // phase < clock, so at least one cycle is needed.
                let mut k = (self.clock.0 - self.phase).div_ceil(rate).min(left);
                // A routed filter counts its level blocks per segment.
                let routed = self.filter_on;
                if routed {
                    k = k.min(self.filter.block_left() as u64);
                }
                if self.tap.stereo {
                    for _ in 0..k {
                        self.clock::<true, true>();
                    }
                } else {
                    for _ in 0..k {
                        self.clock::<true, false>();
                    }
                }
                if routed {
                    self.filter.advance(k as u32);
                }
                self.sample(k as u32);
                left -= k;
            }
        }
        self.time = now;
    }

    /// Register value at `now` (state already caught up); `true` = a readable
    /// register, else the decaying bus value.
    fn value(&self, reg: u8, now: u64) -> (u8, bool) {
        match reg & 0x1F {
            0x19 | 0x1A => (self.pot(((reg & 1) ^ 1) as usize, now), true),
            0x1B => {
                let v = &self.voices[2];
                let out = match v.model {
                    SidModel::Mos6581 => v.out,
                    // One cycle more read latency than the 6581 (U64 sweeps, verify).
                    SidModel::Mos8580 => self.osc3_prev,
                };
                ((out >> 4) as u8, true)
            }
            // ENV3 shows the previous cycle's envelope value.
            0x1C => (self.voices[2].env_prev, true),
            _ if now.wrapping_sub(self.bus_time) < BUS_DECAY_CYCLES => (self.bus_value, false),
            _ => (0, false),
        }
    }

    fn read_reg(&mut self, reg: u8, now: u64) -> u8 {
        let (v, valid) = self.value(reg, now);
        if valid {
            // Valid reads refresh the internal data bus too (VICE busvalue).
            self.bus_value = v;
            self.bus_time = now;
        }
        v
    }

    /// CPU read in cycle `now`.
    pub fn read(&mut self, reg: u8, now: u64) -> u8 {
        self.clock_to(now);
        self.read_reg(reg, now)
    }

    /// Read without the bus refresh, catching the chip up (same value as `peek`, no
    /// clone – for RDY-stalled CPU reads).
    pub fn peek_mut(&mut self, reg: u8, now: u64) -> u8 {
        self.clock_to(now);
        self.value(reg, now).0
    }

    /// The write-only registers $D400-$D418 as last written (snapshot export).
    pub fn regs(&self) -> [u8; 25] {
        let mut r = [0u8; 25];
        for (i, v) in self.voices.iter().enumerate() {
            let b = i * 7;
            r[b..b + 7].copy_from_slice(&[
                v.freq as u8,
                (v.freq >> 8) as u8,
                v.pw as u8,
                (v.pw >> 8) as u8,
                v.ctrl,
                v.ad,
                v.sr,
            ]);
        }
        r[21] = (self.fc & 7) as u8;
        r[22] = (self.fc >> 3) as u8;
        r[23] = self.res_filt;
        r[24] = self.mode_vol;
        r
    }

    /// Side-effect-free read (debugger): runs a copy up to `now`.
    pub fn peek(&self, reg: u8, now: u64) -> u8 {
        let mut copy = self.clone();
        copy.rate = 0;
        copy.samples = Vec::new();
        copy.read(reg, now)
    }

    /// CPU write in cycle `now`.
    pub fn write(&mut self, reg: u8, value: u8, now: u64) {
        self.clock_to(now);
        self.bus_value = value;
        self.bus_time = now;
        let reg = reg & 0x1F;
        if reg < 0x15 {
            let v = &mut self.voices[(reg / 7) as usize];
            match reg % 7 {
                0 => {
                    v.freq = (v.freq & 0xFF00) | value as u16;
                }
                1 => {
                    v.freq = (v.freq & 0x00FF) | (value as u16) << 8;
                }
                2 => v.pw = (v.pw & 0xF00) | value as u16,
                3 => v.pw = (v.pw & 0x0FF) | ((value as u16 & 0x0F) << 8),
                4 => {
                    v.write_ctrl(value);
                    self.lockstep = self.voices.iter().any(|v| v.ctrl & (SYNC | RING) != 0);
                }
                5 => {
                    v.ad = value;
                    v.period_dirty = true;
                }
                _ => {
                    v.sr = value;
                    v.period_dirty = true;
                }
            }
            return;
        }
        if self.rate > 0 {
            self.flush_mix();
        }
        match reg {
            0x15 => self.fc = (self.fc & 0x7F8) | (value as u16 & 0x07),
            0x16 => self.fc = (self.fc & 0x007) | (value as u16) << 3,
            0x17 => self.res_filt = value,
            0x18 => self.mode_vol = value,
            _ => {}
        }
        if reg == 0x17 || reg == 0x18 {
            self.v3_mute = self.mode_vol & 0x80 != 0 && self.res_filt & 0x04 == 0;
            self.update_routing();
        }
        self.filter
            .set(self.fc, self.res_filt >> 4, (self.mode_vol >> 4) & 7);
    }
}

crate::fields!(BoardLp {
    on,
    b0,
    b1,
    a1,
    x1,
    y1
});
crate::unit_enum!(Board {
    Auto,
    B250407,
    B250469,
    Off
});
crate::unit_enum!(SidModel { Mos6581, Mos8580 });
crate::unit_enum!(EnvState {
    Attack,
    Decay,
    Release
});

crate::fields!(Voice {
    freq,
    pw,
    ctrl,
    ad,
    sr,
    acc,
    lfsr,
    noise_latch,
    noise_pipe,
    test_cycles,
    wave0_cycles,
    msb_rising,
    out,
    env,
    state,
    rate_cnt,
    exp_cnt,
    exp_period,
    hold_zero,
    gate_hist,
    gate_seen,
    env_prev,
    att_hist,
    rel_hist,
    m_tri,
    m_saw,
    m_pulse,
    m_noise,
    ring,
    table,
    saw_pulldown,
    noise_combo,
    model,
    noise_cache,
    release_phase,
    period,
    period_dirty,
    busy,
    pulse_prev,
});

/// One POT axis of the SID: register, charge progress in the current count (1 << 16 =
/// threshold) and whether the comparator already tripped in this count.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PotAxis {
    reg: u8,
    prog: u32,
    tripped: bool,
}

const POT_FULL: u64 = 1 << 16;

impl PotAxis {
    const POWER_ON: PotAxis = PotAxis {
        reg: 0xFF,
        prog: 0,
        tripped: false,
    };

    /// State at cycle `to`, starting at `from` with input count `input` (255 = open,
    /// never trips) all the way. Cycles `p*512 .. p*512+256` discharge, the next 256
    /// count (counter value k = cycle − p*512 − 256).
    fn advance(mut self, input: u8, from: u64, to: u64) -> PotAxis {
        let mut t = from;
        // A full count with a constant input leaves reg = input: once one lies between
        // `from` and the start of `to`'s period, continue from there.
        let c = from / 512 * 512 + 256;
        let first = if c >= from { c } else { c + 512 };
        let last = to / 512 * 512;
        if first + 256 <= last {
            self.reg = input;
            self.prog = 0;
            self.tripped = false;
            t = last;
        }
        while t < to {
            let base = t / 512 * 512;
            let count = base + 256;
            if t < count {
                // discharge: the cap is empty when counting starts
                self.prog = 0;
                self.tripped = false;
                t = count.min(to);
                continue;
            }
            let end = (base + 512).min(to);
            let k = t - count;
            if !self.tripped {
                if input == 0xFF {
                    self.prog = 0;
                } else if input == 0 || self.prog as u64 >= POT_FULL {
                    self.reg = k as u8;
                    self.tripped = true;
                } else {
                    let left = POT_FULL - self.prog as u64;
                    let trip = k + (left * input as u64).div_ceil(POT_FULL);
                    if count + trip < end {
                        self.reg = trip.min(255) as u8;
                        self.tripped = true;
                        self.prog = POT_FULL as u32;
                    } else {
                        let d = end - t;
                        self.prog =
                            (self.prog as u64 + d * POT_FULL / input as u64).min(POT_FULL) as u32;
                    }
                }
                if end == base + 512 && !self.tripped {
                    // count ran out
                    self.reg = 0xFF;
                }
            }
            t = end;
        }
        self
    }
}

crate::fields!(PotAxis { reg, prog, tripped });

impl crate::state::Blank for PotAxis {
    fn blank() -> Self {
        PotAxis::POWER_ON
    }
}

crate::fields!(Sid {
    voices,
    osc3_prev,
    fc,
    res_filt,
    mode_vol,
    v3_mute,
    digiboost,
    pot_in,
    pot_axis,
    pot_t,
    v3_keep,
    lockstep,
    output,
    filter,
    direct_mask,
    filter_mask,
    filter_on,
    direct_dc,
    routed_dc,
    direct,
    mix_n,
    dc_mark,
    time,
    bus_value,
    bus_time,
    rate,
    phase,
    clock,
    sum,
    n,
    hp_a,
    hp_x,
    hp_y,
    board,
    lp,
    samples,
    scope,
    mixer,
    tap,
});

#[cfg(test)]
mod tests {
    use super::*;

    /// An NTSC chip clock survives the RES line and a model switch (both rebuild the
    /// filter; it used to fall back to the PAL clock – cutoff 3.8 % high on NTSC).
    #[test]
    fn clock_survives_reset_and_model_switch() {
        const NTSC: u64 = 1_022_727;
        let mut s = Sid::new();
        s.set_clock(NTSC);
        s.reset();
        assert_eq!((s.clock_hz(), s.filter.clock_hz()), (NTSC, NTSC));
        s.set_model(SidModel::Mos8580);
        assert_eq!((s.clock_hz(), s.filter.clock_hz()), (NTSC, NTSC));
        s.set_model(SidModel::Mos6581);
        assert_eq!(s.filter.clock_hz(), NTSC);
    }

    /// The board low-pass follows the analog RC within 0.5 dB up to 20 kHz.
    #[test]
    fn board_lowpass_tracks_rc() {
        for rate in [44_100.0, 48_000.0, 96_000.0] {
            let mut lp = BoardLp::new(BOARD_LP_HZ, rate);
            for f in [0.0, 1000.0, 5000.0, 10_000.0, BOARD_LP_HZ, 20_000.0] {
                if f >= rate / 2.0 {
                    continue;
                }
                lp.clear();
                let n = rate as usize;
                let (mut si, mut sq) = (0.0, 0.0);
                for k in 0..n {
                    let ph = 2.0 * std::f64::consts::PI * f * k as f64 / rate;
                    let y = lp.run(ph.cos());
                    if k >= n / 2 {
                        si += y * ph.cos();
                        sq += y * ph.sin();
                    }
                }
                let amp = if f == 0.0 {
                    si / (n / 2) as f64
                } else {
                    2.0 * (si * si + sq * sq).sqrt() / (n / 2) as f64
                };
                let db = 20.0 * amp.log10();
                let want = -10.0 * (1.0 + (f / BOARD_LP_HZ).powi(2)).log10();
                assert!(
                    (db - want).abs() < 0.5,
                    "rate {rate} f {f}: {db:.2} dB, RC {want:.2} dB"
                );
            }
        }
    }

    fn sid() -> Sid {
        Sid::new()
    }

    /// wb_testsuite sequence on voice 3: register full of 1s, X with the test bit,
    /// release into Y, then `n` single shifts with pure noise; OSC3 after each.
    fn writeback_reads(model: SidModel, x: u8, y: u8, n: usize) -> Vec<u8> {
        let mut s = sid();
        s.set_model(model);
        let v = &mut s.voices[2];
        v.lfsr = 0x7F_FFFF;
        v.noise_cache = v.noise_out();
        let mut t = 10;
        let mut w = |s: &mut Sid, val: u8, dt: u64| {
            t += dt;
            s.write(0x12, val, t);
            t
        };
        w(&mut s, 0x88, 0);
        w(&mut s, x, 20);
        w(&mut s, y, 8);
        let mut out = Vec::new();
        for _ in 0..n {
            w(&mut s, 0x88, 30);
            let at = w(&mut s, 0x80, 6);
            out.push(s.read(0x1B, at + 4));
        }
        out
    }

    /// OSC3 of voice 3 running `ctrl` at freq $1000 (the 12-bit index steps once per
    /// cycle) with pulse width 16, read `k` cycles after the test-bit release.
    fn osc3_after(model: SidModel, ctrl: u8, k: u64) -> u8 {
        let mut s = sid();
        s.set_model(model);
        s.write(0x0F, 0x10, 0);
        s.write(0x10, 16, 0);
        s.write(0x11, 0, 0);
        s.write(0x12, ctrl | TEST, 1);
        s.write(0x12, ctrl, 10);
        s.read(0x1B, 10 + k)
    }

    #[test]
    fn pulse_lags_sawtooth_on_6581() {
        for model in [SidModel::Mos6581, SidModel::Mos8580] {
            // First read where the sawtooth shows index 16 (OSC3 $01).
            let k = (0..64)
                .find(|&k| osc3_after(model, SAW, k) == 0x01)
                .unwrap();
            let lag = model == SidModel::Mos6581;
            assert_eq!(osc3_after(model, PULSE, k), if lag { 0 } else { 0xFF });
            assert_eq!(osc3_after(model, PULSE, k + 1), 0xFF);
        }
    }

    #[test]
    fn noise_writeback_at_test_release() {
        let pulled_after = [0xFE, 0x6C, 0xD8, 0xB5, 0xD8, 0x6A, 0xB1, 0xF8];
        let pulled_both = [0x6C, 0x48, 0x91, 0x91, 0x4A, 0x23, 0xB1, 0x07];
        let none = [0xFE, 0xFC, 0xFC, 0xFC, 0xF8, 0xF8, 0xF8, 0xF8];
        let m = SidModel::Mos6581;
        assert_eq!(writeback_reads(m, 0x88, 0x90, 8), pulled_after);
        assert_eq!(writeback_reads(m, 0x98, 0xA0, 8), pulled_after);
        assert_eq!(writeback_reads(m, 0x98, 0xB0, 8), pulled_both);
        assert_eq!(writeback_reads(m, 0x98, 0x80, 8), none);
        let m = SidModel::Mos8580;
        assert_eq!(writeback_reads(m, 0x88, 0x90, 8), pulled_after);
        assert_eq!(writeback_reads(m, 0x98, 0xA0, 8), pulled_both);
        assert_eq!(writeback_reads(m, 0xA8, 0x90, 8), pulled_both);
        assert_eq!(writeback_reads(m, 0x98, 0x80, 8), none);
    }

    #[test]
    fn voice_fits_a_cache_line() {
        assert!(std::mem::size_of::<Voice>() <= 64);
    }

    #[test]
    fn sawtooth_readback_follows_accumulator() {
        let mut s = sid();
        s.write(0x0F, 0x10, 0); // voice 3 freq $1000
        s.write(0x12, 0x08, 1); // test: acc = 0
        s.write(0x12, 0x20, 2); // saw
        let t = 2 + 0x100;
        assert_eq!(s.read(0x1B, t), ((0x1000u32 * 0x100) >> 16) as u8);
    }

    #[test]
    fn attack_steps_every_period_plus_one() {
        let mut s = sid();
        s.write(0x13, 0x00, 0); // attack 0
        s.write(0x12, 0x01, 0); // gate
        let p = RATE_PERIOD[0] as u64 + 1;
        let e = s.read(0x1C, 100);
        assert_eq!(s.read(0x1C, 100 + 5 * p), e + 5);
    }

    #[test]
    fn adsr_delay_bug_wraps_rate_counter() {
        let mut s = sid();
        s.write(0x13, 0xF0, 0); // slow attack
        s.write(0x12, 0x01, 0);
        // Counter runs past the fast period, then attack 0 is selected.
        s.write(0x13, 0x00, 1000);
        // 1000 → $7FFF, wrap to 0, 8 more increments, then the matching cycle.
        let steps = (0x7FFF - 1000) + 1 + 8 + 1;
        assert_eq!(
            s.read(0x1C, 1000 + steps),
            0,
            "counter wraps through $7FFF first"
        );
        assert_eq!(s.read(0x1C, 1000 + steps + 1), 1);
    }

    #[test]
    fn attack_from_ff_wraps_without_freezing() {
        // Gate retriggered at $FF with a slow release: the attack wraps through $00
        // and climbs on; decay and release must still count down afterwards.
        let mut s = sid();
        s.write(0x13, 0x00, 0); // voice 3: attack 0, decay 0
        s.write(0x14, 0xFF, 0); // sustain F, release F
        s.write(0x12, 0x01, 0); // gate on
        let mut t = 20_000;
        assert_eq!(s.read(0x1C, t), 0xFF);
        s.write(0x12, 0x00, t); // gate off …
        s.write(0x12, 0x01, t + 4); // … and on before a release step
        t += 20_000;
        s.write(0x14, 0x00, t); // sustain 0, release 0
        t += 100_000;
        assert_eq!(s.read(0x1C, t), 0, "decay counts down to sustain 0");
        assert_eq!(s.voices[2].state, EnvState::Decay);
        s.write(0x12, 0x01, t);
        s.write(0x12, 0x00, t + 1);
        assert_eq!(s.read(0x1C, t + 50_000), 0);
    }

    #[test]
    fn hard_sync_resets_target() {
        let mut s = sid();
        s.write(0x01, 0x00, 0);
        s.write(0x08, 0x01, 0); // voice 2 slow
        s.write(0x0B, 0x22, 0); // voice 2 saw + sync (source voice 1)
        s.write(0x00, 0x00, 0);
        s.write(0x01, 0x80, 0); // voice 1 freq $8000: MSB rises every 512 cycles
        s.write(0x04, 0x08, 0); // test: acc = 0
        s.write(0x04, 0x00, 1);
        s.clock_to(257);
        assert_eq!(s.voices[0].acc & 0x80_0000, 0x80_0000);
        assert_eq!(s.voices[1].acc, 0);
    }

    #[test]
    fn noise_lfsr_clocks_on_bit19() {
        let mut s = sid();
        let start = s.voices[0].lfsr;
        s.write(0x01, 0x10, 0); // freq $1000: bit 19 rises every 256 cycles
        s.write(0x04, 0x80, 0);
        s.clock_to(128 + 1);
        assert_ne!(s.voices[0].lfsr, start);
    }

    /// Peak-to-peak output of a 985 Hz square toggle of register `reg` between `a` and
    /// `b`, after `setup` writes (board stage off).
    fn toggle_pp(model: SidModel, boost: bool, setup: &[(u8, u8)], reg: u8, a: u8, b: u8) -> f32 {
        let mut s = sid();
        s.set_model(model);
        s.set_board(Board::Off);
        s.set_digiboost(boost);
        s.set_sample_rate(48_000);
        let mut t = 0;
        for &(r, v) in setup {
            t += 10;
            s.write(r, v, t);
        }
        // let the AC coupling (τ ≈ 0.1 s) settle after the gate
        t += 2_000_000;
        s.clock_to(t);
        s.take_samples();
        for k in 0..400 {
            s.write(reg, if k % 2 == 0 { a } else { b }, t);
            t += 500;
        }
        s.clock_to(t);
        let x = s.take_samples();
        let x = &x[x.len() / 2..];
        x.iter().cloned().fold(f32::MIN, f32::max) - x.iter().cloned().fold(f32::MAX, f32::min)
    }

    /// Voice 3 off: the 6581 forces the waveform to 0 (a voice already at $000 does not
    /// change), the 8580 drops the whole voice (M6d S1, `dc1` 3off_lo).
    #[test]
    fn voice3_off_mutes_the_whole_voice_on_the_8580() {
        // voice 3: sawtooth + test ($000), sustain 15, gate; unit = its $000 → $FFF step
        let setup = [(0x18, 0x0F), (0x13, 0x00), (0x14, 0xF0), (0x12, 0x29)];
        let mut r = [0.0; 2];
        for (i, model) in [SidModel::Mos6581, SidModel::Mos8580]
            .into_iter()
            .enumerate()
        {
            let unit = toggle_pp(model, false, &setup, 0x12, 0x49, 0x29);
            r[i] = toggle_pp(model, false, &setup, 0x18, 0x0F, 0x8F) / unit;
        }
        assert!(r[0] < 0.02, "6581: {}", r[0]);
        assert!((r[1] - 0.58).abs() < 0.05, "8580: {}", r[1]);
    }

    /// $D418 digis are nearly silent on a stock 8580; the digi boost makes them loud.
    #[test]
    fn digiboost_makes_volume_digis_audible_on_the_8580() {
        let quiet = toggle_pp(SidModel::Mos8580, false, &[], 0x18, 0x0F, 0x00);
        let boosted = toggle_pp(SidModel::Mos8580, true, &[], 0x18, 0x0F, 0x00);
        let m6581 = toggle_pp(SidModel::Mos6581, false, &[], 0x18, 0x0F, 0x00);
        assert!(boosted > 5.0 * quiet, "boost {boosted} vs {quiet}");
        // relative to each chip's output level (the 8580 is ~3.5 dB quieter)
        let rel = boosted / (m6581 * OUTPUT_8580.out_gain as f32);
        assert!((rel - 1.0).abs() < 0.3, "boost {boosted} vs 6581 {m6581}");
    }

    /// Two voices (1: low saw, 2: higher pulse), volume 15; `filt` routes voice 1
    /// through the low-pass. One second of samples and side signal.
    fn mixer_run(m: Mixer, filt: bool) -> (Vec<f32>, Vec<f32>) {
        let mut s = sid();
        s.set_sample_rate(48_000);
        s.set_mixer(m);
        let w = |s: &mut Sid, r: u8, v: u8| s.write(r, v, 0);
        for (base, freq, ctrl) in [(0u8, 0x0800u16, 0x21u8), (7, 0x2000, 0x41)] {
            w(&mut s, base, freq as u8);
            w(&mut s, base + 1, (freq >> 8) as u8);
            w(&mut s, base + 3, 0x08);
            w(&mut s, base + 5, 0x00);
            w(&mut s, base + 6, 0xF0);
            w(&mut s, base + 4, ctrl);
        }
        w(&mut s, 0x15, 0);
        w(&mut s, 0x16, 0x40);
        w(&mut s, 0x17, if filt { 0x01 } else { 0 });
        w(&mut s, 0x18, if filt { 0x1F } else { 0x0F });
        s.clock_to(CLOCK_HZ);
        (s.take_samples(), s.take_side())
    }

    /// RMS of the AC part of the second half (the DC blocker has settled).
    fn rms(x: &[f32]) -> f64 {
        let x = &x[x.len() / 2..];
        let mean = x.iter().map(|&v| v as f64).sum::<f64>() / x.len() as f64;
        (x.iter().map(|&v| (v as f64 - mean).powi(2)).sum::<f64>() / x.len() as f64).sqrt()
    }

    /// The mixer with everything on leaves the chip's output bit for bit; the
    /// panorama only adds a side signal, which is silent with every voice centred.
    #[test]
    fn mixer_default_and_centred_pan_keep_the_output() {
        for filt in [false, true] {
            let (plain, side) = mixer_run(Mixer::default(), filt);
            assert!(side.is_empty());
            let centred = Mixer {
                pan: Some([0.0; 3]),
                ..Mixer::default()
            };
            let (mono, side) = mixer_run(centred, filt);
            assert_eq!(plain, mono);
            assert_eq!(side.len(), mono.len());
            assert!(rms(&side) < 1e-9, "{}", rms(&side));
        }
    }

    /// A voice panned hard left: left = sum + side carries it at twice its share,
    /// right = sum − side loses it.
    #[test]
    fn mixer_pans_and_mutes_voices() {
        let only = |on: u8| mixer_run(Mixer { on, pan: None }, false).0;
        let (v1, v2) = (rms(&only(0b1001)), rms(&only(0b1010)));
        assert!(v1 > 0.01 && v2 > 0.01, "{v1} {v2}");
        let none = rms(&only(0b1000));
        // What is left is the DC blocker settling after the start (−40 dB).
        assert!(none < 0.01 * v1, "all voices muted: {none} vs {v1}");
        let (m, side) = mixer_run(
            Mixer {
                on: 0xF,
                pan: Some([-1.0, 0.0, 0.0]),
            },
            false,
        );
        let left: Vec<f32> = m.iter().zip(&side).map(|(a, b)| a + b).collect();
        let right: Vec<f32> = m.iter().zip(&side).map(|(a, b)| a - b).collect();
        let r1 = only(0b1010);
        // Right = voice 2 alone (linear mixer of the 6581 model up to its compression).
        let diff: Vec<f32> = right.iter().zip(&r1).map(|(a, b)| a - b).collect();
        assert!(rms(&diff) < 0.05 * v2, "{} vs {v2}", rms(&diff));
        assert!(rms(&left) > rms(&right));
        // Filtered voice: the filter output follows the routed voice's panorama.
        let (m, side) = mixer_run(
            Mixer {
                on: 0b1001,
                pan: Some([1.0, 0.0, 0.0]),
            },
            true,
        );
        let left: Vec<f32> = m.iter().zip(&side).map(|(a, b)| a + b).collect();
        assert!(rms(&left) < 0.05 * rms(&m), "{} {}", rms(&left), rms(&m));
    }

    /// Muted digis: $D418 volume steps without any voice playing are inaudible.
    #[test]
    fn mixer_mutes_digis() {
        let run = |on: u8| {
            let mut s = sid();
            s.set_sample_rate(48_000);
            s.set_mixer(Mixer { on, pan: None });
            let mut t = 0;
            for i in 0..4000u64 {
                t = i * 250;
                s.write(0x18, (i % 16) as u8, t);
            }
            s.clock_to(t + 1);
            rms(&s.take_samples())
        };
        let (loud, muted) = (run(0xF), run(0x7));
        assert!(loud > 0.01, "{loud}");
        assert!(muted < 0.01 * loud, "{muted} vs {loud}");
    }

    #[test]
    fn samples_at_requested_rate() {
        let mut s = sid();
        s.set_sample_rate(48_000);
        s.clock_to(CLOCK_HZ);
        assert_eq!(s.take_samples().len(), 48_000);
    }
}
