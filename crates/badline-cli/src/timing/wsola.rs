//! Pitch-preserving time stretch (WSOLA, M13 S5b) – optional alternative to the
//! default rate adjustment, where the pitch follows the emulation speed (a lock to
//! 99.982 Hz plays 0.27 % ≈ 5 cent flat).
//!
//! With WSOLA the SID runs at its nominal rate and this stretcher lengthens the
//! sample stream by `1 / speed`. Waveform similarity overlap-add: output is built
//! from Hann-windowed segments of [`FRAME`] samples at a fixed output hop of half a
//! frame (the windows sum to 1). The input advances `hop · speed` per output hop;
//! each next segment is taken where it best continues the previous one (cross-
//! correlation within ±[`SEEK`] samples of its nominal position), so periodic
//! waveforms stay in phase. At speed 1 the natural continuation is always the
//! best match and the output equals the input (delayed by one frame).
//!
//! Clean-room, from the WSOLA idea (Verhelst & Roelands 1993); pure, no I/O.

/// Segment length (samples; 20 ms at 48 kHz).
pub const FRAME: usize = 960;
/// Output hop (half a frame: Hann windows at 50 % overlap sum to 1).
const HOP: usize = FRAME / 2;
/// Search range around the nominal input position (± samples).
pub const SEEK: usize = 240;
/// Correlation window (samples compared per candidate).
const CORR: usize = 256;
/// Coarse search step; the best coarse match is refined sample by sample.
const COARSE: usize = 4;

#[derive(Clone, Debug)]
pub struct Wsola {
    /// Stretch factor input per output (the emulation speed).
    speed: f64,
    window: Vec<f32>,
    /// Input not consumed yet; `input[0]` is input sample number `base`.
    input: Vec<f32>,
    base: u64,
    /// Nominal input position (fractional) of the next segment.
    nominal: f64,
    /// Where the previous segment was taken (input sample number).
    prev: Option<u64>,
    /// Second half of the last windowed segment, waiting for its overlap.
    tail: Vec<f32>,
}

impl Default for Wsola {
    fn default() -> Self {
        Wsola::new()
    }
}

impl Wsola {
    pub fn new() -> Wsola {
        let window = (0..FRAME)
            .map(|i| {
                let x = std::f64::consts::PI * i as f64 / FRAME as f64;
                (x.sin() * x.sin()) as f32
            })
            .collect();
        Wsola {
            speed: 1.0,
            window,
            input: Vec::new(),
            base: 0,
            nominal: 0.0,
            prev: None,
            tail: vec![0.0; HOP],
        }
    }

    /// Emulation speed (input samples per output sample), clamped to ±5 %.
    pub fn set_speed(&mut self, speed: f64) {
        self.speed = speed.clamp(0.95, 1.05);
    }

    /// Drop buffered audio (after warp, a reset).
    pub fn reset(&mut self) {
        let speed = self.speed;
        *self = Wsola::new();
        self.speed = speed;
    }

    /// Feed input samples, append the stretched output to `out`.
    pub fn process(&mut self, input: &[f32], out: &mut Vec<f32>) {
        self.input.extend_from_slice(input);
        loop {
            let nominal = self.nominal.round() as u64;
            // The first segment has no predecessor: no search.
            let (lo, hi) = match self.prev {
                Some(_) => (nominal.saturating_sub(SEEK as u64), nominal + SEEK as u64),
                None => (nominal, nominal),
            };
            let lo = lo.max(self.base);
            let need = hi.max(lo) + FRAME as u64;
            if need > self.base + self.input.len() as u64 {
                break;
            }
            let at = match self.prev {
                Some(p) => self.best_match(p + HOP as u64, lo, hi),
                None => nominal,
            };
            let seg = (at - self.base) as usize;
            for i in 0..HOP {
                out.push(self.tail[i] + self.input[seg + i] * self.window[i]);
            }
            for i in 0..HOP {
                self.tail[i] = self.input[seg + HOP + i] * self.window[HOP + i];
            }
            self.prev = Some(at);
            self.nominal += HOP as f64 * self.speed;
            // Keep what the next search can still reach.
            let keep_from = (self.nominal.round() as u64)
                .saturating_sub(SEEK as u64)
                .min(at + HOP as u64);
            if keep_from > self.base {
                let drop = (keep_from - self.base) as usize;
                self.input.drain(..drop.min(self.input.len()));
                self.base += drop as u64;
            }
        }
    }

