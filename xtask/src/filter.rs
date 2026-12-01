//! `cargo xtask u64-filter`: filter sweeps of the real 6581 in the Ultimate 64 (M6c).
//!
//! The probe `probes/filter-sweep.asm` plays white noise on voice 1 through a table of
//! filter settings (FC × mode × resonance, plus an unfiltered reference per FC) while
//! the U64's audio stream is recorded. The analysis (`xtask/probes/filterfit.py`)
//! turns each segment into a transfer function (filtered PSD / reference PSD, which
//! cancels the noise spectrum and the U64 audio path) and fits the cutoff curve and Q.
//! Raw recordings go to `testdata/u64/filter/<label>/` (local, SPEC "Decisions (M6c
//! 6581 filter)"); `--badline` runs the same probe on badline for a model check.

use std::fmt::Write as _;
use std::path::PathBuf;

use badline_cli::testprogs as tp;
use badline_core::c64::C64;
use badline_core::c64::sid::SidModel;

use crate::u64::{AUDIO_RATE, Client};
use crate::waves::{assemble, chip_base};

const FRAME: f64 = 19_656.0 / 985_248.0;

pub fn usage() -> &'static str {
    "usage: cargo xtask u64-filter sweep <6581|8580> <label> [--sustain N] [--frames N] \
     [--modes lp,bp,hp,3,5,6,7] [--res 0,8,15] [--fc a,b,…] [--badline-only] [--no-badline]"
}

/// Default FC grid: dense at the low end where the 6581 curve bends.
fn default_fc() -> Vec<u16> {
    let mut v: Vec<u16> = (0..=512).step_by(16).collect();
    v.extend((576..2048).step_by(64));
    v.push(2047);
    v
}

fn parse_list(s: &str) -> Result<Vec<u16>, String> {
    s.split(',')
        .map(|x| x.trim().parse::<u16>().map_err(|e| format!("{x}: {e}")))
        .collect()
}

struct Segment {
    fc: u16,
    res: u8,
    filt: u8,
    mode: u8,
}

impl Segment {
    fn bytes(&self) -> [u8; 4] {
        [
            (self.fc & 7) as u8,
            (self.fc >> 3) as u8,
            self.res << 4 | self.filt,
            self.mode << 4 | 0x0F,
        ]
    }
}

