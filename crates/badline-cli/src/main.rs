//! `badline` – headless runner, benchmark and MCP server.

mod mcp;
mod util;

use std::process::ExitCode;
use std::time::Instant;

use badline_core::PAL_CPU_HZ;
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
    /// Measure core speed (bare CPU) against PAL realtime.
    Bench {
        /// Program to run (default: built-in ALU loop).
        file: Option<String>,
        #[arg(long, value_parser = util::parse_addr)]
        load: Option<u16>,
        #[arg(long, value_parser = util::parse_addr)]
        pc: Option<u16>,
        #[arg(long, default_value_t = 200_000_000)]
        cycles: u64,
    },
    /// Serve the MCP endpoint (streamable HTTP).
    Mcp {
        #[arg(long, default_value = "127.0.0.1:6464")]
        listen: String,
    },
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
        Cmd::Bench {
            file,
            load,
            pc,
            cycles,
        } => bench(file.as_deref(), load, pc, cycles),
        Cmd::Mcp { listen } => mcp::serve(&listen),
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
