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
     [--modes lp,bp,hp,3,5,6,7] [--res 0,8,15] [--fc a,b,…] [--voices N] [--badline-only] \
     [--no-badline] [--ntsc]\n       cargo xtask u64-filter play <6581|8580> <label> <prg> <seconds> [--swap-sockets] \
     [--badline-only] [--no-badline] [--ntsc]\n       --ntsc: both machines run NTSC (U64 System Mode, restored afterwards; \
     badline 6567R8 at 1.0227 MHz)"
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
    if args.first().map(String::as_str) == Some("play") {
        return play(&args[1..]);
    }
    if args.first().map(String::as_str) != Some("sweep") || args.len() < 3 {
        return Err(usage().into());
    }
    let chip = args[1].as_str();
    let base = chip_base(chip)?;
    let label = &args[2];
    let mut sustain = 8u8;
    let mut frames = 20u8;
    let mut voices = 1u8;
    // Voice 3 as a routed DC source: control register (e.g. $49 = pulse + test → $FFF,
    // $29 = sawtooth + test → $000) and sustain; 0 = off.
    let mut dc = (0u8, 0u8);
    let mut modes = vec![1u8, 2, 4];
    let mut res = vec![0u8, 8, 15];
    let mut fcs = default_fc();
    let mut u64_side = true;
    let mut badline_side = true;
    let mut ntsc = false;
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
            "--dc" => {
                let v = val()?;
                let (c, sus) = v.split_once(':').ok_or("--dc CTRL:SUSTAIN (hex ctrl)")?;
                dc = (
                    u8::from_str_radix(c.trim_start_matches('$'), 16)
                        .map_err(|e| format!("{e}"))?,
                    sus.parse().map_err(|e| format!("{e}"))?,
                );
            }
            "--voices" => {
                voices = val()?.parse().map_err(|e| format!("{e}"))?;
                if !(1..=3).contains(&voices) {
                    return Err("--voices 1-3".into());
                }
            }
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
            "--ntsc" => ntsc = true,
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
                    filt: ((1 << voices) - 1) | if dc.0 != 0 { 4 } else { 0 },
                    mode,
                });
            }
        }
    }
    let mut table = String::new();
    let mut list = format!(
        "# frames {frames} sustain {sustain} chip {chip} voices {voices} dc {}:{} system {}\n# idx fc res filt mode\n",
        dc.0,
        dc.1,
        if ntsc { "ntsc" } else { "pal" }
    );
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
        .replace("VOICES", &voices.to_string())
        .replace("DCCTRL", &dc.0.to_string())
        .replace("DCSUS", &dc.1.to_string())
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
    // 750 settle frames, 2 markers (35 frames), segments, 10 frames before the end marker.
    let frame = if ntsc { NTSC_FRAME } else { FRAME };
    let total = (750 + 70 + 10) as f64 * frame + segs.len() as f64 * frames as f64 * frame;
    println!("{} segments, {:.0} s per run", segs.len(), total.ceil());
    let sys = System { ntsc };
    record(&prg, chip, &dir, total, u64_side, badline_side, sys)
}

/// `play <chip> <label> <prg> <seconds>`: record any probe PRG (done flag $02 = $A5)
/// on both sides into `testdata/u64/filter/<chip>/<label>/` – for probes generated
/// outside xtask (`xtask/probes/sidlevels.py`).
fn play(args: &[String]) -> Result<(), String> {
    if args.len() < 4 {
        return Err(usage().into());
    }
    let chip = args[0].as_str();
    chip_base(chip)?;
    let prg = std::fs::read(&args[2]).map_err(|e| format!("{}: {e}", args[2]))?;
    let seconds: f64 = args[3].parse().map_err(|e| format!("seconds: {e}"))?;
    let (mut u64_side, mut badline_side) = (true, true);
    let mut swap = false;
    let mut sys = System { ntsc: false };
    for a in &args[4..] {
        match a.as_str() {
            "--swap-sockets" => swap = true,
            "--ntsc" => sys.ntsc = true,
            "--badline-only" => u64_side = false,
            "--no-badline" => badline_side = false,
            _ => return Err(usage().into()),
        }
    }
    let dir = crate::root()
        .join("testdata/u64/filter")
        .join(chip)
        .join(&args[1]);
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    std::fs::write(dir.join("probe.prg"), &prg).map_err(|e| e.to_string())?;
    if swap && u64_side {
        // Socket 2 (8580) at $D400 for a probe written for $D400 (RAM config, restored).
        let u = Client::from_env()?;
        let items = [
            ("SID Socket 1 Address", "$D420"),
            ("SID Socket 2 Address", "$D400"),
        ];
        return crate::u64::with_config(&u, "SID Addressing", &items, || {
            record(&prg, chip, &dir, seconds, u64_side, badline_side, sys)
        });
    }
    record(&prg, chip, &dir, seconds, u64_side, badline_side, sys)
}

