//! Music visuals (#45, M48 S4): SID values drawn over the picture while a tune
//! plays. Each voice leaves a ribbon of its pitch that scrolls to the left (thickness
//! = envelope), a glowing head whose shape shows the waveform, sparks on every
//! attack; the background takes its hue from the filter cutoff and pulses with the
//! resonance. Painted with egui (no shader): pure state + one paint function.

use std::collections::VecDeque;

use egui::{Color32, Pos2, Rect, Stroke};

use super::emu::SidView;

/// Ribbon points kept per voice (one per 1/60 s → 4 s of melody).
const HIST: usize = 240;
const STEP: f32 = 1.0 / 60.0;
/// Pitch range shown: MIDI notes 24 (C1) … 96 (C7).
const NOTE_LO: f32 = 24.0;
const NOTE_HI: f32 = 96.0;

pub const VOICE_COLORS: [Color32; 3] = [
    Color32::from_rgb(0x9A, 0xE2, 0x9B),
    Color32::from_rgb(0x6C, 0x9E, 0xFF),
    Color32::from_rgb(0xED, 0xF1, 0x71),
];

#[derive(Clone, Copy, Debug, PartialEq)]
struct Point {
    /// 0 (low) … 1 (high).
    pitch: f32,
    /// 0 … 1.
    level: f32,
    /// Noise: no pitch to show (drums) – drawn as a faint tick at the bottom.
    noise: bool,
}

#[derive(Clone, Copy, Debug)]
struct Spark {
    voice: usize,
    /// Position relative to the picture (0..1) and velocity per second.
    x: f32,
    y: f32,
    vx: f32,
    vy: f32,
    life: f32,
}

#[derive(Debug)]
pub struct Visuals {
    hist: [VecDeque<Option<Point>>; 3],
    sparks: Vec<Spark>,
    prev_env: [u8; 3],
    prev_gate: [bool; 3],
    /// Time not yet turned into ribbon points.
    acc: f32,
    /// Smoothed background hue (filter cutoff) and glow (resonance × routing).
    hue: f32,
    glow: f32,
    rng: u64,
}

impl Default for Visuals {
    fn default() -> Visuals {
        Visuals {
            hist: Default::default(),
            sparks: Vec::new(),
            prev_env: [0; 3],
            prev_gate: [false; 3],
            acc: 0.0,
            hue: 0.6,
            glow: 0.0,
            rng: 0x2545_F491_4F6C_DD1D,
        }
    }
}

/// Pitch 0..1 of a SID frequency register at `clock` Hz (`None` = inaudible).
pub fn pitch(freq: u16, clock: f32) -> Option<f32> {
    if freq == 0 {
        return None;
    }
    let hz = freq as f32 * clock / 16_777_216.0;
    let note = 69.0 + 12.0 * (hz / 440.0).log2();
    Some(((note - NOTE_LO) / (NOTE_HI - NOTE_LO)).clamp(0.0, 1.0))
}

/// An attack: the gate opened, or the envelope jumped up by a lot since last frame.
pub fn attack(prev_gate: bool, gate: bool, prev_env: u8, env: u8) -> bool {
    (gate && !prev_gate) || env as i32 - prev_env as i32 > 48
}

impl Visuals {
    fn rand(&mut self) -> f32 {
        self.rng ^= self.rng >> 12;
        self.rng ^= self.rng << 25;
        self.rng ^= self.rng >> 27;
        (self.rng.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 40) as f32 / (1u64 << 24) as f32
    }

