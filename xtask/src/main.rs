//! Developer tasks. `cargo xtask fetch` downloads third-party test data into `testdata/`
//! (gitignored; never committed – see SPEC "third-party test data").

mod bench;
mod fastloaders;
mod filter;
mod oracle;
mod suite;
mod u64;
mod vice;
mod waves;

use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

use sha2::{Digest, Sha256};

/// SingleStepTests/65x02, pinned commit (raw URLs at a commit are immutable).
const SST_COMMIT: &str = "2f6980a2d95757486c7bee24355c360e40e2a224";
/// Klaus Dormann's 6502 functional test (GPL-3.0, used as external test data only).
const DORMANN_COMMIT: &str = "7954e2dbb49c469ea286070bf46cdd71aeb29e4b";
const DORMANN_SHA256: &str = "fa12bfc761e6f9057e4cc01a665a7b800ff01ae91f598af1e39a1201d01953fd";
/// VICE testprogs (incl. Lorenz 2.15) at a pinned SVN revision (`!svn/bc/<rev>` URLs
/// are immutable). Only the C64 test list's in-scope entries are fetched (incl. cartridge images).
const TESTPROGS_URL: &str = "https://svn.code.sf.net/p/vice-emu/code/!svn/bc/46460/testprogs";
/// Top-level testprogs directories the badline runner covers (SPEC "Decisions (M5)").
const TESTPROGS_SCOPE: &[&str] = &[
    "VICII/",
    "CPU/",
    "CIA/",
    "interrupts/",
    "general/",
    "C64/",
    "SID/",
    "drive/",
    "vdrive/",
    "testbench/selftest",
];
/// Files of the interactive `drive/` entries, scripted in
/// `badline-core/tests/drive_interactive.rs` (the test list names `write.d64`, the
/// image is `writer.d64`).
const INTERACTIVE_FILES: &[&str] = &[
    "drive/diskchange/pollwp.prg",
    "drive/diskchange/disk1.d64",
    "drive/diskchange/disk2.d64",
    "drive/pwm/pwm.prg",
    "drive/writeprotect/writer.prg",
    "drive/writeprotect/writer.d64",
    "drive/interrupts/watchdog.prg",
    // Tape recording (not in the test list; `badline-core/tests/tape.rs`).
    "tape/tap204060/tap204060.prg",
    "tape/tap204060/tap204060inv.prg",
    "tape/tap204060/tap204060once.prg",
    "tape/tap204060/tap204060invonce.prg",
    // Freeze (`badline-core/tests/freeze.rs`): real-HW dumps of rr-freeze.
    "C64/carts/rr-freeze/dumps/dump_rr_00_impetigo.prg",
    "C64/carts/rr-freeze/dumps/dump_rr_00_sample_cz.prg",
    "C64/carts/rr-freeze/dumps/dump_nr_00_cz.prg",
    "C64/carts/rr-freeze/dumps/dump_rr_02_impetigo.prg",
    "C64/carts/rr-freeze/dumps/dump_rr_02_sample_cz.prg",
    "C64/carts/rr-freeze/dumps/dump_nr_02_cz.prg",
    "C64/carts/rr-freeze/dumps/dump_rr_40_impetigo.prg",
    "C64/carts/rr-freeze/dumps/dump_rr_40_sample_cz.prg",
    "C64/carts/rr-freeze/dumps/dump_nr_40_cz.prg",
    "C64/carts/rr-freeze/dumps/dump_rr_42_impetigo.prg",
    "C64/carts/rr-freeze/dumps/dump_rr_42_sample_cz.prg",
    "C64/carts/rr-freeze/dumps/dump_nr_42_cz.prg",
    "C64/carts/rr-freeze/nr-freeze.crt",
];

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

/// `path` with `suffix` appended to the file name (`a.prg` → `a.prg.part`).
fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut s = path.as_os_str().to_owned();
    s.push(suffix);
    PathBuf::from(s)
}

/// Download (url, dest) pairs with parallel curl invocations; skips existing files.
fn download(jobs: &[(String, PathBuf)]) -> Result<(), String> {
    download_impl(jobs, false)
}

/// Like [`download`], but files the server doesn't have (HTTP 404) are skipped;
/// a `.missing` marker next to the destination avoids asking again.
fn download_optional(jobs: &[(String, PathBuf)]) -> Result<(), String> {
    download_impl(jobs, true)
}