/// Cycles per NTSC (6567R8) frame in seconds.
const NTSC_FRAME: f64 = 17_095.0 / 1_022_727.0;
/// The U64 audio stream's sample rate in NTSC mode (derived from the system clock
/// like the PAL rate, verify).
const NTSC_AUDIO_RATE: u32 = 47_940;

/// Video standard of both machines in a recording.
#[derive(Clone, Copy)]
struct System {
    ntsc: bool,
}

impl System {
    fn stream_rate(self) -> u32 {
        if self.ntsc {
            NTSC_AUDIO_RATE
        } else {
            AUDIO_RATE
        }
    }
}

fn record(
    prg: &[u8],
    chip: &str,
    dir: &std::path::Path,
    total: f64,
    u64_side: bool,
    badline_side: bool,
    sys: System,
) -> Result<(), String> {
    if badline_side {
        let model = SidModel::parse(chip).ok_or("unknown SID model")?;
        // 4× the stream rate: our boxcar decimation would alias near 24 kHz.
        let ours = badline_run(prg, model, total + 1.0, sys)?;
        let path = dir.join("sweep.badline.wav");
        std::fs::write(
            &path,
            badline_cli::audio::wav_f32(&ours.0, sys.stream_rate() * 4),
        )
        .map_err(|e| e.to_string())?;
        std::fs::write(dir.join("dump.badline.bin"), &ours.1).map_err(|e| e.to_string())?;
        println!("badline: {}", path.display());
    }
    if u64_side && sys.ntsc {
        // The mode takes effect with the reset inside run_prg; restored afterwards,
        // then a reset brings the machine back to PAL.
        let u = Client::from_env()?;
        let r = crate::u64::with_config(
            &u,
            "U64 Specific Settings",
            &[("System Mode", "NTSC")],
            || u64_record(prg, dir, total, sys),
        );
        u.reset()?;
        return r;
    }
    if u64_side {
        u64_record(prg, dir, total, sys)?;
    }
    Ok(())
}

fn u64_record(prg: &[u8], dir: &std::path::Path, total: f64, sys: System) -> Result<(), String> {
    {
        let u = Client::from_env()?;
        u.write_mem(0x02, &[0])?;
        u.run_prg(prg)?;
        // Generous margin: run_prg resets the machine before the probe starts.
        let (samples, lost) = u.record_audio(total + 4.0)?;
        let path: PathBuf = dir.join("sweep.wav");
        std::fs::write(
            &path,
            badline_cli::audio::wav_i16(&samples, 2, sys.stream_rate()),
        )
        .map_err(|e| e.to_string())?;
        let done = u.read_mem(0x02, 1)?[0] == 0xA5;
        std::fs::write(dir.join("dump.u64.bin"), u.read_mem(0xC000, DUMP)?)
            .map_err(|e| e.to_string())?;
        println!(
            "U64: {} ({lost} packets lost{})",
            path.display(),
            if done { "" } else { ", probe NOT finished" }
        );
        u.reset()?;
    }
    Ok(())
}

/// Probes may leave results at $C000 (e.g. OSC3 checks); both sides dump it.
const DUMP: usize = 0x400;

/// Run the probe on badline with audio at 4× the stream rate (from the RUN on); returns
/// the samples and the $C000 dump.
fn badline_run(
    prg: &[u8],
    model: SidModel,
    seconds: f64,
    sys: System,
) -> Result<(Vec<f32>, Vec<u8>), String> {
    let roms = badline_cli::roms::load(&crate::root().join("roms"))?;
    let booted = tp::boot(roms, None)?;
    let mut m: C64 = if sys.ntsc { booted.ntsc } else { booted.plain };
    m.set_sid_model(model);
    m.load_prg(prg)?;
    m.type_text_buffered("RUN\n", 1_000_000);
    // The U64 stream has its own analog path: compare against the chip output.
    m.set_sid_board(badline_core::c64::sid::Board::Off);
    m.set_audio_rate(sys.stream_rate() * 4);
    let mut ours = Vec::new();
    let mut left = (seconds * m.clock_hz() as f64) as u64;
    while left > 0 {
        let n = left.min(19_656);
        m.run_cycles(n);
        ours.extend(m.take_audio());
        left -= n;
    }
    if m.bus.peek(0x02) != 0xA5 {
        return Err("badline: probe did not finish".into());
    }
    let dump = (0..DUMP as u16).map(|i| m.bus.peek(0xC000 + i)).collect();
    Ok((ours, dump))
}
