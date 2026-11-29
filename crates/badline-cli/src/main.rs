//! `badline` – headless runner, benchmark and MCP server.

mod mcp;
mod roms;
mod screenshot;
mod util;

use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Instant;

use badline_core::PAL_CPU_HZ;
use badline_core::c64::C64;
use badline_core::machine::BareMachine;
use clap::{Parser, Subcommand};

#[derive(Parser)]
#[command(
    name = "badline",
    version,
    about = "badline – cycle-exact C64 emulator (headless tools)"
)]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Run a binary on the bare 6510 test machine (flat 64 KiB RAM).
    Run {
        file: String,
        /// Load address (default: PRG header, else $0000).
        #[arg(long, value_parser = util::parse_addr)]
        load: Option<u16>,
        /// Start PC (default: load address).
        #[arg(long, value_parser = util::parse_addr)]
        pc: Option<u16>,
        #[arg(long, default_value_t = 100_000_000)]
        max_cycles: u64,
        /// Print every executed instruction.
        #[arg(long)]
        trace: bool,
    },
    /// Boot a C64 (stock ROMs), optionally load a PRG and type text; print the screen.
    C64 {
        /// PRG to load after boot (BASIC programs are started with RUN).
        #[arg(long)]
        prg: Option<String>,
        /// Text to type after boot (and after loading); `\n` = RETURN.
        #[arg(long = "type")]
        text: Option<String>,
        /// Cycles to run after the last input (default ≈ 1 s PAL).
        #[arg(long, default_value_t = 1_000_000)]
        cycles: u64,
        /// Write a PNG of the last complete frame.
        #[arg(long)]
        screenshot: Option<PathBuf>,
        /// Screenshot region: visible (384×272), full (504×312 raw) or window (320×200).
        #[arg(long, default_value = "visible")]
        crop: String,
        /// Integer screenshot scale.
        #[arg(long, default_value_t = 2)]
        scale: usize,
        #[arg(long)]
        roms: Option<PathBuf>,
    },
    /// Show, or download, the C64 system ROMs.
    Roms {
        #[command(subcommand)]
        action: RomsCmd,
        /// ROM directory (default: $BADLINE_ROMS, ./roms, or the platform data dir).
        #[arg(long, global = true)]
        dir: Option<PathBuf>,
    },
    /// Measure core speed against PAL realtime.
    Bench {
        /// Program to run (default: built-in ALU loop).
        file: Option<String>,
        #[arg(long, value_parser = util::parse_addr)]
        load: Option<u16>,
        #[arg(long, value_parser = util::parse_addr)]
        pc: Option<u16>,
        #[arg(long, default_value_t = 200_000_000)]
        cycles: u64,
        /// Benchmark the C64 (boot + BASIC idle loop) instead of the bare CPU.
        #[arg(long)]
        c64: bool,
        #[arg(long)]
        roms: Option<PathBuf>,
    },
    /// Serve the MCP endpoint (streamable HTTP).
    Mcp {
        #[arg(long, default_value = "127.0.0.1:6464")]
        listen: String,
        /// ROM directory for the C64 machine.
        #[arg(long)]
        roms: Option<PathBuf>,
    },
}

#[derive(Subcommand)]
enum RomsCmd {
    /// Show which ROMs are present and whether they are the stock images.
    Status,
    /// Download the stock ROMs from zimmers.net (SHA-256 verified).
    Fetch,
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    let result = match cli.cmd {
        Cmd::Run {
            file,
            load,
            pc,
            max_cycles,
            trace,
        } => run(&file, load, pc, max_cycles, trace),
        Cmd::C64 {
            prg,
            text,
            cycles,
            screenshot,
            crop,
            scale,
            roms,
        } => c64(prg.as_deref(), text.as_deref(), cycles, roms.as_deref()).and_then(|m| {
            match screenshot {
                Some(path) => {
                    let png = screenshot::png(
                        &m.bus.vic.last_frame[..],
                        screenshot::Crop::by_name(&crop)?,
                        scale,
                    )?;
                    std::fs::write(&path, png).map_err(|e| format!("{}: {e}", path.display()))?;
                    eprintln!("screenshot: {}", path.display());
                    Ok(())
                }
                None => Ok(()),
            }
        }),
        Cmd::Roms { action, dir } => {
            let dir = roms::resolve_dir(dir.as_deref());
            match action {
                RomsCmd::Status => {
                    print!("{}", roms::status(&dir));
                    Ok(())
                }
                RomsCmd::Fetch => roms::fetch(&dir).map(|s| print!("{s}")),
            }
        }
        Cmd::Bench {
            file,
            load,
            pc,
            cycles,
            c64,
            roms,
        } => {
            if c64 {
                bench_c64(cycles, roms.as_deref())
            } else {
                bench(file.as_deref(), load, pc, cycles)
            }
        }
        Cmd::Mcp { listen, roms } => mcp::serve(&listen, roms::resolve_dir(roms.as_deref())),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::FAILURE
        }
    }
}