pub fn run(args: &[String]) -> Result<(), String> {
    if args.first().map(String::as_str) != Some("sweep") || args.len() < 3 {
        return Err(usage().into());
    }
    let chip = args[1].as_str();
    let base = chip_base(chip)?;
    let label = &args[2];
    let mut sustain = 8u8;
    let mut frames = 20u8;
    let mut modes = vec![1u8, 2, 4];
    let mut res = vec![0u8, 8, 15];
    let mut fcs = default_fc();
    let mut u64_side = true;
    let mut badline_side = true;
    let mut it = args[3..].iter();
    while let Some(a) = it.next() {
        let mut val = || {
            it.next()
                .cloned()
                .ok_or_else(|| format!("{a} needs a value"))
        };
        match a.as_str() {
            "--sustain" => sustain = val()?.parse().map_err(|e| format!("{e}"))?,
            "--frames" => frames = val()?.parse().map_err(|e| format!("{e}"))?,
            "--modes" => {
                modes = val()?
                    .split(',')
                    .map(|m| match m {
                        "lp" => Ok(1),
                        "bp" => Ok(2),
                        "hp" => Ok(4),
                        // mixed modes as a number of mode bits (3 = LP+BP, 5 = notch, …)
                        _ => m
                            .parse::<u8>()
                            .ok()
                            .filter(|&b| (1..8).contains(&b))
                            .ok_or_else(|| format!("unknown mode {m}")),
                    })
                    .collect::<Result<_, _>>()?
            }
            "--res" => res = parse_list(&val()?)?.iter().map(|&r| r as u8).collect(),
            "--fc" => fcs = parse_list(&val()?)?,
            "--badline-only" => u64_side = false,
            "--no-badline" => badline_side = false,
            _ => return Err(usage().into()),
        }
    }
    let mut segs = Vec::new();
    for &fc in &fcs {
        segs.push(Segment {
            fc,
            res: 0,
            filt: 0,
            mode: 0,
        });
        for &mode in &modes {
            for &r in &res {
                segs.push(Segment {
                    fc,
                    res: r,
                    filt: 1,
                    mode,
                });
            }
        }
    }
    let mut table = String::new();
    let mut list =
        format!("# frames {frames} sustain {sustain} chip {chip}\n# idx fc res filt mode\n");
    for (i, s) in segs.iter().enumerate() {
        let b = s.bytes();
        writeln!(
            table,
            "!byte ${:02x},${:02x},${:02x},${:02x}",
            b[0], b[1], b[2], b[3]
        )
        .unwrap();
        writeln!(list, "{i} {} {} {} {}", s.fc, s.res, s.filt, s.mode).unwrap();
    }
    let src = std::fs::read_to_string(crate::root().join("xtask/probes/filter-sweep.asm"))
        .map_err(|e| e.to_string())?
        .replace("BASE", &format!("${base:04x}"))
        .replace("SUSTAIN", &sustain.to_string())
        .replace("FRAMES", &frames.to_string())
        .replace("NSEG", &segs.len().to_string())
        .replace("TABLE\n", &table);
    let prg = assemble(&src, &format!("filter-sweep-{chip}-{label}"))?;
    if prg.len() + 0x0801 > 0xA000 {
        return Err("segment table too long".into());
    }
    let dir = crate::root()
        .join("testdata/u64/filter")
        .join(chip)
        .join(label);
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    std::fs::write(dir.join("segments.txt"), list).map_err(|e| e.to_string())?;
    // 250 settle frames, 2 markers (35 frames), segments, 10 frames before the end marker.
    let total = (250 + 70 + 10) as f64 * FRAME + segs.len() as f64 * frames as f64 * FRAME;
    println!("{} segments, {:.0} s per run", segs.len(), total.ceil());
    if badline_side {
        let model = SidModel::parse(chip).ok_or("unknown SID model")?;
        // 4× the stream rate: our boxcar decimation would alias near 24 kHz.
        let ours = badline_run(&prg, model, total + 1.0)?;
        let path = dir.join("sweep.badline.wav");
        std::fs::write(&path, badline_cli::audio::wav_f32(&ours, AUDIO_RATE * 4))
            .map_err(|e| e.to_string())?;
        println!("badline: {}", path.display());
    }
    if u64_side {
        let u = Client::from_env()?;
        u.write_mem(0x02, &[0])?;
        u.run_prg(&prg)?;
        // Generous margin: run_prg resets the machine before the probe starts.
        let (samples, lost) = u.record_audio(total + 4.0)?;
        let path: PathBuf = dir.join("sweep.wav");
        std::fs::write(&path, badline_cli::audio::wav_i16(&samples, 2, AUDIO_RATE))
            .map_err(|e| e.to_string())?;
        let done = u.read_mem(0x02, 1)?[0] == 0xA5;
        println!(
            "U64: {} ({lost} packets lost{})",
            path.display(),
            if done { "" } else { ", probe NOT finished" }
        );
        u.reset()?;
    }
    Ok(())
}

/// Run the probe on badline with audio at the stream rate (from the RUN on).
fn badline_run(prg: &[u8], model: SidModel, seconds: f64) -> Result<Vec<f32>, String> {
    let roms = badline_cli::roms::load(&crate::root().join("roms"))?;
    let mut m: C64 = tp::boot(roms, None)?.plain;
    m.set_sid_model(model);
    m.load_prg(prg)?;
    m.type_text_buffered("RUN\n", 1_000_000);
    m.set_audio_rate(AUDIO_RATE * 4);
    let mut ours = Vec::new();
    let mut left = (seconds * 985_248.0) as u64;
    while left > 0 {
        let n = left.min(19_656);
        m.run_cycles(n);
        ours.extend(m.take_audio());
        left -= n;
    }
    if m.bus.peek(0x02) != 0xA5 {
        return Err("badline: probe did not finish".into());
    }
    Ok(ours)
}
