//! `cargo xtask u64-waves`: OSC3 sweeps of the real SIDs in the Ultimate 64 (M6b).
//!
//! For every waveform control value and start delay the probe `probes/osc3-sweep.asm`
//! runs voice 3 from a test-bit reset and stores 16384 OSC3 reads. The accumulator value
//! at each read comes from running the same probe with a plain sawtooth on badline
//! (the oscillator timing is independent of the waveform; the pure-waveform runs check
//! the pairing against the chip). Raw dumps and the pairing go to
//! `testdata/u64/waves/<chip>/<label>/` (local); `u64-waves tables` builds the tables
//! committed to the core from them.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use badline_cli::testprogs as tp;
use badline_core::c64::C64;
use badline_core::machine::Machine;

use crate::u64::Client;

const READS: usize = 16384;
const BUF: u16 = 0x1000;
/// Default frequency: 14 cycles × 73 = 1022 accumulator steps per read, so every
/// 12-bit index is hit ~4 times per run, 16384 reads cover just over one period.
const FREQ: u16 = 73;
/// Start delays (cycles); 73 × 0..14 spreads the read points over a 1022 step.
const DELAYS: [u32; 14] = [0, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14];

pub fn usage() -> &'static str {
    "usage: cargo xtask u64-waves sweep <6581|8580> <label> [ctrl,…] [--delays d,…] [--freq N] [--pw HEX] \
     | u64-waves pair [--freq N] | u64-waves tables <label> \
     | u64-waves verify <6581|8580> <label> [ctrl,…] [--freq N] [--delays d,…] [--offline] \
     | u64-waves noise <6581|8580> <label> [--reset-frames N] [--offline]"
}

fn chip_base(chip: &str) -> Result<u16, String> {
    match chip {
        "6581" => Ok(0xD400),
        "8580" => Ok(0xD420),
        _ => Err(format!(
            "unknown chip {chip} (6581 = socket 1 $D400, 8580 = socket 2 $D420)"
        )),
    }
}

pub fn data_dir() -> PathBuf {
    crate::root().join("testdata/u64/waves")
}

/// Assemble the sweep probe for one configuration.
pub fn probe(base: u16, ctrl: u8, freq: u16, pw: u16, delay: u32) -> Result<Vec<u8>, String> {
    let src = std::fs::read_to_string(crate::root().join("xtask/probes/osc3-sweep.asm"))
        .map_err(|e| e.to_string())?;
    let mut d = String::new();
    let mut left = delay;
    if left % 2 == 1 {
        if left < 3 {
            return Err(format!("delay {delay} not encodable"));
        }
        d.push_str("        bit $ea\n");
        left -= 3;
    }
    for _ in 0..left / 2 {
        d.push_str("        nop\n");
    }
    let src = src
        .replace(";DELAY\n", &d)
        .replace("BASE", &format!("${base:04x}"))
        .replace("CTRL", &format!("${ctrl:02x}"))
        .replace("FREQ", &format!("{freq}"))
        .replace("PWIDTH", &format!("{pw}"));
    let dir = crate::root().join("target/u64/build");
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let asm = dir.join(format!(
        "sweep-{base:04x}-{ctrl:02x}-{freq}-{pw}-{delay}.asm"
    ));
    let prg = asm.with_extension("prg");
    std::fs::write(&asm, src).map_err(|e| e.to_string())?;
    let st = Command::new("acme")
        .args(["-f", "cbm", "-o"])
        .arg(&prg)
        .arg(&asm)
        .stdout(std::process::Stdio::null())
        .status()
        .map_err(|e| format!("acme: {e}"))?;
    if !st.success() {
        return Err(format!("acme failed on {}", asm.display()));
    }
    std::fs::read(&prg).map_err(|e| e.to_string())
}

