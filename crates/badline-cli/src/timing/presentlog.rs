//! Presentation log and analyser (M13 S2c display self-tests): one line per
//! presented image – when it reached the screen, which C64 frame(s) it showed and
//! how they were blended – and an analysis of a log that judges the motion a viewer
//! sees (repeats, skipped frames, judder of the frame onsets, blending) without
//! anybody looking at the screen.
//!
//! The GUI writes the log (`BADLINE_PRESENT_LOG=<file>`), `badline present-log
//! <file>` prints the analysis. Pure: no I/O here.

use std::fmt;

use super::bfi::{Light, Mode};

/// First line of a log file (v1 logs lack the `light` column; they still parse).
pub const HEADER: &str = "# badline present log v2: seq acquire flip vsync hw strategy \
                          older newer weight done speed light";

/// What happened to a presented image.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Flip {
    /// Shown at `t` (presentation feedback; GUI clock in s).
    Shown { t: f64, vsync: bool, hw: bool },
    /// Replaced by a newer image before it reached the screen.
    Discarded,
    /// No feedback (platform without it, or it never came).
    Unknown,
}

/// One presented image.
#[derive(Clone, Debug, PartialEq)]
pub struct Record {
    /// Present number (counts every present of the window).
    pub seq: u64,
    /// Swapchain acquire time (s).
    pub acquire: f64,
    pub flip: Flip,
    /// Strategy label (`lock2`, `vrr2`, `blend`, … or `newest` outside the paced
    /// output).
    pub strategy: String,
    /// Older and newer C64 frame number and the newer one's blend weight; `None` =
    /// no picture (UI only).
    pub frames: Option<(u64, u64, f32)>,
    /// When the emulation finished the newer frame (s).
    pub done: Option<f64>,
    /// Emulation speed factor of the schedule.
    pub speed: f64,
    /// BFI lighting of this refresh (`Light::FULL` without BFI).
    pub light: Light,
}

fn opt<T: std::str::FromStr>(s: &str) -> Option<Option<T>> {
    if s == "-" {
        Some(None)
    } else {
        s.parse().ok().map(Some)
    }
}

impl Record {
    /// The log line (tab separated, no newline).
    pub fn line(&self) -> String {
        let (flip, vs, hw) = match self.flip {
            Flip::Shown { t, vsync, hw } => (format!("{t:.6}"), vsync as u8, hw as u8),
            Flip::Discarded => ("d".to_string(), 0, 0),
            Flip::Unknown => ("-".to_string(), 0, 0),
        };
        let (a, b, w) = match self.frames {
            Some((a, b, w)) => (a.to_string(), b.to_string(), format!("{w:.3}")),
            None => ("-".into(), "-".into(), "-".into()),
        };
        let done = self.done.map_or("-".to_string(), |d| format!("{d:.6}"));
        format!(
            "{}\t{:.6}\t{flip}\t{vs}\t{hw}\t{}\t{a}\t{b}\t{w}\t{done}\t{:.6}\t{}",
            self.seq,
            self.acquire,
            self.strategy,
            self.speed,
            self.light.label()
        )
    }

    /// Parse a log line; `None` for comments and malformed lines.
    pub fn parse(line: &str) -> Option<Record> {
        if line.starts_with('#') {
            return None;
        }
        let f: Vec<&str> = line.trim_end().split('\t').collect();
        if f.len() != 11 && f.len() != 12 {
            return None;
        }
        let flip = match f[2] {
            "d" => Flip::Discarded,
            "-" => Flip::Unknown,
            t => Flip::Shown {
                t: t.parse().ok()?,
                vsync: f[3] == "1",
                hw: f[4] == "1",
            },
        };
        let frames = match (opt::<u64>(f[6])?, opt::<u64>(f[7])?, opt::<f32>(f[8])?) {
            (Some(a), Some(b), Some(w)) => Some((a, b, w)),
            _ => None,
        };
        Some(Record {
            seq: f[0].parse().ok()?,
            acquire: f[1].parse().ok()?,
            flip,
            strategy: f[5].to_string(),
            frames,
            done: opt(f[9])?,
            speed: f[10].parse().ok()?,
            light: match f.get(11) {
                Some(l) => Light::parse(l)?,
                None => Light::FULL,
            },
        })
    }

    /// The frame a viewer sees most of (the nearer of a blend pair).
    pub fn shown(&self) -> Option<u64> {
        self.frames.map(|(a, b, w)| if w >= 0.5 { b } else { a })
    }

