//! `cargo xtask oracle`: run a PRG on badline and on x64sc up to the same sync point
//! (PC breakpoint + hit count, or the $D7FF debug-cartridge write) and diff the
//! machine state: CPU registers, raster position, RAM, VIC/CIA registers and frame.

use std::path::PathBuf;

use badline_cli::testprogs::{self as tp};
use badline_core::c64::C64;
use badline_core::c64::cia::CiaModel;
use badline_core::machine::Machine;

use crate::vice::{self, Monitor};

#[derive(Clone, Copy, Debug)]
pub enum Sync {
    /// Before executing the instruction at `pc` for the `hits`-th time.
    Break { pc: u16, hits: u32 },
    /// Right after the write to $D7FF.
    Exit,
}

pub struct Options {
    pub prg: PathBuf,
    pub sync: Sync,
    pub cia_new: bool,
    pub max_cycles: u64,
    pub out: PathBuf,
    pub port: u16,
}

/// Machine state at the sync point, in emulator-neutral form.
pub struct State {
    /// PC, A, X, Y, SP, P, $00, $01.
    pub regs: Vec<(&'static str, u16)>,
    /// Raster line and cycle as reported (badline: VIC cycle 1..=63; VICE: its CYC).
    pub raster: (u16, u16),
    pub ram: Vec<u8>,
    /// $D000-$DFFF without side effects.
    pub io: Vec<u8>,
    pub frame: Vec<u8>,
}

const REG_NAMES: [&str; 8] = ["PC", "A", "X", "Y", "SP", "FL", "00", "01"];

fn badline_state(o: &Options) -> Result<State, String> {
    let roms = badline_cli::roms::load(&crate::root().join("roms"))?;
    let mut m: C64 = tp::boot(roms, None)?.plain;
    m.set_cia_model(if o.cia_new {
        CiaModel::New
    } else {
        CiaModel::Old
    });
    let prg = std::fs::read(&o.prg).map_err(|e| format!("{}: {e}", o.prg.display()))?;
    m.load_prg(&prg)?;
    m.type_text_buffered("RUN\n", 1_000_000);
    let limit = m.cpu.cycles + o.max_cycles;
    match o.sync {
        Sync::Exit => {
            while m.bus.exit_code.is_none() && m.cpu.cycles < limit {
                m.tick();
            }
            if m.bus.exit_code.is_none() {
                return Err("badline: no $D7FF write before the cycle limit".into());
            }
        }
        Sync::Break { pc, hits } => {
            let mut n = 0;
            loop {
                if m.cpu.pc == pc {
                    n += 1;
                    if n == hits {
                        break;
                    }
                }
                if m.cpu.cycles >= limit {
                    return Err(format!("badline: ${pc:04X} hit {n}/{hits} times"));
                }
                m.step();
            }
        }
    }
    let c = &m.cpu;
    Ok(State {
        regs: vec![
            ("PC", c.pc),
            ("A", c.a as u16),
            ("X", c.x as u16),
            ("Y", c.y as u16),
            ("SP", c.s as u16),
            ("FL", (c.p | 0x30) as u16),
            ("00", m.bus.peek(0) as u16),
            ("01", m.bus.peek(1) as u16),
        ],
        raster: (m.bus.vic.line, m.bus.vic.cycle as u16),
        ram: m.bus.ram.to_vec(),
        io: (0xD000..=0xDFFFu16).map(|a| m.bus.io_peek(a)).collect(),
        frame: tp::current_frame(&m),
    })
}

fn vice_state(o: &Options) -> Result<State, String> {
    let mut mon = Monitor::launch(o.port, o.cia_new)?;
    let (addr, op, hits) = match o.sync {
        Sync::Exit => (0xD7FF, 2, 1),
        Sync::Break { pc, hits } => (pc, 4, hits),
    };
    mon.checkpoint(addr, op)?;
    let prg = std::fs::canonicalize(&o.prg).map_err(|e| e.to_string())?;
    mon.autostart(&prg)?;
    mon.resume()?;
    for n in 1..=hits {
        let r = mon.wait_for(vice::RESP_STOPPED)?;
        if r.kind == vice::RESP_JAM {
            return Err("x64sc: CPU jammed".into());
        }
        if n < hits {
            mon.resume()?;
        }
    }
    let regs = mon.registers()?;
    let get = |name: &str| regs.iter().find(|(n, _)| n == name).map_or(0, |r| r.1);
    let state = State {
        // VICE reports P without the unused bit 5 (and B); badline keeps both set.
        regs: REG_NAMES
            .iter()
            .map(|&n| (n, if n == "FL" { get(n) | 0x30 } else { get(n) }))
            .collect(),
        raster: (get("LIN"), get("CYC")),
        ram: mon.memory(0x0000, 0xFFFF, "ram")?,
        io: mon.memory(0xD000, 0xDFFF, "io")?,
        frame: mon.display()?,
    };
    mon.quit();
    Ok(state)
}

/// Contiguous ranges where `a` and `b` differ (gaps ≤ 4 bytes merged).
fn diff_ranges(a: &[u8], b: &[u8], base: u16) -> Vec<(u16, u16)> {
    let mut out: Vec<(u16, u16)> = Vec::new();
    for (i, (x, y)) in a.iter().zip(b).enumerate() {
        if x != y {
            let addr = base + i as u16;
            match out.last_mut() {
                Some(r) if addr - r.1 <= 4 => r.1 = addr,
                _ => out.push((addr, addr)),
            }
        }
    }
    out
}

fn hex(bytes: &[u8]) -> String {
    bytes
        .iter()
        .map(|b| format!("{b:02X}"))
        .collect::<Vec<_>>()
        .join(" ")
}

pub fn run(o: &Options) -> Result<(), String> {
    let ours = badline_state(o)?;
    let vice = vice_state(o)?;
    let sync = match o.sync {
        Sync::Exit => "$D7FF write".to_string(),
        Sync::Break { pc, hits } => format!("PC=${pc:04X} hit #{hits}"),
    };
    println!("sync: {sync} in {}", o.prg.display());
    println!("{:<6} {:>8} {:>8}", "", "badline", "x64sc");
    for ((name, a), (_, b)) in ours.regs.iter().zip(&vice.regs) {
        let mark = if a == b { "" } else { "  <--" };
        println!("{name:<6} {a:>8X} {b:>8X}{mark}");
    }
    println!(
        "raster {:>4}/{:<3} {:>4}/{:<3}  (line/cycle; badline cycles 1..=63, VICE CYC as reported)",
        ours.raster.0, ours.raster.1, vice.raster.0, vice.raster.1
    );

    let ram = diff_ranges(&ours.ram, &vice.ram, 0);
    println!("RAM: {} differing ranges", ram.len());
    for &(s, e) in ram.iter().take(40) {
        let (s, e) = (s as usize, e as usize);
        let n = (e - s + 1).min(16);
        println!(
            "  ${s:04X}-${e:04X}  badline {}  x64sc {}",
            hex(&ours.ram[s..s + n]),
            hex(&vice.ram[s..s + n])
        );
    }
    for (name, start, len) in [
        ("VIC", 0x000, 0x2F),
        ("CIA1", 0xC00, 16),
        ("CIA2", 0xD00, 16),
    ] {
        let a = &ours.io[start..start + len];
        let b = &vice.io[start..start + len];
        let diffs: Vec<String> = (0..len)
            .filter(|&i| a[i] != b[i])
            .map(|i| format!("${:04X}: {:02X}/{:02X}", 0xD000 + start + i, a[i], b[i]))
            .collect();
        if diffs.is_empty() {
            println!("{name}: equal");
        } else {
            println!("{name}: {} (badline/x64sc)", diffs.join(", "));
        }
    }
    // Full RAM images for offline diffs (e.g. result tables a test logs to RAM).
    std::fs::create_dir_all(&o.out).map_err(|e| e.to_string())?;
    let stem = o.prg.file_name().unwrap_or_default().to_string_lossy();
    for (side, ram) in [("badline", &ours.ram), ("x64sc", &vice.ram)] {
        std::fs::write(o.out.join(format!("{stem}.{side}.ram")), ram).map_err(|e| e.to_string())?;
    }
    match tp::compare(&ours.frame, &vice.frame) {
        None => println!("frame: equal"),
        Some(mm) => {
            std::fs::create_dir_all(&o.out).map_err(|e| e.to_string())?;
            let path = o.out.join(format!(
                "{}.png",
                o.prg.file_name().unwrap_or_default().to_string_lossy()
            ));
            std::fs::write(&path, tp::diff_png(&ours.frame, &vice.frame)?)
                .map_err(|e| e.to_string())?;
            let shift = mm
                .shift
                .map(|(x, y)| format!(", shifted by ({x}, {y}): {} differ", mm.shift_pixels))
                .unwrap_or_default();
            println!(
                "frame: {} pixels differ, first at {:?}{shift}; diff (badline | x64sc | diff): {}",
                mm.pixels,
                mm.first,
                path.display()
            );
        }
    }
    Ok(())
}

pub fn parse_sync(s: &str) -> Result<Sync, String> {
    if s == "exit" {
        return Ok(Sync::Exit);
    }
    let (pc, hits) = s.split_once(':').unwrap_or((s, "1"));
    let pc = pc.trim_start_matches('$').trim_start_matches("0x");
    Ok(Sync::Break {
        pc: u16::from_str_radix(pc, 16).map_err(|e| format!("bad PC {pc}: {e}"))?,
        hits: hits
            .parse()
            .map_err(|e| format!("bad hit count {hits}: {e}"))?,
    })
}

pub fn usage() -> &'static str {
    "usage: cargo xtask oracle <prg> [--sync exit|<hexpc>[:hits]] [--cia new] \
     [--max-cycles N] [--out DIR] [--port N]"
}

pub fn parse_args(args: &[String]) -> Result<Options, String> {
    let mut o = Options {
        prg: PathBuf::new(),
        sync: Sync::Exit,
        cia_new: false,
        max_cycles: 200_000_000,
        out: crate::root().join("target/oracle"),
        port: 6510,
    };
    let mut it = args.iter();
    while let Some(a) = it.next() {
        let mut val = || {
            it.next()
                .cloned()
                .ok_or_else(|| format!("{a} needs a value"))
        };
        match a.as_str() {
            "--sync" => o.sync = parse_sync(&val()?)?,
            "--cia" => o.cia_new = val()? == "new",
            "--max-cycles" => o.max_cycles = val()?.parse().map_err(|e| format!("{e}"))?,
            "--out" => o.out = PathBuf::from(val()?),
            "--port" => o.port = val()?.parse().map_err(|e| format!("{e}"))?,
            p if !p.starts_with("--") && o.prg.as_os_str().is_empty() => o.prg = PathBuf::from(p),
            _ => return Err(usage().into()),
        }
    }
    if o.prg.as_os_str().is_empty() {
        return Err(usage().into());
    }
    Ok(o)
}
