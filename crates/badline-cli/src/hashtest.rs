//! Frame-hash tests (#90): a plain-text spec lists programs or media, the cycles to
//! look at and the expected hash of the visible frame there. Anything badline can
//! load works (PRG, T64, D64/G64/P64/SCP/NIB/NBZ, TAP, CRT, SID); runs are
//! reproducible (ideal drive mechanics, seeded tape transport).
//!
//! Spec lines: `<name> | <file> | <cycle> | <hash or -> [| <options>]`, `#` comments,
//! `@root <dir>` makes later file paths relative to `<dir>` (itself relative to the
//! spec's folder). Cycles count from power-on and take `M` (millions) as suffix.
//! Lines sharing name, file and options are shots of one run. Options, space
//! separated: `machine=<VIC preset>` (e.g. `ntsc`, `8565`), `sid=8580`, `cia=new`,
//! `keys=<cycle>:<text>` (typed through the matrix at that cycle, repeatable; `\n`
//! = RETURN), `entry=<n>` (T64), `song=<n>` (SID), `drive=real` (keep wobble and
//! noise, still seeded), `tape=ideal` (no motor ramps, wow or flutter).
//!
//! `badline hashtest <spec…> [--update]`, MCP `hashtest`, and the dashboard's
//! `hashtests` suite run them.

use std::path::{Path, PathBuf};

use badline_core::c64::cia::CiaModel;
use badline_core::c64::sid::SidModel;
use badline_core::c64::vic::VicModel;
use badline_core::c64::{C64, Roms};
use badline_core::drive::{DosRom, MechConfig};

use crate::fastloaders::hash;
use crate::testprogs::{Frame, PEPTO, current_frame};

const M: u64 = 1_000_000;

/// One run: a file, its options and the shots to take.
#[derive(Clone, Debug)]
pub struct Case {
    pub name: String,
    pub file: PathBuf,
    /// Options as written (part of the run's identity).
    pub opts: String,
    pub machine: Option<VicModel>,
    pub sid: Option<SidModel>,
    pub cia_new: bool,
    pub keys: Vec<(u64, String)>,
    pub entry: usize,
    pub song: u16,
    pub real_drive: bool,
    pub ideal_tape: bool,
    /// (cycle, expected hash, spec line index) in cycle order.
    pub shots: Vec<(u64, Option<u64>, usize)>,
}

/// A shot's result.
#[derive(Clone, Debug)]
pub struct Shot {
    pub cycle: u64,
    pub hash: u64,
    pub want: Option<u64>,
    pub frame: Frame,
    /// Frame width (PAL 384, NTSC 411 …).
    pub width: usize,
}

impl Shot {
    pub fn ok(&self) -> bool {
        self.want == Some(self.hash)
    }
}

/// `40M`, `1500000`, `0x100`.
pub fn parse_cycles(s: &str) -> Result<u64, String> {
    let s = s.trim();
    if let Some(m) = s.strip_suffix(['M', 'm']) {
        let v: f64 = m.parse().map_err(|_| format!("bad cycle count {s:?}"))?;
        return Ok((v * M as f64).round() as u64);
    }
    crate::util::parse_num(s)
        .map(u64::from)
        .or_else(|_| s.parse().map_err(|_| format!("bad cycle count {s:?}")))
}

fn fmt_cycles(c: u64) -> String {
    if c.is_multiple_of(M) {
        format!("{}M", c / M)
    } else {
        c.to_string()
    }
}

/// Parse a spec; `base` is the folder relative file paths start from.
pub fn parse(text: &str, base: &Path) -> Result<Vec<Case>, String> {
    let mut root = base.to_path_buf();
    let mut cases: Vec<Case> = Vec::new();
    for (n, raw) in text.lines().enumerate() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let err = |e: String| format!("line {}: {e}", n + 1);
        if let Some(dir) = line.strip_prefix("@root") {
            root = base.join(dir.trim());
            continue;
        }
        let f: Vec<&str> = line.split('|').map(str::trim).collect();
        if f.len() < 4 {
            return Err(err(
                "want <name> | <file> | <cycle> | <hash> [| options]".into()
            ));
        }
        let cycle = parse_cycles(f[2]).map_err(err)?;
        let want = match f[3] {
            "" | "-" => None,
            h => Some(u64::from_str_radix(h, 16).map_err(|_| err(format!("bad hash {h:?}")))?),
        };
        let opts = f.get(4).copied().unwrap_or("").to_string();
        let file = root.join(f[1]);
        if let Some(c) = cases
            .iter_mut()
            .find(|c| c.name == f[0] && c.file == file && c.opts == opts)
        {
            c.shots.push((cycle, want, n));
            c.shots.sort_by_key(|s| s.0);
            continue;
        }
        let mut c = Case {
            name: f[0].to_string(),
            file,
            opts: opts.clone(),
            machine: None,
            sid: None,
            cia_new: false,
            keys: Vec::new(),
            entry: 0,
            song: 0,
            real_drive: false,
            ideal_tape: false,
            shots: vec![(cycle, want, n)],
        };
        for o in opts.split_whitespace() {
            let (k, v) = o.split_once('=').unwrap_or((o, ""));
            match k {
                "machine" => {
                    c.machine = Some(
                        VicModel::by_name(v).ok_or_else(|| err(format!("unknown machine {v}")))?,
                    )
                }
                "sid" => {
                    c.sid = Some(SidModel::parse(v).ok_or_else(|| err(format!("unknown SID {v}")))?)
                }
                "cia" => c.cia_new = v == "new",
                "keys" => {
                    let (at, text) = v
                        .split_once(':')
                        .ok_or_else(|| err("keys=<cycle>:<text>".into()))?;
                    c.keys
                        .push((parse_cycles(at).map_err(err)?, text.replace("\\n", "\n")));
                }
                "entry" => c.entry = v.parse().map_err(|_| err(format!("bad entry {v}")))?,
                "song" => c.song = v.parse().map_err(|_| err(format!("bad song {v}")))?,
                "drive" => c.real_drive = v == "real",
                "tape" => c.ideal_tape = v == "ideal",
                _ => return Err(err(format!("unknown option {k}"))),
            }
        }
        c.keys.sort_by_key(|k| k.0);
        cases.push(c);
    }
    Ok(cases)
}