    /// Content position in frames (blend pairs interpolate).
    fn position(&self) -> Option<f64> {
        self.frames
            .map(|(a, b, w)| a as f64 + w as f64 * (b as f64 - a as f64))
    }

    fn blended(&self) -> bool {
        self.frames
            .is_some_and(|(a, b, w)| a != b && w > 0.01 && w < 0.99)
    }
}

/// Overall judgement of a log.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    /// Too few shown images to judge.
    TooShort,
    /// The strategy changed during the analysed stretch.
    Unstable,
    /// Frames were skipped or shown out of order.
    Skips,
    /// Uneven motion: frame onsets off the even grid, missed refreshes, or blending
    /// off the time line.
    Judder,
    Smooth,
}

impl fmt::Display for Verdict {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Verdict::TooShort => "too short",
            Verdict::Unstable => "unstable (strategy changed)",
            Verdict::Skips => "skips",
            Verdict::Judder => "judder",
            Verdict::Smooth => "smooth",
        })
    }
}

/// Analysis of a presentation log.
#[derive(Clone, Debug, PartialEq)]
pub struct Report {
    /// Presented images in the analysed stretch, of them discarded, without
    /// feedback, and without a picture.
    pub images: usize,
    pub discarded: usize,
    pub unknown: usize,
    pub blank: usize,
    /// Strategies seen, with image counts (in order of appearance).
    pub strategies: Vec<(String, usize)>,
    /// Analysed stretch (s).
    pub span: f64,
    /// Times are flips (presentation feedback) rather than acquires.
    pub flips: bool,
    /// Median refresh interval, its scatter and refreshes held too long (> 1.5×
    /// the median).
    pub interval_ms: f64,
    pub jitter_ms: f64,
    pub missed: usize,
    /// Distinct C64 frames shown and their rate from the onset fit.
    pub frames: usize,
    pub frame_hz: f64,
    /// How often each frame stayed on screen: (refreshes, frames).
    pub repeats: Vec<(u32, usize)>,
    pub skipped: u64,
    pub backwards: usize,
    /// Images that blend two frames.
    pub blended: usize,
    /// BFI: images with lighting, of them fully dark, and refreshes whose phase
    /// does not follow the previous one (or a frame change off phase 0).
    pub bfi: usize,
    pub dark: usize,
    pub bfi_errors: usize,
    /// First appearance of each frame vs an even grid (whole frames).
    pub onset_rms_ms: f64,
    pub onset_max_ms: f64,
    /// Content position vs a straight time line, in frames (blending).
    pub motion_rms: f64,
    /// Frame finished → on screen (mean, max; ms).
    pub latency_ms: Option<(f64, f64)>,
    pub verdict: Verdict,
}

/// Least-squares line y = c + m·x; returns (c, m).
fn fit(pts: &[(f64, f64)]) -> (f64, f64) {
    let n = pts.len() as f64;
    let (sx, sy) = pts
        .iter()
        .fold((0.0, 0.0), |(a, b), &(x, y)| (a + x, b + y));
    let (mx, my) = (sx / n, sy / n);
    let (mut sxx, mut sxy) = (0.0, 0.0);
    for &(x, y) in pts {
        sxx += (x - mx) * (x - mx);
        sxy += (x - mx) * (y - my);
    }
    let m = if sxx > 0.0 { sxy / sxx } else { 0.0 };
    (my - m * mx, m)
}

fn residuals(pts: &[(f64, f64)]) -> (f64, f64) {
    if pts.len() < 3 {
        return (0.0, 0.0);
    }
    let (c, m) = fit(pts);
    let (mut sq, mut max) = (0.0f64, 0.0f64);
    for &(x, y) in pts {
        let r = y - (c + m * x);
        sq += r * r;
        max = max.max(r.abs());
    }
    ((sq / pts.len() as f64).sqrt(), max)
}

fn median(v: &mut [f64]) -> f64 {
    if v.is_empty() {
        return 0.0;
    }
    v.sort_by(f64::total_cmp);
    v[v.len() / 2]
}

/// The longest run of consecutive records with `strategy`.
pub fn longest_stretch<'a>(records: &'a [Record], strategy: &str) -> &'a [Record] {
    let mut best = &records[..0];
    let mut start = None;
    for (i, r) in records.iter().enumerate() {
        match (r.strategy == strategy, start) {
            (true, None) => start = Some(i),
            (false, Some(s)) => {
                if i - s > best.len() {
                    best = &records[s..i];
                }
                start = None;
            }
            _ => {}
        }
    }
    if let Some(s) = start
        && records.len() - s > best.len()
    {
        best = &records[s..];
    }
    best
}