/// Accumulator of voice 3 at each OSC3 read and badline's read value (sawtooth run).
pub fn pairing(prg: &[u8]) -> Result<(Vec<u32>, Vec<u8>), String> {
    let roms = badline_cli::roms::load(&crate::root().join("roms"))?;
    let mut m: C64 = tp::boot(roms, None)?.plain;
    m.load_prg(prg)?;
    m.type_text_buffered("RUN\n", 1_000_000);
    // The read loop: `lda $d41b` / `lda $d43b` (AD 1B D4 or AD 3B D4).
    let pos = prg
        .windows(3)
        .position(|w| w[0] == 0xAD && (w[1] == 0x1B || w[1] == 0x3B) && w[2] == 0xD4)
        .ok_or("probe read loop not found")?;
    let pc = 0x0801 + pos as u16 - 2;
    let limit = m.cpu.cycles + 20_000_000;
    let mut accs = Vec::with_capacity(READS);
    let mut vals = Vec::with_capacity(READS);
    while accs.len() < READS {
        if m.cpu.cycles > limit {
            return Err("badline: probe did not finish".into());
        }
        let at = m.cpu.pc;
        m.step();
        if at == pc {
            accs.push(m.bus.sid.voices[2].acc);
            vals.push(m.cpu.a);
        }
    }
    Ok((accs, vals))
}

fn run_u64(u: &Client, prg: &[u8]) -> Result<Vec<u8>, String> {
    u.write_mem(0x02, &[0])?;
    u.run_prg(prg)?;
    // readmem is a DMA access that halts the CPU: polling during the sweep would shift
    // its timing. The probe needs ~0.6 s (test hold + 230k-cycle read loop).
    std::thread::sleep(Duration::from_millis(1200));
    let deadline = Instant::now() + Duration::from_secs(10);
    while u.read_mem(0x02, 1)?[0] != 0xA5 {
        if Instant::now() > deadline {
            return Err("U64: probe did not finish".into());
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    u.read_mem(BUF, READS)
}

fn write_u32s(path: &Path, v: &[u32]) -> Result<(), String> {
    let bytes: Vec<u8> = v.iter().flat_map(|x| x.to_le_bytes()).collect();
    std::fs::write(path, bytes).map_err(|e| e.to_string())
}

fn parse_list(s: &str, radix: u32) -> Result<Vec<u32>, String> {
    s.split(',')
        .map(|t| {
            u32::from_str_radix(t.trim().trim_start_matches('$'), radix)
                .map_err(|e| format!("bad value {t}: {e}"))
        })
        .collect()
}

pub fn run(args: &[String]) -> Result<(), String> {
    let mut pos = Vec::new();
    let mut delays: Vec<u32> = DELAYS.to_vec();
    let mut freq = FREQ;
    let mut base_override: Option<u16> = None;
    let mut offline = false;
    let mut reset_frames: Option<u16> = None;
    let mut pw: u16 = 0;
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--delays" => delays = parse_list(it.next().ok_or("--delays d,…")?, 10)?,
            "--freq" => {
                freq = it
                    .next()
                    .ok_or("--freq N")?
                    .parse()
                    .map_err(|e| format!("{e}"))?
            }
            "--offline" => offline = true,
            "--pw" => {
                let v = it.next().ok_or("--pw HEX")?;
                pw = u16::from_str_radix(v.trim_start_matches('$'), 16)
                    .map_err(|e| format!("{e}"))?
            }
            "--reset-frames" => {
                reset_frames = Some(
                    it.next()
                        .ok_or("--reset-frames N")?
                        .parse()
                        .map_err(|e| format!("{e}"))?,
                )
            }
            "--base" => {
                let b = it.next().ok_or("--base HEX")?;
                base_override = Some(
                    u16::from_str_radix(b.trim_start_matches('$'), 16)
                        .map_err(|e| format!("{e}"))?,
                )
            }
            _ => pos.push(a.clone()),
        }
    }
    match pos.first().map(String::as_str) {
        Some("pair") => {
            let dir = data_dir().join(format!("pair-f{freq}"));
            std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
            for &d in &delays {
                let (accs, vals) = pairing(&probe(0xD400, 0x20, freq, 0, d)?)?;
                let bad = accs
                    .iter()
                    .zip(&vals)
                    .filter(|(a, v)| (*a >> 16) as u8 != **v)
                    .count();
                write_u32s(&dir.join(format!("d{d}.acc")), &accs)?;
                println!("delay {d}: first acc ${:06X}, {bad} saw reads off", accs[0]);
            }
            Ok(())
        }
        Some("verify") => {
            let chip = pos.get(1).ok_or(usage())?;
            let label = pos.get(2).ok_or(usage())?;
            let ctrls: Vec<u8> = match pos.get(3) {
                Some(s) => parse_list(s, 16)?.into_iter().map(|c| c as u8).collect(),
                None => vec![0x30, 0x50, 0x60, 0x70],
            };
            verify(chip, label, &ctrls, freq, pw, &delays, offline)
        }
        Some("tables") => tables(pos.get(1).ok_or(usage())?, freq),
        Some("noise") => {
            let chip = pos.get(1).ok_or(usage())?;
            let label = pos.get(2).ok_or(usage())?;
            noise(chip, label, reset_frames, offline)
        }
        Some("sweep") => {
            let chip = pos.get(1).ok_or(usage())?;
            let label = pos.get(2).ok_or(usage())?;
            let base = match base_override {
                Some(b) => b,
                None => chip_base(chip)?,
            };
            let ctrls: Vec<u8> = match pos.get(3) {
                Some(s) => parse_list(s, 16)?.into_iter().map(|c| c as u8).collect(),
                None => vec![0x10, 0x20, 0x30, 0x40, 0x50, 0x60, 0x70],
            };
            let dir = data_dir().join(chip).join(label);
            std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
            let u = Client::from_env()?;
            let t0 = Instant::now();
            for &c in &ctrls {
                for &d in &delays {
                    let data = run_u64(&u, &probe(base, c, freq, pw, d)?)?;
                    let name = format!("c{c:02x}-f{freq}-d{d}.bin");
                    std::fs::write(dir.join(&name), &data).map_err(|e| e.to_string())?;
                }
                println!(
                    "{chip} ctrl ${c:02X}: {} runs, {:.0} s",
                    delays.len(),
                    t0.elapsed().as_secs_f64()
                );
            }
            Ok(())
        }
        _ => Err(usage().into()),
    }
}