    /// Advance by `dt` seconds with the chip as it is now.
    pub fn update(&mut self, s: &SidView, clock: f32, dt: f32) {
        let dt = dt.clamp(0.0, 0.1);
        let head_x = 0.8;
        for v in 0..3 {
            let gate = s.ctrl[v] & 1 != 0;
            let audible = s.ctrl[v] & 0xF0 != 0 && s.ctrl[v] & 8 == 0;
            if attack(self.prev_gate[v], gate, self.prev_env[v], s.env[v])
                && audible
                && let Some(p) = pitch(s.freq[v], clock)
            {
                let n = if s.ctrl[v] & 0x80 != 0 {
                    2
                } else {
                    3 + s.env[v] as usize / 64
                };
                for _ in 0..n {
                    let a = self.rand() * std::f32::consts::TAU;
                    let sp = 0.08 + self.rand() * 0.25;
                    let life = 0.6 + self.rand() * 0.6;
                    self.sparks.push(Spark {
                        voice: v,
                        x: head_x,
                        y: 1.0 - p,
                        vx: a.cos() * sp - 0.1,
                        vy: a.sin() * sp,
                        life,
                    });
                }
            }
            self.prev_gate[v] = gate;
            self.prev_env[v] = s.env[v];
        }
        for sp in &mut self.sparks {
            sp.x += sp.vx * dt;
            sp.y += sp.vy * dt;
            sp.vy += 0.15 * dt;
            sp.life -= dt;
        }
        self.sparks.retain(|s| s.life > 0.0);
        if self.sparks.len() > 600 {
            let n = self.sparks.len() - 600;
            self.sparks.drain(..n);
        }
        self.acc += dt;
        while self.acc >= STEP {
            self.acc -= STEP;
            for v in 0..3 {
                let audible = s.ctrl[v] & 0xF0 != 0 && s.ctrl[v] & 8 == 0 && s.env[v] > 0;
                let p = audible
                    .then(|| pitch(s.freq[v], clock))
                    .flatten()
                    .map(|pitch| Point {
                        pitch,
                        level: s.env[v] as f32 / 255.0,
                        noise: s.ctrl[v] & 0x80 != 0,
                    });
                let h = &mut self.hist[v];
                h.push_back(p);
                if h.len() > HIST {
                    h.pop_front();
                }
            }
        }
        // Background: cutoff → hue (low = deep blue, high = magenta), resonance of a
        // routed voice → glow.
        let fc = s.fc as f32 / 2047.0;
        let routed = s.res_filt & 7 != 0 && s.mode_vol & 0x70 != 0;
        let target_glow = if routed {
            (s.res_filt >> 4) as f32 / 15.0
        } else {
            0.0
        };
        let k = 1.0 - (-dt * 6.0).exp();
        self.hue += (0.62 + fc * 0.3 - self.hue) * k;
        self.glow += (target_glow - self.glow) * k;
    }

    /// Paint over `rect` (the C64 picture).
    pub fn paint(&self, p: &egui::Painter, rect: Rect, s: &SidView) {
        let bg = hsv(self.hue, 0.65, 0.10 + 0.10 * self.glow);
        p.rect_filled(rect, 0.0, bg);
        let at = |x: f32, y: f32| {
            Pos2::new(
                rect.left() + x * rect.width(),
                rect.top() + y * rect.height(),
            )
        };
        // Faint octave lines.
        for o in 0..=6 {
            let y = 1.0 - (o as f32 * 12.0) / (NOTE_HI - NOTE_LO);
            p.line_segment(
                [at(0.0, y), at(1.0, y)],
                Stroke::new(1.0, Color32::from_white_alpha(10)),
            );
        }
        let head_x = 0.8;
        let dx = head_x / HIST as f32;
        let unit = rect.height() / 272.0;
        for (v, h) in self.hist.iter().enumerate() {
            let col = VOICE_COLORS[v];
            let n = h.len();
            // A piano roll: one dash per step at its pitch, thickness = level (no
            // joins – arpeggios stack up instead of drawing walls).
            for (i, pt) in h.iter().enumerate() {
                let Some(b) = pt else { continue };
                let x0 = head_x - (n - i) as f32 * dx;
                let age = (i + 1) as f32 / n as f32;
                if b.noise {
                    let a = 0.25 * age * b.level;
                    p.rect_filled(
                        Rect::from_min_max(at(x0, 0.97 - 0.05 * b.level), at(x0 + dx, 0.97)),
                        0.0,
                        col.gamma_multiply(a),
                    );
                    continue;
                }
                let half = (0.75 + 3.0 * b.level) * unit;
                let y = rect.top() + (1.0 - b.pitch) * rect.height();
                let a = (0.15 + 0.85 * age) * (0.25 + 0.75 * b.level);
                p.rect_filled(
                    Rect::from_min_max(
                        egui::pos2(rect.left() + x0 * rect.width(), y - half),
                        egui::pos2(rect.left() + (x0 + dx) * rect.width() + 0.5, y + half),
                    ),
                    0.0,
                    col.gamma_multiply(a),
                );
            }
            // Head: shape by waveform, size by envelope.
            if let Some(Some(last)) = h.back()
                && !last.noise
            {
                let c = at(head_x, 1.0 - last.pitch);
                let r = (3.0 + 12.0 * last.level) * unit;
                p.circle_filled(c, r * 2.2, col.gamma_multiply(0.12 * last.level));
                let wave = s.ctrl[v] >> 4;
                match wave {
                    // Pulse: a square whose width follows the pulse width.
                    4 => {
                        let pw = (s.pw[v] & 0xFFF) as f32 / 4095.0;
                        let half = egui::vec2(r * (0.4 + pw), r);
                        p.rect_filled(Rect::from_center_size(c, half * 2.0), 2.0, col);
                    }
                    // Saw: a wedge.
                    2 => {
                        let pts = vec![
                            c + egui::vec2(-r, r),
                            c + egui::vec2(r, r),
                            c + egui::vec2(r, -r),
                        ];
                        p.add(egui::Shape::convex_polygon(pts, col, Stroke::NONE));
                    }
                    // Noise: a ring of dots.
                    8 => {
                        for k in 0..8 {
                            let a =
                                k as f32 / 8.0 * std::f32::consts::TAU + (s.freq[v] as f32 * 0.001);
                            p.circle_filled(c + egui::vec2(a.cos(), a.sin()) * r, r * 0.25, col);
                        }
                    }
                    // Triangle and combined waveforms: a disc.
                    _ => {
                        p.circle_filled(c, r, col);
                    }
                }
            }
        }
        for sp in &self.sparks {
            let a = (sp.life / 1.2).clamp(0.0, 1.0);
            p.circle_filled(
                at(sp.x, sp.y),
                (1.0 + 2.5 * a) * unit,
                VOICE_COLORS[sp.voice].gamma_multiply(a),
            );
        }
    }
}

