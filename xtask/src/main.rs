//! Developer tasks. `cargo xtask fetch` downloads third-party test data into `testdata/`
//! (gitignored; never committed – see SPEC "third-party test data").

use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

use sha2::{Digest, Sha256};

/// SingleStepTests/65x02, pinned commit (raw URLs at a commit are immutable).
const SST_COMMIT: &str = "2f6980a2d95757486c7bee24355c360e40e2a224";
/// Klaus Dormann's 6502 functional test (GPL-3.0, used as external test data only).
const DORMANN_COMMIT: &str = "7954e2dbb49c469ea286070bf46cdd71aeb29e4b";
const DORMANN_SHA256: &str = "fa12bfc761e6f9057e4cc01a665a7b800ff01ae91f598af1e39a1201d01953fd";
/// Wolfgang Lorenz's C64 Emulator Test Suite 2.15 (public domain) from the VICE
/// testprogs repository, pinned SVN revision (`!svn/bc/<rev>` URLs are immutable).
const LORENZ_URL: &str =
    "https://svn.code.sf.net/p/vice-emu/code/!svn/bc/46460/testprogs/general/Lorenz-2.15/src";

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .to_path_buf()
}

fn sha256(path: &Path) -> String {
    let data = std::fs::read(path).unwrap_or_default();
    Sha256::digest(&data)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// Download (url, dest) pairs with one parallel curl invocation; skips existing files.
fn download(jobs: &[(String, PathBuf)]) -> Result<(), String> {
    let todo: Vec<_> = jobs.iter().filter(|(_, p)| !p.exists()).collect();
    if todo.is_empty() {
        return Ok(());
    }
    println!("downloading {} files…", todo.len());
    for chunk in todo.chunks(64) {
        let mut cmd = Command::new("curl");
        cmd.args(["-sSfL", "--retry", "3", "-Z", "--parallel-max", "16"]);
        for (url, dest) in chunk {
            std::fs::create_dir_all(dest.parent().unwrap()).map_err(|e| e.to_string())?;
            let tmp = dest.with_extension("part");
            cmd.arg("-o").arg(&tmp).arg(url);
        }
        let status = cmd.status().map_err(|e| format!("curl: {e}"))?;
        if !status.success() {
            return Err(format!("curl failed: {status}"));
        }
        for (_, dest) in chunk {
            std::fs::rename(dest.with_extension("part"), dest).map_err(|e| e.to_string())?;
        }
    }
    Ok(())
}

fn fetch() -> Result<(), String> {
    let td = root().join("testdata");

    let sst: Vec<_> = (0..=255u8)
        .map(|op| {
            (
                format!(
                    "https://raw.githubusercontent.com/SingleStepTests/65x02/{SST_COMMIT}/6502/v1/{op:02x}.json"
                ),
                td.join(format!("65x02/6502/v1/{op:02x}.json")),
            )
        })
        .collect();
    download(&sst)?;
    println!("SingleStepTests 6502: ok");

    let bin = td.join("dormann/6502_functional_test.bin");
    download(&[(
        format!(
            "https://raw.githubusercontent.com/Klaus2m5/6502_65C02_functional_tests/{DORMANN_COMMIT}/bin_files/6502_functional_test.bin"
        ),
        bin.clone(),
    )])?;
    let got = sha256(&bin);
    if got != DORMANN_SHA256 {
        let _ = std::fs::remove_file(&bin);
        return Err(format!("dormann checksum mismatch: {got}"));
    }
    println!("Dormann functional test: ok");

    // Lorenz suite: C64 PRGs only (skip the Plus/4, DTV and C128 variants).
    let dir = td.join("lorenz");
    let index = dir.join("index.html");
    download(&[(format!("{LORENZ_URL}/"), index.clone())])?;
    let html = std::fs::read_to_string(&index).map_err(|e| e.to_string())?;
    let prgs: Vec<_> = html
        .split("href=\"")
        .skip(1)
        .filter_map(|s| s.split('"').next())
        .filter(|n| n.ends_with(".prg") && !n.contains("-plus4") && !n.contains("-dtv"))
        .filter(|n| *n != "cpuport128.prg")
        .map(|n| (format!("{LORENZ_URL}/{n}"), dir.join(n)))
        .collect();
    if prgs.len() < 250 {
        return Err(format!("lorenz: only {} PRGs in index", prgs.len()));
    }
    download(&prgs)?;
    println!("Lorenz suite: {} PRGs ok", prgs.len());
    Ok(())
}

fn main() -> ExitCode {
    let task = std::env::args().nth(1);
    let result = match task.as_deref() {
        Some("fetch") => fetch(),
        _ => Err("usage: cargo xtask fetch".into()),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::FAILURE
        }
    }
}