/// Combinations stored in the core tables, in file order (ST, PT, PS, PST).
pub const COMBOS: [u8; 4] = [0x30, 0x50, 0x60, 0x70];
/// Sweep frequency of the fast tables: the 12-bit index advances every cycle.
const FAST_FREQ: u16 = 4099;

fn read_u32s(path: &Path) -> Result<Vec<u32>, String> {
    let b = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(b.as_chunks::<4>()
        .0
        .iter()
        .map(|c| u32::from_le_bytes(*c))
        .collect())
}

/// Majority table, votes per index, minority votes per index.
type Majority = (Vec<u8>, Vec<u32>, Vec<u32>);

/// Majority OSC3 value per 12-bit accumulator index over all runs of one
/// configuration; ties go to the lower value. Returns (table, votes, minority votes).
fn majority(chip: &str, label: &str, ctrl: u8, freq: u16) -> Result<Majority, String> {
    // The 8580 shows the previous cycle's waveform in OSC3 (one cycle more than the
    // 6581, measured with both chips at both addresses – SPEC M6b).
    let lat = if chip == "8580" { freq as u32 } else { 0 };
    let mut hist = vec![[0u32; 256]; 4096];
    let dir = data_dir().join(chip).join(label);
    let mut runs = 0;
    for &d in &DELAYS {
        let f = dir.join(format!("c{ctrl:02x}-f{freq}-d{d}.bin"));
        if !f.exists() {
            continue;
        }
        let v = std::fs::read(&f).map_err(|e| e.to_string())?;
        let accs = read_u32s(&data_dir().join(format!("pair-f{freq}/d{d}.acc")))?;
        for (a, &x) in accs.iter().zip(&v) {
            hist[(a.wrapping_sub(lat) as usize & 0xFF_FFFF) >> 12][x as usize] += 1;
        }
        runs += 1;
    }
    if runs == 0 {
        return Err(format!("no sweep data for {chip}/{label} ctrl ${ctrl:02X}"));
    }
    let mut t = vec![0u8; 4096];
    let mut tot = vec![0u32; 4096];
    let mut minority = vec![0u32; 4096];
    for (i, h) in hist.iter().enumerate() {
        let (best, n) = h
            .iter()
            .enumerate()
            .fold((0, 0), |b, (v, &n)| if n > b.1 { (v, n) } else { b });
        if n == 0 {
            return Err(format!("{chip} ${ctrl:02X}: index ${i:03X} never hit"));
        }
        t[i] = best as u8;
        tot[i] = h.iter().sum();
        minority[i] = tot[i] - n;
    }
    Ok((t, tot, minority))
}