/// Fewer shown images than this give [`Verdict::TooShort`].
const MIN_IMAGES: usize = 100;
/// Whole-frame onsets may scatter this share of a refresh interval.
const ONSET_TOLERANCE: f64 = 0.25;
/// Blending: allowed position scatter (frames).
const MOTION_TOLERANCE: f64 = 0.05;

/// Analyse `records`, leaving out the first `skip` seconds (start-up, warm-up).
pub fn analyse(records: &[Record], skip: f64) -> Report {
    let flips = records.iter().any(|r| matches!(r.flip, Flip::Shown { .. }));
    let when = |r: &Record| match r.flip {
        Flip::Shown { t, .. } => Some(t),
        Flip::Unknown if !flips => Some(r.acquire),
        _ => None,
    };
    let start = records.first().map_or(0.0, |r| r.acquire) + skip;
    let recs: Vec<&Record> = records.iter().filter(|r| r.acquire >= start).collect();
    let mut strategies: Vec<(String, usize)> = Vec::new();
    for r in &recs {
        match strategies.last_mut() {
            Some((s, c)) if *s == r.strategy => *c += 1,
            _ => strategies.push((r.strategy.clone(), 1)),
        }
    }
    let shown: Vec<(f64, &Record)> = recs
        .iter()
        .filter_map(|r| when(r).map(|t| (t, *r)))
        .collect();
    let times: Vec<f64> = shown.iter().map(|s| s.0).collect();
    let mut iv: Vec<f64> = times.windows(2).map(|w| w[1] - w[0]).collect();
    let mean_iv = iv.iter().sum::<f64>() / iv.len().max(1) as f64;
    let jitter =
        (iv.iter().map(|d| (d - mean_iv).powi(2)).sum::<f64>() / iv.len().max(1) as f64).sqrt();
    let interval = median(&mut iv);
    let missed = times
        .windows(2)
        .filter(|w| w[1] - w[0] > 1.5 * interval)
        .count();

    let pics: Vec<(f64, &Record)> = shown
        .iter()
        .filter(|s| s.1.frames.is_some())
        .copied()
        .collect();
    // Runs of the same frame.
    let mut runs: Vec<(u64, f64, u32)> = Vec::new();
    for &(t, r) in &pics {
        let f = r.shown().unwrap();
        match runs.last_mut() {
            Some((g, _, c)) if *g == f => *c += 1,
            _ => runs.push((f, t, 1)),
        }
    }
    let mut repeats: Vec<(u32, usize)> = Vec::new();
    if runs.len() > 2 {
        for &(_, _, c) in &runs[1..runs.len() - 1] {
            match repeats.iter_mut().find(|r| r.0 == c) {
                Some(r) => r.1 += 1,
                None => repeats.push((c, 1)),
            }
        }
    }
    repeats.sort();
    let (mut skipped, mut backwards) = (0, 0);
    for w in runs.windows(2) {
        if w[1].0 > w[0].0 {
            skipped += w[1].0 - w[0].0 - 1;
        } else {
            backwards += 1;
        }
    }
    // The first run may have started before the analysed stretch.
    let onsets: Vec<(f64, f64)> = runs
        .iter()
        .skip(1)
        .map(|&(f, t, _)| (f as f64, t))
        .collect();
    let (onset_rms, onset_max) = residuals(&onsets);
    let frame_hz = if onsets.len() >= 2 {
        let m = fit(&onsets).1;
        if m > 0.0 { 1.0 / m } else { 0.0 }
    } else {
        0.0
    };
    let pos: Vec<(f64, f64)> = pics
        .iter()
        .map(|&(t, r)| (t, r.position().unwrap()))
        .collect();
    let motion_rms = residuals(&pos).0;
    let lat: Vec<f64> = pics
        .iter()
        .filter_map(|&(t, r)| r.done.map(|d| t - d))
        .collect();
    let latency = (!lat.is_empty()).then(|| {
        (
            lat.iter().sum::<f64>() / lat.len() as f64 * 1e3,
            lat.iter().copied().fold(f64::MIN, f64::max) * 1e3,
        )
    });
    let blended = pics.iter().filter(|p| p.1.blended()).count();
    // BFI: every refresh is the next phase of its frame; a new frame starts at
    // phase 0.
    let lit: Vec<&Record> = pics
        .iter()
        .map(|p| p.1)
        .filter(|r| r.light.mode != Mode::Full)
        .collect();
    let bfi_errors = lit
        .windows(2)
        .filter(|w| {
            let (a, b) = (&w[0].light, &w[1].light);
            let new_frame = w[1].shown() != w[0].shown();
            a.k != b.k || b.phase != (a.phase + 1) % a.k || new_frame != (b.phase == 0)
        })
        .count();
    let whole = blended * 20 < pics.len().max(1);

    let verdict = if pics.len() < MIN_IMAGES {
        Verdict::TooShort
    } else if strategies.len() > 1 {
        Verdict::Unstable
    } else if skipped > 0 || backwards > 0 {
        Verdict::Skips
    } else if missed > 0
        || bfi_errors > 0
        || (whole && onset_max > ONSET_TOLERANCE * interval)
        || (!whole && motion_rms > MOTION_TOLERANCE)
    {
        Verdict::Judder
    } else {
        Verdict::Smooth
    };
    Report {
        images: recs.len(),
        discarded: recs.iter().filter(|r| r.flip == Flip::Discarded).count(),
        unknown: recs.iter().filter(|r| r.flip == Flip::Unknown).count(),
        blank: recs.iter().filter(|r| r.frames.is_none()).count(),
        strategies,
        span: times.last().zip(times.first()).map_or(0.0, |(b, a)| b - a),
        flips,
        interval_ms: interval * 1e3,
        jitter_ms: jitter * 1e3,
        missed,
        frames: runs.len(),
        frame_hz,
        repeats,
        skipped,
        backwards,
        blended,
        bfi: lit.len(),
        dark: lit.iter().filter(|r| r.light.dark()).count(),
        bfi_errors,
        onset_rms_ms: onset_rms * 1e3,
        onset_max_ms: onset_max * 1e3,
        motion_rms,
        latency_ms: latency,
        verdict,
    }
}

