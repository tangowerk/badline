//! Wolfgang Lorenz's C64 Emulator Test Suite 2.15 (`cargo xtask fetch` → testdata/lorenz).
//!
//! Every test PRG is run on a freshly booted C64 (clone of one boot). Tests report
//! through the VICE debug-cartridge convention: $00 written to $D7FF = pass, $FF = fail.
//! Needs ROMs and test data, skipped otherwise.
//!
//! `BADLINE_LORENZ=cia1ta,irq` runs a subset, `BADLINE_LORENZ_VERBOSE=1` prints all screens.

mod common;

use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use badline_core::c64::C64;
use badline_core::c64::cia::CiaModel;

/// Emulated cycles before a test counts as hung (~100 s PAL).
const TIMEOUT: u64 = 100_000_000;

/// Tests not expected to pass yet, with the reason. Passing ones are reported so the
/// list can shrink.
const KNOWN_FAIL: &[(&str, &str)] = &[];

/// Not tests: disk-swap prompts, the final message, the template.
const NOT_TESTS: &[&str] = &["finish", "nextdisk1", "nextdisk2", "nextdisk3", "template"];

/// Variants for the new CIA (6526A); run with `CiaModel::New`.
fn is_new_cia_variant(name: &str) -> bool {
    name.ends_with("new")
}

#[derive(Debug)]
enum Outcome {
    Pass(u64),
    Fail(Vec<String>),
    Timeout(Vec<String>),
}

fn run_one(booted: &C64, prg: &[u8], model: CiaModel) -> Outcome {
    let mut m = booted.clone();
    m.set_cia_model(model);
    m.load_prg(prg).unwrap();
    m.type_text_buffered("RUN\n", 1_000_000);
    let start = m.cpu.cycles;
    while m.cpu.cycles - start < TIMEOUT {
        m.run_cycles(10_000);
        match m.bus.exit_code {
            Some(0) => return Outcome::Pass(m.cpu.cycles - start),
            Some(_) => return Outcome::Fail(m.screen_text()),
            None => {}
        }
    }
    Outcome::Timeout(m.screen_text())
}

#[test]
fn lorenz_suite() {
    let Some(roms) = common::load_roms() else {
        return;
    };
    let dir = common::repo_dir().join("testdata/lorenz");
    let Ok(entries) = std::fs::read_dir(&dir) else {
        eprintln!("SKIPPED: {} missing (cargo xtask fetch)", dir.display());
        return;
    };
    let filter: Option<Vec<String>> = std::env::var("BADLINE_LORENZ")
        .ok()
        .map(|s| s.split(',').map(|x| x.trim().to_string()).collect());
    let verbose = std::env::var_os("BADLINE_LORENZ_VERBOSE").is_some();

    let mut names: Vec<String> = entries
        .filter_map(|e| {
            let name = e.ok()?.file_name().into_string().ok()?;
            Some(name.strip_suffix(".prg")?.to_string())
        })
        .filter(|n| !NOT_TESTS.contains(&n.as_str()))
        .filter(|n| filter.as_ref().is_none_or(|f| f.contains(n)))
        .collect();
    names.sort();

    let mut booted = C64::new(roms);
    assert!(booted.run_until_ready(5_000_000));

    let next = AtomicUsize::new(0);
    let results = Mutex::new(Vec::new());
    let workers = std::thread::available_parallelism().map_or(4, |n| n.get());
    std::thread::scope(|s| {
        for _ in 0..workers {
            s.spawn(|| {
                loop {
                    let i = next.fetch_add(1, Ordering::Relaxed);
                    let Some(name) = names.get(i) else { break };
                    let prg = std::fs::read(dir.join(format!("{name}.prg"))).unwrap();
                    let model = if is_new_cia_variant(name) {
                        CiaModel::New
                    } else {
                        CiaModel::Old
                    };
                    let outcome = run_one(&booted, &prg, model);
                    results.lock().unwrap().push((name.clone(), outcome));
                }
            });
        }
    });

    let mut results = results.into_inner().unwrap();
    results.sort_by(|a, b| a.0.cmp(&b.0));
    let mut unexpected = Vec::new();
    let mut fixed = Vec::new();
    let (mut pass, mut fail) = (0, 0);
    for (name, outcome) in &results {
        let known = KNOWN_FAIL.iter().find(|(n, _)| n == name);
        let screen = match outcome {
            Outcome::Pass(cycles) => {
                pass += 1;
                if known.is_some() {
                    fixed.push(name.clone());
                }
                if verbose {
                    eprintln!("PASS {name} ({cycles} cycles)");
                }
                continue;
            }
            Outcome::Fail(s) | Outcome::Timeout(s) => s,
        };
        fail += 1;
        let kind = if matches!(outcome, Outcome::Fail(_)) {
            "FAIL"
        } else {
            "TIMEOUT"
        };
        if let Some((_, why)) = known {
            eprintln!("{kind} {name} (known: {why})");
            if !verbose {
                continue;
            }
        } else {
            eprintln!("{kind} {name}");
            unexpected.push(name.clone());
        }
        let text: Vec<_> = screen.iter().filter(|l| !l.is_empty()).collect();
        for line in text.iter().rev().take(12).rev() {
            eprintln!("    | {line}");
        }
    }
    eprintln!("lorenz: {pass} passed, {fail} failed of {}", results.len());
    if !fixed.is_empty() {
        eprintln!("now passing, remove from KNOWN_FAIL: {fixed:?}");
    }
    assert!(unexpected.is_empty(), "unexpected failures: {unexpected:?}");
}