/// Build the committed combined-waveform tables from the sweeps of `label`.
fn tables(label: &str, freq: u16) -> Result<(), String> {
    let out = crate::root().join("crates/badline-core/src/c64/sid_waves");
    std::fs::create_dir_all(&out).map_err(|e| e.to_string())?;
    for chip in ["6581", "8580"] {
        // Pure waveforms check the pairing: they must read back exactly.
        for ctrl in [0x10u8, 0x20] {
            let (t, _, minority) = majority(chip, label, ctrl, freq)?;
            let bad = (0..4096usize)
                .filter(|&i| {
                    let acc = (i as u32) << 12;
                    let want = if ctrl == 0x20 {
                        (i >> 4) as u8
                    } else {
                        let tri = if acc & 0x80_0000 != 0 { !acc } else { acc };
                        ((tri >> 15) & 0xFF) as u8
                    };
                    t[i] != want
                })
                .count();
            let noisy = minority.iter().filter(|&&m| m > 0).count();
            println!("{chip} ${ctrl:02X}: {bad} indices off, {noisy} with minority votes");
            if bad > 0 {
                return Err(format!(
                    "{chip}: pure waveform ${ctrl:02X} does not read back"
                ));
            }
        }
        let mut file = Vec::with_capacity(8 * 4096);
        let mut log = String::new();
        // Slow tables (index stable, sweep at `freq`) then fast tables (index changing
        // every cycle: the `fast` sweep at 4099 – SPEC "SID combined waveforms").
        for (ctrl, label, freq) in COMBOS
            .iter()
            .map(|&c| (c, label, freq))
            .chain(COMBOS.iter().map(|&c| (c, "fast", FAST_FREQ)))
        {
            let (t, tot, minority) = majority(chip, label, ctrl, freq)?;
            let unstable: Vec<usize> = (0..4096).filter(|&i| minority[i] > 0).collect();
            println!(
                "{chip} ${ctrl:02X} f{freq}: {} nonzero, min {} votes, {} indices with minority votes",
                t.iter().filter(|&&x| x != 0).count(),
                tot.iter().min().unwrap(),
                unstable.len()
            );
            for &i in &unstable {
                log.push_str(&format!(
                    "{chip} ${ctrl:02X} f{freq} ${i:03X}: ${:02X} {}/{}\n",
                    t[i],
                    tot[i] - minority[i],
                    tot[i]
                ));
            }
            file.extend_from_slice(&t);
        }
        std::fs::write(out.join(format!("{chip}.bin")), &file).map_err(|e| e.to_string())?;
        std::fs::write(data_dir().join(format!("{chip}-{label}-unstable.txt")), log)
            .map_err(|e| e.to_string())?;
    }
    println!("tables in {}", out.display());
    Ok(())
}

/// Probe output of badline with `model` (whole run, same buffer as the U64 dump).
fn badline_run(prg: &[u8], model: badline_core::c64::sid::SidModel) -> Result<Vec<u8>, String> {
    let roms = badline_cli::roms::load(&crate::root().join("roms"))?;
    let mut m: C64 = tp::boot(roms, None)?.plain;
    m.set_sid_model(model);
    m.load_prg(prg)?;
    m.type_text_buffered("RUN\n", 1_000_000);
    let limit = m.cpu.cycles + 20_000_000;
    while m.bus.peek(0x02) != 0xA5 {
        if m.cpu.cycles > limit {
            return Err("badline: probe did not finish".into());
        }
        m.step();
    }
    Ok((0..READS).map(|i| m.bus.peek(BUF + i as u16)).collect())
}