fn download_impl(jobs: &[(String, PathBuf)], optional: bool) -> Result<(), String> {
    let todo: Vec<_> = jobs
        .iter()
        .filter(|(_, p)| !p.exists() && !with_suffix(p, ".missing").exists())
        .collect();
    if todo.is_empty() {
        return Ok(());
    }
    println!("downloading {} files…", todo.len());
    for chunk in todo.chunks(64) {
        let mut cmd = Command::new("curl");
        cmd.args(["-sSL", "--retry", "3", "-Z", "--parallel-max", "16"]);
        cmd.args(["-w", "%{http_code} %{filename_effective}\\n"]);
        for (url, dest) in chunk {
            std::fs::create_dir_all(dest.parent().unwrap()).map_err(|e| e.to_string())?;
            cmd.arg("-o").arg(with_suffix(dest, ".part")).arg(url);
        }
        let out = cmd.output().map_err(|e| format!("curl: {e}"))?;
        let report = String::from_utf8_lossy(&out.stdout);
        let codes: Vec<(&str, PathBuf)> = report
            .lines()
            .filter_map(|l| l.split_once(' '))
            .map(|(c, f)| (c, PathBuf::from(f)))
            .collect();
        for (_, dest) in chunk {
            let part = with_suffix(dest, ".part");
            let code = codes
                .iter()
                .find(|(_, f)| *f == part)
                .map_or("???", |c| c.0);
            match code {
                "200" => std::fs::rename(&part, dest).map_err(|e| e.to_string())?,
                "404" if optional => {
                    let _ = std::fs::remove_file(&part);
                    std::fs::write(with_suffix(dest, ".missing"), b"")
                        .map_err(|e| e.to_string())?;
                }
                _ => {
                    let _ = std::fs::remove_file(&part);
                    return Err(format!(
                        "download failed (HTTP {code}): {}: {}",
                        dest.display(),
                        String::from_utf8_lossy(&out.stderr)
                    ));
                }
            }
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

    fetch_testprogs(&td.join("testprogs"))?;
    Ok(())
}

/// Fetch `testbench/c64-testlist.in` and every in-scope test PRG it names (plus the
/// reference screenshot of screenshot tests) into `dir`, mirroring the repo layout.
fn fetch_testprogs(dir: &Path) -> Result<(), String> {
    let list = dir.join("testbench/c64-testlist.in");
    download(&[(
        format!("{TESTPROGS_URL}/testbench/c64-testlist.in"),
        list.clone(),
    )])?;
    let text = std::fs::read_to_string(&list).map_err(|e| e.to_string())?;
    let mut prgs = Vec::new();
    let mut refs = Vec::new();
    for line in text.lines().filter(|l| !l.starts_with('#')) {
        let f: Vec<&str> = line.split(',').map(str::trim).collect();
        let (Some(path), Some(name), Some(kind)) = (f.first(), f.get(1), f.get(2)) else {
            continue;
        };
        // `./selftest/` is relative to `testbench/`, everything else to `../`.
        let rel = if let Some(r) = path.strip_prefix("./") {
            format!("testbench/{r}")
        } else if let Some(r) = path.strip_prefix("../") {
            r.to_string()
        } else {
            continue;
        };
        let rel = rel.trim_end_matches('/');
        // Disk images (D64/G64/P64) and cartridges (CRT).
        const MOUNTS: [&str; 4] = ["mountd64:", "mountg64:", "mountp64:", "mountcrt:"];
        let images: Vec<&str> = f
            .iter()
            .filter_map(|o| MOUNTS.iter().find_map(|p| o.strip_prefix(p)))
            .collect();
        let other_mount = f
            .iter()
            .any(|o| o.starts_with("mount") && !MOUNTS.iter().any(|p| o.starts_with(p)));
        if !TESTPROGS_SCOPE.iter().any(|s| rel.starts_with(s))
            || other_mount
            || (name.is_empty() && images.is_empty())
        {
            continue;
        }
        let job = |p: String| (format!("{TESTPROGS_URL}/{p}"), dir.join(&p));
        for img in &images {
            prgs.push(job(format!("{rel}/{img}")));
        }
        // Entries without a program boot from their cartridge; the reference
        // screenshot is named after the image then.
        let shot = if name.is_empty() { images[0] } else { name };
        match *kind {
            "exitcode" if !name.is_empty() => prgs.push(job(format!("{rel}/{name}"))),
            "screenshot" => {
                if !name.is_empty() {
                    prgs.push(job(format!("{rel}/{name}")));
                }
                refs.push(job(format!("{rel}/references/{shot}.png")));
            }
            _ => {}
        }
    }
    for f in INTERACTIVE_FILES {
        prgs.push((format!("{TESTPROGS_URL}/{f}"), dir.join(f)));
    }
    prgs.sort();
    prgs.dedup();
    refs.sort();
    refs.dedup();
    let variants = chip_references(dir, &refs)?;
    if prgs.len() < 700 {
        return Err(format!(
            "testprogs: only {} PRGs in the test list",
            prgs.len()
        ));
    }
    download(&prgs)?;
    download_optional(&refs)?;
    download(&variants)?;
    let have = refs.iter().filter(|(_, p)| p.exists()).count();
    println!(
        "VICE testprogs: {} PRGs, {have}/{} reference screenshots ok, {} chip-specific",
        prgs.len(),
        refs.len(),
        variants.len()
    );
    Ok(())
}

/// Chip suffixes of model-specific references (`<prg>-8565.png` …) the VICE
/// testbench prefers over `<prg>.png`.
const CHIP_SUFFIXES: &[&str] = &[
    "6569",
    "8565",
    "8565early",
    "8565late",
    "6567",
    "8562",
    "8562early",
    "8562late",
    "ntsc",
    "ntscold",
];

/// Model-specific references next to the generic ones in `refs`: each `references/`
/// directory is listed once on the SVN server, the names are kept in
/// `references/.chip-refs` (so later fetches need no listing).
fn chip_references(
    dir: &Path,
    refs: &[(String, PathBuf)],
) -> Result<Vec<(String, PathBuf)>, String> {
    use std::collections::BTreeMap;
    // references dir (relative) → generic reference names without `.png`.
    let mut by_dir: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for (url, _) in refs {
        let rel = url
            .strip_prefix(TESTPROGS_URL)
            .unwrap()
            .trim_start_matches('/');
        if let Some((d, f)) = rel.rsplit_once('/') {
            let name = f.strip_suffix(".png").unwrap_or(f).to_string();
            by_dir.entry(d.to_string()).or_default().push(name);
        }
    }
    let mut out = Vec::new();
    for (d, names) in by_dir {
        let stamp = dir.join(&d).join(".chip-refs");
        let listed = match std::fs::read_to_string(&stamp) {
            Ok(t) => t,
            Err(_) => {
                let index = Command::new("curl")
                    .args(["-sSL", "--retry", "3", &format!("{TESTPROGS_URL}/{d}/")])
                    .output()
                    .map_err(|e| format!("curl: {e}"))?;
                if !index.status.success() {
                    return Err(format!("listing {d} failed"));
                }
                let html = String::from_utf8_lossy(&index.stdout);
                let mut found: Vec<String> = html
                    .split("href=\"")
                    .skip(1)
                    .filter_map(|h| h.split('"').next())
                    .filter(|f| {
                        names.iter().any(|n| {
                            CHIP_SUFFIXES
                                .iter()
                                .any(|sfx| *f == format!("{n}-{sfx}.png"))
                        })
                    })
                    .map(str::to_string)
                    .collect();
                found.sort();
                let text: String = found.iter().map(|f| format!("{f}\n")).collect();
                std::fs::create_dir_all(stamp.parent().unwrap()).map_err(|e| e.to_string())?;
                std::fs::write(&stamp, &text).map_err(|e| e.to_string())?;
                text
            }
        };
        for f in listed.lines().filter(|l| !l.is_empty()) {
            let p = format!("{d}/{f}");
            out.push((format!("{TESTPROGS_URL}/{p}"), dir.join(&p)));
        }
    }
    Ok(out)
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let result = match args.first().map(String::as_str) {
        Some("fetch") => fetch(),
        Some("vice-suite") => suite::run(&args[1..]),
        Some("fastloaders-vice") => fastloaders::run(&args[1..]),
        Some("bench-vs-x64sc") => bench::run(&args[1..]),
        Some("u64-sid") => u64::sid(&args[1..]),
        Some("u64-oracle") => u64::parse_args(&args[1..]).and_then(|o| u64::run(&o)),
        Some("u64-waves") => waves::run(&args[1..]),
        Some("u64-filter") => filter::run(&args[1..]),
        Some("oracle") => oracle::parse_args(&args[1..]).and_then(|o| oracle::run(&o)),
        _ => Err(format!(
            "usage: cargo xtask fetch | vice-suite [--all] [filter…] | fastloaders-vice [filter…] | bench-vs-x64sc [cycles] | {} | {} | {} | {} | {}",
            oracle::usage(),
            filter::usage(),
            waves::usage(),
            u64::usage(),
            u64::sid_usage()
        )),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::FAILURE
        }
    }
}
