//! SingleStepTests (github.com/SingleStepTests/65x02, MIT): per-instruction state and
//! per-cycle bus traces for every NMOS 6502 opcode. Fetch with `cargo xtask fetch`.
//!
//! Env: `BADLINE_SST_LIMIT=<n>` tests per opcode (default: all),
//!      `BADLINE_SST_OPS=a9,6d` restrict to opcodes.

use std::path::PathBuf;

use badline_core::cpu::Cpu;
use badline_core::machine::FlatRam;
use serde::Deserialize;

#[derive(Deserialize)]
struct State {
    pc: u16,
    s: u8,
    a: u8,
    x: u8,
    y: u8,
    p: u8,
    ram: Vec<(u16, u8)>,
}

#[derive(Deserialize)]
struct Case {
    name: String,
    initial: State,
    #[serde(rename = "final")]
    fin: State,
    cycles: Vec<(u16, u8, String)>,
}

fn data_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../testdata/65x02/6502/v1")
}

fn run_case(bus: &mut FlatRam, c: &Case) -> Result<(), String> {
    let mut cpu = Cpu::new();
    cpu.set_pc(c.initial.pc);
    cpu.a = c.initial.a;
    cpu.x = c.initial.x;
    cpu.y = c.initial.y;
    cpu.s = c.initial.s;
    cpu.p = c.initial.p;
    for &(addr, v) in &c.initial.ram {
        bus.mem[addr as usize] = v;
    }
    bus.log = Some(Vec::with_capacity(16));
    for _ in 0..c.cycles.len() {
        cpu.tick(bus);
    }
    let log = bus.log.take().unwrap();

    let mut err = Vec::new();
    let exp_cycles: Vec<(u16, u8, bool)> = c
        .cycles
        .iter()
        .map(|(a, v, k)| (*a, *v, k == "write"))
        .collect();
    if log != exp_cycles {
        err.push(format!("bus trace\n  got  {log:?}\n  want {exp_cycles:?}"));
    }
    let f = &c.fin;
    let got = (cpu.pc, cpu.s, cpu.a, cpu.x, cpu.y, cpu.p);
    let want = (f.pc, f.s, f.a, f.x, f.y, f.p);
    if got != want {
        err.push(format!(
            "regs (pc,s,a,x,y,p) got {got:02X?} want {want:02X?}"
        ));
    }
    if !cpu.at_instruction_boundary() && !cpu.is_jammed() {
        err.push("instruction did not complete within the expected cycles".into());
    }
    for &(addr, v) in &f.ram {
        if bus.mem[addr as usize] != v {
            err.push(format!(
                "ram[{addr:04X}] = {:02X}, want {v:02X}",
                bus.mem[addr as usize]
            ));
        }
    }
    // Clean up touched memory for the next case.
    for &(addr, _) in c.initial.ram.iter().chain(&f.ram) {
        bus.mem[addr as usize] = 0;
    }
    for (addr, _, _) in log {
        bus.mem[addr as usize] = 0;
    }
    if err.is_empty() {
        Ok(())
    } else {
        Err(err.join("\n"))
    }
}

#[test]
fn single_step_tests_6502() {
    let dir = data_dir();
    if !dir.exists() {
        eprintln!(
            "SKIPPED: {} missing – run `cargo xtask fetch`",
            dir.display()
        );
        return;
    }
    let limit: usize = std::env::var("BADLINE_SST_LIMIT")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(usize::MAX);
    let only: Option<Vec<u8>> = std::env::var("BADLINE_SST_OPS").ok().map(|v| {
        v.split(',')
            .filter_map(|s| u8::from_str_radix(s.trim(), 16).ok())
            .collect()
    });

    let mut bus = FlatRam::new();
    let mut failed_ops = Vec::new();
    let mut total = 0usize;
    let mut files = 0usize;
    for op in 0..=255u8 {
        if only.as_ref().is_some_and(|o| !o.contains(&op)) {
            continue;
        }
        let path = dir.join(format!("{op:02x}.json"));
        let Ok(text) = std::fs::read_to_string(&path) else {
            continue;
        };
        files += 1;
        let cases: Vec<Case> = serde_json::from_str(&text).expect("parse");
        let mut fails = 0;
        let mut first = None;
        for c in cases.iter().take(limit) {
            total += 1;
            if let Err(e) = run_case(&mut bus, c) {
                fails += 1;
                first.get_or_insert_with(|| format!("{}: {e}", c.name));
            }
        }
        if fails > 0 {
            eprintln!(
                "opcode {op:02X}: {fails} failures, first: {}",
                first.unwrap()
            );
            failed_ops.push(op);
        }
    }
    eprintln!(
        "SingleStepTests: {files} opcode files, {total} cases, {} opcodes failing",
        failed_ops.len()
    );
    assert!(failed_ops.is_empty(), "failing opcodes: {failed_ops:02X?}");
}