/// Acceptance check: run probes on the chip and on badline, compare every read.
fn verify(
    chip: &str,
    label: &str,
    ctrls: &[u8],
    freq: u16,
    pw: u16,
    delays: &[u32],
    offline: bool,
) -> Result<(), String> {
    let base = chip_base(chip)?;
    let model = badline_core::c64::sid::SidModel::parse(chip).ok_or("chip")?;
    let dir = data_dir().join(chip).join(label);
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let u = if offline {
        None
    } else {
        Some(Client::from_env()?)
    };
    let (mut total, mut bad) = (0usize, 0usize);
    for &c in ctrls {
        for &d in delays {
            let prg = probe(base, c, freq, pw, d)?;
            let file = dir.join(format!("c{c:02x}-f{freq}-d{d}.bin"));
            let theirs = match &u {
                Some(u) => {
                    let t = run_u64(u, &prg)?;
                    std::fs::write(&file, &t).map_err(|e| e.to_string())?;
                    t
                }
                None => match std::fs::read(&file) {
                    Ok(t) => t,
                    Err(_) => continue,
                },
            };
            let ours = badline_run(&prg, model)?;
            let diff: Vec<usize> = (0..READS).filter(|&i| ours[i] != theirs[i]).collect();
            total += READS;
            bad += diff.len();
            print!(
                "{chip} ${c:02X} f{freq} d{d}: {} of {READS} reads differ",
                diff.len()
            );
            for &i in diff.iter().take(4) {
                print!("  [{i}] {:02X}/{:02X}", ours[i], theirs[i]);
            }
            println!();
        }
    }
    println!("{chip}: {bad} of {total} reads differ (badline/chip)");
    Ok(())
}