fn hsv(h: f32, s: f32, v: f32) -> Color32 {
    let h = h.rem_euclid(1.0) * 6.0;
    let c = v * s;
    let x = c * (1.0 - (h % 2.0 - 1.0).abs());
    let (r, g, b) = match h as u32 {
        0 => (c, x, 0.0),
        1 => (x, c, 0.0),
        2 => (0.0, c, x),
        3 => (0.0, x, c),
        4 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    let m = v - c;
    let f = |u: f32| ((u + m) * 255.0).round() as u8;
    Color32::from_rgb(f(r), f(g), f(b))
}

#[cfg(test)]
mod tests {
    use super::*;

    const PAL: f32 = 985_248.0;

    #[test]
    fn pitch_maps_notes() {
        // A4 = 440 Hz ≈ $1D45 at the PAL clock: note 69 → (69 − 24) / 72.
        let a4 = (440.0 * 16_777_216.0 / PAL).round() as u16;
        let p = pitch(a4, PAL).unwrap();
        assert!((p - 45.0 / 72.0).abs() < 0.002, "{p}");
        assert_eq!(pitch(0, PAL), None);
        assert_eq!(pitch(1, PAL), Some(0.0));
        assert_eq!(pitch(0xFFFF, PAL), Some(1.0));
    }

    #[test]
    fn attacks_spark_and_ribbons_follow_the_voices() {
        assert!(attack(false, true, 0, 0));
        assert!(!attack(true, true, 100, 120));
        assert!(attack(true, true, 10, 200));
        let mut v = Visuals::default();
        let mut s = SidView {
            freq: [0x1D45, 0, 0],
            ctrl: [0x11, 0, 0],
            env: [0, 0, 0],
            ..Default::default()
        };
        v.update(&s, PAL, 0.0);
        assert!(!v.sparks.is_empty(), "gate on: sparks");
        s.env[0] = 200;
        for _ in 0..30 {
            v.update(&s, PAL, STEP);
        }
        assert_eq!(v.hist[0].len(), 30);
        assert!(v.hist[0].back().unwrap().is_some());
        assert!(v.hist[1].back().unwrap().is_none(), "silent voice: gap");
        for _ in 0..100 {
            v.update(&s, PAL, STEP);
        }
        assert!(v.sparks.is_empty(), "sparks die out");
    }
}
