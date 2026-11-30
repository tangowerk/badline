//! VICE testprogs (incl. Lorenz 2.15) against the checked-in baseline of expected
//! failures (`testprogs-baseline.txt`). Fails only on regressions; tests that pass
//! although listed are reported so the baseline can shrink
//! (`badline testprogs --update-baseline`).
//!
//! Needs ROMs (`$BADLINE_ROMS` or `<repo>/roms`) and `cargo xtask fetch`, else SKIPPED.
//! By default only tests outside the baseline run (the only ones that can regress);
//! `BADLINE_TESTPROGS_ALL=1` also runs the baseline ones to find newly passing tests.
//! `BADLINE_TESTPROGS=cia1ta,VICII/border` runs only ids containing one of the
//! substrings; `BADLINE_TESTPROGS_VERBOSE=1` prints the screen of failing tests.

use std::path::PathBuf;

use badline_cli::{roms, testprogs as tp};

fn repo_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

#[test]
fn testprogs_suite() {
    let repo = repo_dir();
    let rom_dir = std::env::var_os("BADLINE_ROMS")
        .map(PathBuf::from)
        .unwrap_or_else(|| repo.join("roms"));
    let Ok(roms) = roms::load(&rom_dir) else {
        eprintln!("SKIPPED: C64 ROMs not found in {}", rom_dir.display());
        return;
    };
    let root = repo.join("testdata/testprogs");
    let Ok(entries) = tp::load_list(&root) else {
        eprintln!("SKIPPED: {} missing (cargo xtask fetch)", root.display());
        return;
    };
    let baseline = tp::Baseline::load(
        &PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/testprogs-baseline.txt"),
    )
    .unwrap();
    let filter: Option<Vec<String>> = std::env::var("BADLINE_TESTPROGS")
        .ok()
        .map(|s| s.split(',').map(|x| x.trim().to_string()).collect());
    let verbose = std::env::var_os("BADLINE_TESTPROGS_VERBOSE").is_some();
    let all = std::env::var_os("BADLINE_TESTPROGS_ALL").is_some() || filter.is_some();
    let entries: Vec<tp::Entry> = entries
        .into_iter()
        .filter(|e| e.unsupported().is_none())
        .filter(|e| all || !baseline.entries.contains_key(&e.id))
        .filter(|e| {
            filter
                .as_ref()
                .is_none_or(|f| f.iter().any(|s| e.id.contains(s.as_str())))
        })
        .collect();

    let dos = roms::load_dos(&rom_dir, roms::DriveModel::Ii).ok();
    let booted = tp::boot(roms, dos).unwrap();
    let workers = std::thread::available_parallelism().map_or(4, |n| n.get());
    let runs = tp::run_all(&booted, &root, &entries, workers, |_, _| {});

    let mut regressions = Vec::new();
    let mut fixed = Vec::new();
    let mut pass = 0;
    for (e, run) in entries.iter().zip(&runs) {
        let known = baseline.entries.contains_key(&e.id);
        if run.outcome.passed() {
            pass += 1;
            if known {
                fixed.push(e.id.clone());
            }
            continue;
        }
        if known && !verbose {
            continue;
        }
        eprintln!("{} {} {}", run.outcome.label(), e.id, tp::describe(run));
        if !known {
            regressions.push(e.id.clone());
        }
        if verbose {
            for line in run.screen.iter().filter(|l| !l.trim().is_empty()) {
                eprintln!("    | {line}");
            }
        }
    }
    eprintln!(
        "testprogs: {pass}/{} passed, {} in baseline",
        runs.len(),
        baseline.entries.len()
    );
    if !fixed.is_empty() {
        eprintln!("now passing, remove from the baseline: {fixed:?}");
    }
    assert!(regressions.is_empty(), "regressions: {regressions:?}");
}