/// Noise writeback probe (`probes/noise-wb.asm`): all 64 pairs X+test → Y of noise
/// waveforms on the chip and on badline. Writes `<chip>/noise-<label>.log` in the format
/// of the VICE wb_testsuite samplings and prints the pairs where badline differs.
fn noise(chip: &str, label: &str, reset_frames: Option<u16>, offline: bool) -> Result<(), String> {
    let base = chip_base(chip)?;
    let model = if chip == "8580" {
        badline_core::c64::sid::SidModel::Mos8580
    } else {
        badline_core::c64::sid::SidModel::Mos6581
    };
    // ~1.2 s per pair on the 6581, ~12 s on the 8580 (noise register fill time).
    let frames = reset_frames.unwrap_or(if chip == "8580" { 600 } else { 60 });
    let src = std::fs::read_to_string(crate::root().join("xtask/probes/noise-wb.asm"))
        .map_err(|e| e.to_string())?
        .replace("BASE", &format!("${base:04x}"))
        .replace("RESET", &format!("{frames}"));
    let prg = assemble(&src, &format!("noise-{base:04x}-{frames}"))?;
    const RES: u16 = 0xC000;
    const LEN: usize = 64 * 16;
    let path = data_dir().join(chip).join(format!("noise-{label}.log"));
    let chip_data = if offline {
        parse_noise_log(&path)?
    } else {
        let u = Client::from_env()?;
        u.write_mem(0x02, &[0])?;
        u.run_prg(&prg)?;
        // No polling while the probe runs (readmem halts the CPU).
        let secs = 64.0 * (frames as f64 + 2.0) / 50.125 + 3.0;
        println!("{chip}: probe runs ~{secs:.0} s");
        std::thread::sleep(Duration::from_secs_f64(secs));
        let deadline = Instant::now() + Duration::from_secs(30);
        while u.read_mem(0x02, 1)?[0] != 0xA5 {
            if Instant::now() > deadline {
                return Err("U64: probe did not finish".into());
            }
            std::thread::sleep(Duration::from_millis(500));
        }
        let d = u.read_mem(RES, LEN)?;
        let mut log = String::new();
        for p in 0..64 {
            let (x, y) = noise_pair(p);
            log.push_str(&format!("*** ${x:02X} -> ${y:02X}\n"));
            for v in &d[p * 16..p * 16 + 11] {
                log.push_str(&format!("osc3: ${v:02X}\n"));
            }
        }
        std::fs::create_dir_all(path.parent().unwrap()).map_err(|e| e.to_string())?;
        std::fs::write(&path, log).map_err(|e| e.to_string())?;
        d
    };
    // badline: same probe with a short fill (badline fills the register by
    // NOISE_RESET_CYCLES, far below a second).
    let src = src
        .replace(&format!("#<{frames}"), "#<12")
        .replace(&format!("#>{frames}"), "#>12");
    let prg = assemble(&src, &format!("noise-{base:04x}-badline"))?;
    let roms = badline_cli::roms::load(&crate::root().join("roms"))?;
    let mut m: C64 = tp::boot(roms, None)?.plain;
    m.set_sid_model(model);
    m.load_prg(&prg)?;
    m.type_text_buffered("RUN\n", 1_000_000);
    let limit = m.cpu.cycles + 200_000_000;
    while m.bus.peek(0x02) != 0xA5 {
        if m.cpu.cycles > limit {
            return Err("badline: probe did not finish".into());
        }
        m.step();
    }
    let ours: Vec<u8> = (0..LEN).map(|i| m.bus.peek(RES + i as u16)).collect();
    let hex = |v: &[u8]| {
        v.iter()
            .map(|b| format!("{b:02X}"))
            .collect::<Vec<_>>()
            .join(" ")
    };
    let mut bad = 0;
    for p in 0..64 {
        let (x, y) = noise_pair(p);
        let c = &chip_data[p * 16..p * 16 + 11];
        let o = &ours[p * 16..p * 16 + 11];
        if c != o {
            bad += 1;
            println!(
                "${x:02X} -> ${y:02X}\n  chip    {}\n  badline {}",
                hex(c),
                hex(o)
            );
        }
    }
    println!("{chip} {label}: {bad} of 64 pairs differ");
    Ok(())
}

fn noise_pair(p: usize) -> (u8, u8) {
    (0x88 | ((p as u8 >> 3) << 4), 0x80 | ((p as u8 & 7) << 4))
}

fn parse_noise_log(path: &Path) -> Result<Vec<u8>, String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut out = vec![0u8; 64 * 16];
    let (mut p, mut i) = (usize::MAX, 0);
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("*** $") {
            let x = u8::from_str_radix(&rest[0..2], 16).map_err(|e| e.to_string())?;
            let y = u8::from_str_radix(&rest[7..9], 16).map_err(|e| e.to_string())?;
            p = (((x >> 4) & 7) as usize) * 8 + ((y >> 4) & 7) as usize;
            i = 0;
        } else if let Some(v) = line.strip_prefix("osc3: $") {
            out[p * 16 + i] = u8::from_str_radix(v.trim(), 16).map_err(|e| e.to_string())?;
            i += 1;
        }
    }
    Ok(out)
}

fn assemble(src: &str, name: &str) -> Result<Vec<u8>, String> {
    let dir = crate::root().join("target/u64/build");
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let asm = dir.join(format!("{name}.asm"));
    let prg = asm.with_extension("prg");
    std::fs::write(&asm, src).map_err(|e| e.to_string())?;
    let st = Command::new("acme")
        .args(["-f", "cbm", "-o"])
        .arg(&prg)
        .arg(&asm)
        .stdout(std::process::Stdio::null())
        .status()
        .map_err(|e| format!("acme: {e}"))?;
    if !st.success() {
        return Err(format!("acme failed on {}", asm.display()));
    }
    std::fs::read(&prg).map_err(|e| e.to_string())
}