/// Load a spec file.
pub fn load(path: &Path) -> Result<Vec<Case>, String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let base = path.parent().unwrap_or(Path::new("."));
    parse(&text, base).map_err(|e| format!("{}: {e}", path.display()))
}

/// The spec text with the hashes of `results` filled in (comments and order kept).
pub fn update(text: &str, results: &[(&Case, &[Shot])]) -> String {
    let mut lines: Vec<String> = text.lines().map(str::to_string).collect();
    for (case, shots) in results {
        for (&(cycle, _, n), shot) in case.shots.iter().zip(shots.iter()) {
            debug_assert_eq!(cycle, shot.cycle);
            let mut f: Vec<String> = lines[n].split('|').map(|s| s.trim().to_string()).collect();
            f[3] = format!("{:016x}", shot.hash);
            lines[n] = f.join(" | ");
        }
    }
    let mut out = lines.join("\n");
    out.push('\n');
    out
}

/// Boot, start the file, take the shots.
pub fn run(case: &Case, roms: Roms, dos: Option<DosRom>) -> Result<Vec<Shot>, String> {
    let path = &case.file;
    let lower = path.to_string_lossy().to_ascii_lowercase();
    let ext = lower.rsplit('.').next().unwrap_or("");
    let disk = matches!(ext, "d64" | "g64" | "p64" | "scp" | "nib" | "nbz");
    let mut m = C64::new(roms);
    if let Some(v) = case.machine {
        m.set_vic_model(v);
    }
    if let Some(s) = case.sid {
        m.set_sid_model(s);
    }
    if case.cia_new {
        m.set_cia_model(CiaModel::New);
    }
    if disk {
        let dos = dos.ok_or("no 1541 DOS ROM (badline roms fetch)")?;
        m.set_drive(8, Some(dos));
        m.set_drive_config(
            8,
            if case.real_drive {
                MechConfig::default()
            } else {
                MechConfig::ideal()
            },
        );
    }
    if case.ideal_tape {
        m.set_tape_config(badline_core::c64::datasette::TapeConfig::ideal());
    }
    let last = case.shots.last().map_or(0, |s| s.0);
    if ext == "crt" {
        // Plugged in at power-on.
        m.bus
            .set_cartridge(Some(crate::util::load_cartridge(path)?));
    } else {
        if !m.run_until_ready(10 * M) {
            return Err("C64 did not reach READY".into());
        }
        let read = || std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()));
        match ext {
            _ if disk => {
                m.attach_disk(8, Some(badline_core::media::Disk::from_image(&read()?)?));
                m.autoload(8, 100 * M)?;
            }
            "tap" => {
                let tap = badline_core::media::tap::Tap::parse(&read()?)?;
                m.insert_tape(Some(&tap));
                m.autoload_tape(last)?;
            }
            "sid" => {
                let tune = badline_core::c64::psid::SidTune::parse(&read()?)?;
                m.start_sid_tune(&tune, case.song)?;
            }
            "prg" | "t64" => {
                let prg = if ext == "t64" {
                    crate::util::t64_entry(path, case.entry)?.0
                } else {
                    read()?
                };
                let (start, _) = m.load_prg(&prg)?;
                let cmd = if start == 0x0801 {
                    "RUN\n".to_string()
                } else {
                    format!("SYS{start}\n")
                };
                if !m.type_text(&cmd, 50 * M) {
                    return Err("RUN not consumed".into());
                }
            }
            _ => return Err(format!("{}: unknown file type", path.display())),
        }
    }
    let mut keys = case.keys.iter().peekable();
    let mut shots = Vec::new();
    for &(at, want, _) in &case.shots {
        while let Some((kc, text)) = keys.peek()
            && *kc <= at
        {
            m.run_cycles(kc.saturating_sub(m.cpu.cycles));
            m.type_keys(text);
            keys.next();
        }
        if m.cpu.cycles > at {
            return Err(format!(
                "start-up ran past shot cycle {} (at {})",
                fmt_cycles(at),
                m.cpu.cycles
            ));
        }
        m.run_cycles(at - m.cpu.cycles);
        let frame = current_frame(&m);
        shots.push(Shot {
            cycle: at,
            hash: hash(&frame),
            want,
            frame,
            width: m.bus.vic.timing().visible_w,
        });
    }
    Ok(shots)
}