impl fmt::Display for Report {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let strat: Vec<String> = self
            .strategies
            .iter()
            .map(|(s, c)| format!("{s} ×{c}"))
            .collect();
        writeln!(f, "verdict     {}", self.verdict)?;
        writeln!(f, "strategy    {}", strat.join(" → "))?;
        writeln!(
            f,
            "images      {} over {:.1} s ({}; discarded {}, no feedback {}, no picture {})",
            self.images,
            self.span,
            if self.flips {
                "flip times"
            } else {
                "acquire times"
            },
            self.discarded,
            self.unknown,
            self.blank
        )?;
        let hz = if self.interval_ms > 0.0 {
            1e3 / self.interval_ms
        } else {
            0.0
        };
        writeln!(
            f,
            "refresh     {hz:.3} Hz (median {:.3} ms, scatter {:.3} ms, held too long {})",
            self.interval_ms, self.jitter_ms, self.missed
        )?;
        let rep: Vec<String> = self
            .repeats
            .iter()
            .map(|(n, c)| format!("{n}×: {c}"))
            .collect();
        writeln!(
            f,
            "frames      {} at {:.4} Hz; repeats {}; skipped {}, backwards {}",
            self.frames,
            self.frame_hz,
            rep.join(", "),
            self.skipped,
            self.backwards
        )?;
        writeln!(
            f,
            "onsets      rms {:.3} ms, max {:.3} ms off the even grid",
            self.onset_rms_ms, self.onset_max_ms
        )?;
        writeln!(
            f,
            "blending    {} images blended, motion rms {:.3} frames",
            self.blended, self.motion_rms
        )?;
        if self.bfi > 0 {
            writeln!(
                f,
                "bfi         {} lit images, {} dark, {} out of phase",
                self.bfi, self.dark, self.bfi_errors
            )?;
        }
        if let Some((m, x)) = self.latency_ms {
            writeln!(
                f,
                "latency     frame done → screen {m:.2} ms mean, {x:.2} ms max"
            )?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const P: f64 = 1.0 / 50.124_573_209_198_21;

    fn rec(seq: u64, t: f64, s: &str, frames: Option<(u64, u64, f32)>) -> Record {
        Record {
            seq,
            acquire: t - 0.008,
            flip: Flip::Shown {
                t,
                vsync: true,
                hw: true,
            },
            strategy: s.into(),
            frames,
            done: frames.map(|(_, b, _)| b as f64 * P + 0.001),
            speed: 1.0,
            light: Light::FULL,
        }
    }

    /// Whole frames on a fixed refresh: refresh i shows `frame(i)`.
    fn whole(hz: f64, secs: f64, s: &str, frame: impl Fn(u64) -> u64) -> Vec<Record> {
        (0..(secs * hz) as u64)
            .map(|i| {
                let f = frame(i);
                rec(i, i as f64 / hz, s, Some((f, f, 0.0)))
            })
            .collect()
    }

    #[test]
    fn lines_round_trip() {
        let mut r = rec(7, 1.25, "lock2", Some((3, 4, 0.5)));
        r.done = Some(1.125);
        assert_eq!(Record::parse(&r.line()), Some(r.clone()));
        r.flip = Flip::Discarded;
        r.frames = None;
        r.done = None;
        assert_eq!(Record::parse(&r.line()), Some(r.clone()));
        r.flip = Flip::Unknown;
        assert_eq!(Record::parse(&r.line()), Some(r.clone()));
        assert_eq!(Record::parse(HEADER), None);
        // v1 lines (no light column) still parse.
        let v1 = r.line().rsplit_once('\t').unwrap().0.to_string();
        assert_eq!(Record::parse(&v1), Some(r.clone()));
        r.light = Light::new(4, 2, true, 3);
        assert_eq!(Record::parse(&r.line()), Some(r));
    }

    #[test]
    fn bfi_phases_are_checked() {
        let hz = 2.0 / P;
        let mut recs = whole(hz, 10.0, "lock2+bfi1", |i| i / 2);
        for (i, r) in recs.iter_mut().enumerate() {
            r.light = Light::new(2, 1, false, i as u32 % 2);
        }
        let rep = analyse(&recs, 1.0);
        assert_eq!(rep.verdict, Verdict::Smooth, "{rep}");
        assert_eq!(rep.bfi_errors, 0);
        assert!((rep.dark * 2).abs_diff(rep.bfi) <= 1);
        // A dark refresh shown lit (phase stuck) is an error.
        recs[600].light = Light::new(2, 1, false, 1 - recs[600].light.phase);
        let rep = analyse(&recs, 1.0);
        assert_eq!(rep.verdict, Verdict::Judder);
        assert_eq!(rep.bfi_errors, 2);
    }

    #[test]
    fn lock2_is_smooth() {
        let hz = 2.0 / P;
        let rep = analyse(&whole(hz, 10.0, "lock2", |i| i / 2), 1.0);
        assert_eq!(rep.verdict, Verdict::Smooth, "{rep}");
        assert_eq!(rep.repeats, vec![(2, rep.frames - 2)]);
        assert!((rep.frame_hz - 1.0 / P).abs() < 1e-6);
        assert!(rep.onset_max_ms < 1e-6);
    }

    #[test]
    fn a_slip_is_judder() {
        // One frame held three refreshes, the next only one.
        let hz = 2.0 / P;
        let recs = whole(hz, 10.0, "lock2", |i| if i == 602 { 300 } else { i / 2 });
        let rep = analyse(&recs, 1.0);
        assert_eq!(rep.verdict, Verdict::Judder, "{rep}");
        assert!(rep.repeats.contains(&(3, 1)) && rep.repeats.contains(&(1, 1)));
    }

    #[test]
    fn skipped_frame_is_found() {
        let hz = 2.0 / P;
        let recs = whole(hz, 10.0, "lock2", |i| i / 2 + u64::from(i >= 500));
        let rep = analyse(&recs, 1.0);
        assert_eq!(rep.verdict, Verdict::Skips);
        assert_eq!(rep.skipped, 1);
    }

    #[test]
    fn whole_frames_at_60_hz_judder() {
        let rep = analyse(
            &whole(60.0, 10.0, "cadence", |i| (i as f64 / 60.0 / P) as u64),
            1.0,
        );
        assert_eq!(rep.verdict, Verdict::Judder, "{rep}");
        assert_eq!(
            rep.repeats.iter().map(|r| r.0).collect::<Vec<_>>(),
            vec![1, 2]
        );
    }

    #[test]
    fn blending_by_time_is_smooth() {
        let recs: Vec<Record> = (0..600u64)
            .map(|i| {
                let t = i as f64 / 60.0;
                let x = t / P;
                let a = x.floor() as u64;
                rec(i, t, "blend", Some((a, a + 1, (x - a as f64) as f32)))
            })
            .collect();
        let rep = analyse(&recs, 1.0);
        assert_eq!(rep.verdict, Verdict::Smooth, "{rep}");
        assert!(rep.blended > 400);
    }

    #[test]
    fn missed_refresh_and_strategy_change() {
        let hz = 2.0 / P;
        let mut recs = whole(hz, 10.0, "lock2", |i| i / 2);
        recs.remove(700);
        assert_eq!(analyse(&recs, 1.0).verdict, Verdict::Judder);
        recs[800].strategy = "blend".into();
        assert_eq!(analyse(&recs, 1.0).verdict, Verdict::Unstable);
        assert_eq!(analyse(&recs[..60], 0.0).verdict, Verdict::TooShort);
    }
}