fn run(
    file: &str,
    load: Option<u16>,
    pc: Option<u16>,
    max_cycles: u64,
    trace: bool,
) -> Result<(), String> {
    let mut m = BareMachine::new();
    let (addr, len) = util::load_file(&mut m, file, load)?;
    m.cpu.set_pc(pc.unwrap_or(addr));
    eprintln!("loaded {len} bytes at ${addr:04X}, start ${:04X}", m.cpu.pc);
    let stop = if trace {
        loop {
            if m.cpu.is_jammed() {
                break badline_core::machine::StopReason::Jammed;
            }
            if m.cpu.cycles >= max_cycles {
                break badline_core::machine::StopReason::CycleLimit;
            }
            let pc = m.cpu.pc;
            let (text, _) = util::disasm_at(&m, pc);
            println!("{pc:04X}  {text:<24} {}", util::regs_line(&m.cpu));
            m.step();
            if m.cpu.pc == pc {
                break badline_core::machine::StopReason::Trap(pc);
            }
        }
    } else {
        m.run(max_cycles)
    };
    println!("stop: {stop}");
    println!("{}", util::regs_line(&m.cpu));
    Ok(())
}

fn c64(
    prg: Option<&str>,
    text: Option<&str>,
    cycles: u64,
    roms_dir: Option<&std::path::Path>,
) -> Result<Box<C64>, String> {
    let roms = roms::load(&roms::resolve_dir(roms_dir))?;
    let mut m = Box::new(C64::new(roms));
    if !m.run_until_ready(10_000_000) {
        return Err(format!(
            "no READY. after 10M cycles\n{}",
            m.screen_text().join("\n")
        ));
    }
    let mut typed = text.map(|t| t.replace("\\n", "\n")).unwrap_or_default();
    if let Some(path) = prg {
        let data = std::fs::read(path).map_err(|e| format!("{path}: {e}"))?;
        let (start, end) = m.load_prg(&data)?;
        eprintln!("loaded {path}: ${start:04X}-${:04X}", end.wrapping_sub(1));
        if start == 0x0801 && text.is_none() {
            typed = "RUN\n".into();
        }
    }
    if !typed.is_empty() && !m.type_text(&typed, 50_000_000) {
        return Err("keyboard buffer not consumed (is BASIC waiting for input?)".into());
    }
    m.run_cycles(cycles);
    for line in m.screen_text() {
        println!("{line}");
    }
    eprintln!("{}", util::regs_line(&m.cpu));
    Ok(m)
}

fn bench_c64(cycles: u64, roms_dir: Option<&std::path::Path>) -> Result<(), String> {
    let roms = roms::load(&roms::resolve_dir(roms_dir))?;
    let mut m = C64::new(roms);
    let t = Instant::now();
    m.run_cycles(cycles);
    let secs = t.elapsed().as_secs_f64();
    let mhz = cycles as f64 / secs / 1e6;
    println!(
        "{cycles} cycles in {secs:.3} s = {mhz:.1} MHz = {:.1}x PAL realtime (C64, stub SID)",
        cycles as f64 / secs / PAL_CPU_HZ
    );
    if !m.screen_contains("READY.") {
        return Err("C64 did not reach READY.".into());
    }
    Ok(())
}

fn bench(
    file: Option<&str>,
    load: Option<u16>,
    pc: Option<u16>,
    cycles: u64,
) -> Result<(), String> {
    let mut m = BareMachine::new();
    match file {
        Some(f) => {
            let (addr, _) = util::load_file(&mut m, f, load)?;
            m.cpu.set_pc(pc.unwrap_or(addr));
        }
        None => {
            // Endless mix of loads, ALU, RMW and branches.
            #[rustfmt::skip]
            let prog = [
                0xA2, 0x00,       // LDX #0
                0xBD, 0x00, 0x10, // LDA $1000,X
                0x69, 0x01,       // ADC #1
                0x9D, 0x00, 0x10, // STA $1000,X
                0xFE, 0x00, 0x11, // INC $1100,X
                0xE8,             // INX
                0xD0, 0xF3,       // BNE -13
                0x4C, 0x00, 0x02, // JMP $0200
            ];
            m.load(0x0200, &prog);
            m.cpu.set_pc(0x0200);
        }
    }
    let t = Instant::now();
    let start = m.cpu.cycles;
    while m.cpu.cycles - start < cycles {
        for _ in 0..10_000 {
            m.tick();
        }
        if m.cpu.is_jammed() {
            return Err("CPU jammed during benchmark".into());
        }
    }
    let secs = t.elapsed().as_secs_f64();
    let done = (m.cpu.cycles - start) as f64;
    let mhz = done / secs / 1e6;
    println!(
        "{done:.0} cycles in {secs:.3} s = {mhz:.1} MHz = {:.1}x PAL realtime (bare CPU)",
        done / secs / PAL_CPU_HZ
    );
    Ok(())
}