/// Indexed PNG of a shot (Pepto palette, like the testprogs references).
pub fn png(shot: &Shot) -> Result<Vec<u8>, String> {
    let h = shot.frame.len() / shot.width;
    let mut out = Vec::new();
    let mut enc = png::Encoder::new(&mut out, shot.width as u32, h as u32);
    enc.set_color(png::ColorType::Indexed);
    enc.set_depth(png::BitDepth::Eight);
    enc.set_palette(PEPTO.concat());
    let mut w = enc.write_header().map_err(|e| e.to_string())?;
    w.write_image_data(&shot.frame).map_err(|e| e.to_string())?;
    w.finish().map_err(|e| e.to_string())?;
    Ok(out)
}

/// File name for a shot's PNG.
pub fn shot_name(case: &Case, cycle: u64) -> String {
    format!("{}-{}", case.name, fmt_cycles(cycle)).replace(['/', '\\', ' '], "_")
}

/// Run all cases on up to `workers` threads (results in case order). Missing files
/// come back as `Err` starting with "missing".
pub fn run_all(
    cases: &[Case],
    roms: &Roms,
    dos: Option<&DosRom>,
    workers: usize,
) -> Vec<Result<Vec<Shot>, String>> {
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};
    // Longest runs first: they bound the wall time.
    let mut order: Vec<usize> = (0..cases.len()).collect();
    order.sort_by_key(|&i| std::cmp::Reverse(cases[i].shots.last().map_or(0, |s| s.0)));
    let next = AtomicUsize::new(0);
    let out = Mutex::new(vec![None; cases.len()]);
    std::thread::scope(|s| {
        for _ in 0..workers.max(1).min(cases.len().max(1)) {
            s.spawn(|| {
                loop {
                    let n = next.fetch_add(1, Ordering::Relaxed);
                    let Some(&i) = order.get(n) else { break };
                    let c = &cases[i];
                    let r = if c.file.exists() {
                        run(c, roms.clone(), dos.cloned())
                    } else {
                        Err(format!("missing {}", c.file.display()))
                    };
                    out.lock().unwrap()[i] = Some(r);
                }
            });
        }
    });
    out.into_inner()
        .unwrap()
        .into_iter()
        .map(Option::unwrap)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spec_groups_shots_and_reads_options() {
        let text = "# c\n@root media\n\
            a | x.prg | 40M | 00000000000000ff | machine=ntsc keys=90M:1\n\
            a | x.prg | 20M | - | machine=ntsc keys=90M:1\n\
            b | y.d64 | 1500000 | -\n";
        let c = parse(text, Path::new("/s")).unwrap();
        assert_eq!(c.len(), 2);
        assert_eq!(c[0].file, Path::new("/s/media/x.prg"));
        assert_eq!(c[0].shots, vec![(20 * M, None, 3), (40 * M, Some(0xFF), 2)]);
        assert_eq!(c[0].machine, Some(VicModel::Mos6567R8));
        assert_eq!(c[0].keys, vec![(90 * M, "1".to_string())]);
        assert_eq!(c[1].shots[0].0, 1_500_000);
        assert!(parse("a | x | 1M | zz", Path::new(".")).is_err());
        assert!(parse("a | x | 1M | - | bogus=1", Path::new(".")).is_err());
    }

    #[test]
    fn update_fills_hashes_in_place() {
        let text =
            "# keep\na | x.prg | 2M | - | sid=8580\na | x.prg | 1M | 0000000000000001 | sid=8580\n";
        let c = parse(text, Path::new(".")).unwrap();
        let shot = |cycle, hash| Shot {
            cycle,
            hash,
            want: None,
            frame: Vec::new(),
            width: 1,
        };
        let shots = [shot(M, 0xAB), shot(2 * M, 0xCD)];
        let out = update(text, &[(&c[0], &shots)]);
        assert_eq!(
            out,
            "# keep\na | x.prg | 2M | 00000000000000cd | sid=8580\na | x.prg | 1M | 00000000000000ab | sid=8580\n"
        );
    }
}