    /// Candidate start in `lo..=hi` whose first [`CORR`] samples are most similar
    /// to the natural continuation at `want`.
    fn best_match(&self, want: u64, lo: u64, hi: u64) -> u64 {
        let w = (want - self.base) as usize;
        let reference = &self.input[w..w + CORR];
        let score = |c: u64, step: usize| -> f64 {
            let s = &self.input[(c - self.base) as usize..][..CORR];
            let (mut xy, mut yy) = (0.0f64, 0.0f64);
            for i in (0..CORR).step_by(step) {
                xy += reference[i] as f64 * s[i] as f64;
                yy += s[i] as f64 * s[i] as f64;
            }
            // Normalised cross-correlation (sign kept: in-phase only).
            if yy > 0.0 { xy / yy.sqrt() } else { 0.0 }
        };
        // Prefer the natural continuation on ties (silence, DC).
        let pick = |best: (u64, f64), c: u64, s: f64| {
            let closer = c.abs_diff(want) < best.0.abs_diff(want);
            if s > best.1 + 1e-9 || ((s - best.1).abs() <= 1e-9 && closer) {
                (c, s)
            } else {
                best
            }
        };
        let mut best = (want.clamp(lo, hi), f64::MIN);
        let mut c = lo;
        while c <= hi {
            best = pick(best, c, score(c, 2));
            c += COARSE as u64;
        }
        if (lo..=hi).contains(&want) {
            best = pick(best, want, score(want, 2));
        }
        let (from, to) = (
            best.0.saturating_sub(COARSE as u64).max(lo),
            (best.0 + COARSE as u64).min(hi),
        );
        let mut fine = (best.0, f64::MIN);
        for c in from..=to {
            fine = pick(fine, c, score(c, 1));
        }
        fine.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(hz: f64, n: usize, rate: f64) -> Vec<f32> {
        (0..n)
            .map(|i| (2.0 * std::f64::consts::PI * hz * i as f64 / rate).sin() as f32 * 0.5)
            .collect()
    }

    fn run(speed: f64, input: &[f32]) -> Vec<f32> {
        let mut w = Wsola::new();
        w.set_speed(speed);
        let mut out = Vec::new();
        for chunk in input.chunks(48) {
            w.process(chunk, &mut out);
        }
        out
    }

    /// Zero crossings per second (rising) – the pitch of a sine.
    fn pitch(x: &[f32], rate: f64) -> f64 {
        let ups: Vec<usize> = (1..x.len())
            .filter(|&i| x[i - 1] < 0.0 && x[i] >= 0.0)
            .collect();
        (ups.len() - 1) as f64 * rate / (ups[ups.len() - 1] - ups[0]) as f64
    }

    #[test]
    fn speed_one_is_transparent() {
        let x: Vec<f32> = tone(441.0, 48_000, 48_000.0)
            .iter()
            .zip(tone(1234.5, 48_000, 48_000.0))
            .map(|(a, b)| a + b * 0.3)
            .collect();
        let y = run(1.0, &x);
        // Output = input delayed by half a frame (the first half window fades in).
        assert!(y.len() > 46_000);
        for i in FRAME..y.len() {
            assert!((y[i] - x[i]).abs() < 1e-5, "sample {i}");
        }
    }

    #[test]
    fn stretch_keeps_pitch_and_changes_length() {
        let rate = 48_000.0;
        let x = tone(440.0, 96_000, rate);
        for speed in [0.99, 0.9973, 1.01] {
            let y = run(speed, &x);
            // Length follows 1 / speed (minus the frames still buffered).
            let want = x.len() as f64 / speed;
            assert!(
                (y.len() as f64 - want).abs() < (FRAME + 2 * SEEK) as f64 / speed,
                "speed {speed}: {} vs {want}",
                y.len()
            );
            let p = pitch(&y[FRAME..], rate);
            assert!((p - 440.0).abs() < 0.5, "speed {speed}: pitch {p}");
        }
    }

    /// A stretched sine stays a clean sine: no clicks at the segment joins.
    #[test]
    fn joins_stay_smooth() {
        let rate = 48_000.0;
        let x = tone(440.0, 96_000, rate);
        let y = run(0.99, &x);
        let max_step = (2.0 * std::f64::consts::PI * 440.0 / rate) as f32 * 0.5;
        for i in FRAME + 1..y.len() {
            let d = (y[i] - y[i - 1]).abs();
            assert!(d < max_step * 1.2, "jump {d} at {i}");
        }
    }
}
