//! `cargo xtask vice-suite`: run testprogs entries on x64sc (command line, debug
//! cartridge, cycle limit, exit screenshot) and tag the baseline entries x64sc fails
//! too as `vice-fails`.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use badline_cli::testprogs::{self as tp, Expect, Kind, Tag};

use crate::vice;

/// X display of the private Xvfb, if one could be started.
static DISPLAY: std::sync::OnceLock<&'static str> = std::sync::OnceLock::new();

/// x64sc verdict for one entry.
/// With `make_ref` the screenshot becomes the entry's stand-in reference instead
/// (entries without an upstream reference).
fn run_vice(root: &Path, e: &tp::Entry, shot: &Path, make_ref: bool) -> Result<bool, String> {
    let mut args = vice::base_args(e.cia_model() == badline_core::c64::cia::CiaModel::New);
    args.extend([
        "-debugcart".into(),
        "-limitcycles".into(),
        e.timeout.to_string(),
    ]);
    // Machine model: NTSC machines (clock, TOD, VIC) via -ntsc, the 8565 by VIC model.
    use badline_core::c64::vic::VicModel;
    match e.vic_model() {
        VicModel::Mos6567R8 => args.push("-ntsc".into()),
        VicModel::Mos6567R56A => args.push("-ntscold".into()),
        VicModel::Mos8562 => args.extend(["-ntsc".into(), "-VICIImodel".into(), "8562".into()]),
        // x64sc has no early 8565 (no grey dot) – the closest is the 8565.
        VicModel::Mos8565 | VicModel::Mos8565Early => {
            args.extend(["-VICIImodel".into(), "8565".into()])
        }
        VicModel::Mos6569 => {}
    }
    if e.dir.starts_with("SID/") {
        // `+sound` switches the SID engine off: SID tests need sound on (dummy device)
        // (dummy device, kept running in warp) and reSID with the requested model
        // (0 = 6581, 1 = 8580).
        args.retain(|a| a != "+sound");
        args.extend(
            [
                "-sound",
                "-sounddev",
                "dummy",
                "-soundwarpmode",
                "1",
                "-sidengine",
                "1",
                "-sidmodel",
            ]
            .map(String::from),
        );
        args.push(
            if e.options.iter().any(|o| o == "sid-new") {
                "1"
            } else {
                "0"
            }
            .into(),
        );
    }
    if e.needs_drive() {
        // 1541-II (VICE type 1542) with true drive emulation, like badline's runner.
        // Never ask about extending the image to 40 tracks (format writes past 35).
        args.extend(
            [
                "-drive8type",
                "1542",
                "-drive8truedrive",
                "-drive8extend",
                "0",
            ]
            .map(String::from),
        );
        if let Some(img) = e.disk_image() {
            // A private copy: some tests write to the disk (format).
            let src = root.join(&e.dir).join(img);
            let copy = shot.with_extension(Path::new(img).extension().unwrap_or_default());
            std::fs::copy(&src, &copy).map_err(|err| format!("{}: {err}", src.display()))?;
            args.extend(["-8".into(), copy.to_string_lossy().into_owned()]);
        }
    }
    if e.kind == Kind::Screenshot {
        let _ = std::fs::remove_file(shot);
        args.extend([
            "-exitscreenshot".into(),
            shot.to_string_lossy().into_owned(),
        ]);
    }
    if let Some(crt) = e.cart_image() {
        // A private copy: x64sc writes EasyFlash/flash images back on exit.
        let src = root.join(&e.dir).join(crt);
        let copy = shot.with_extension("crt");
        std::fs::copy(&src, &copy).map_err(|err| format!("{}: {err}", src.display()))?;
        args.extend(["-cartcrt".into(), copy.to_string_lossy().into_owned()]);
    }
    if !e.prg.is_empty() {
        args.extend([
            "-autostart".into(),
            e.prg_path(root).to_string_lossy().into_owned(),
        ]);
    }
    let mut cmd = Command::new("x64sc");
    if let Some(d) = DISPLAY.get() {
        // Private X server: no windows or dialogs on the desktop.
        cmd.env_remove("WAYLAND_DISPLAY")
            .env("DISPLAY", d)
            .env("GDK_BACKEND", "x11");
    }
    let status = cmd
        .args(&args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map_err(|e| format!("x64sc: {e}"))?;
    // Exit status: the $D7FF value, or 1 when the cycle limit was reached.
    let code = status.code().unwrap_or(-1);
    Ok(match e.kind {
        Kind::Screenshot if make_ref => {
            tp::load_reference(shot)?;
            std::fs::copy(shot, e.x64sc_reference_path(root)).map_err(|e| e.to_string())?;
            true
        }
        Kind::Screenshot => {
            let ours = tp::load_reference(shot)?;
            let reference = tp::load_reference(&e.reference_path(root))?;
            let equal = tp::compare(&ours, &reference).is_none();
            equal != (e.expect == Expect::Error)
        }
        _ => match e.expect {
            Expect::Pass => code == 0,
            Expect::Error => code != 0 && code != 1,
            Expect::Timeout => code == 1,
        },
    })
}

pub fn run(args: &[String]) -> Result<(), String> {
    let all = args.iter().any(|a| a == "--all");
    let make_refs = args.iter().any(|a| a == "--make-refs");
    let filter: Vec<&String> = args.iter().filter(|a| !a.starts_with("--")).collect();
    let repo = crate::root();
    let root = repo.join("testdata/testprogs");
    let baseline_path = repo.join("crates/badline-cli/tests/testprogs-baseline.txt");
    let mut baseline = tp::Baseline::load(&baseline_path)?;
    let entries: Vec<tp::Entry> = tp::load_list(&root)?
        .into_iter()
        .filter(|e| {
            if make_refs {
                e.no_reference && !e.x64sc_reference
            } else {
                e.unsupported().is_none() && (all || baseline.entries.contains_key(&e.id))
            }
        })
        .filter(|e| filter.is_empty() || filter.iter().any(|f| e.id.contains(f.as_str())))
        .collect();
    let mut xvfb = Command::new("Xvfb")
        .args([":96", "-screen", "0", "1024x768x24"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .ok();
    if xvfb.is_some() {
        std::thread::sleep(std::time::Duration::from_millis(500));
        let _ = DISPLAY.set(":96");
    } else {
        eprintln!("note: no Xvfb – x64sc windows will show on the desktop");
    }
    let result = run_entries(
        &entries,
        &root,
        &repo,
        &mut baseline,
        &baseline_path,
        make_refs,
    );
    if let Some(x) = &mut xvfb {
        let _ = x.kill();
        let _ = x.wait();
    }
    result
}

fn run_entries(
    entries: &[tp::Entry],
    root: &Path,
    repo: &Path,
    baseline: &mut tp::Baseline,
    baseline_path: &Path,
    make_refs: bool,
) -> Result<(), String> {
    let tmp = repo.join("target/vice-suite");
    std::fs::create_dir_all(&tmp).map_err(|e| e.to_string())?;
    let workers = std::thread::available_parallelism().map_or(4, |n| n.get());
    eprintln!(
        "running {} tests on x64sc ({workers} at a time)…",
        entries.len()
    );
    let next = AtomicUsize::new(0);
    let results: Mutex<Vec<(usize, Result<bool, String>)>> = Mutex::new(Vec::new());
    std::thread::scope(|s| {
        for w in 0..workers {
            let (next, results, entries, root, tmp) = (&next, &results, &entries, &root, &tmp);
            s.spawn(move || {
                let shot: PathBuf = tmp.join(format!("shot{w}.png"));
                loop {
                    let i = next.fetch_add(1, Ordering::Relaxed);
                    let Some(e) = entries.get(i) else { break };
                    let r = run_vice(root, e, &shot, make_refs);
                    let label = match &r {
                        Ok(true) => "pass".to_string(),
                        Ok(false) => "FAIL".to_string(),
                        Err(err) => format!("ERROR {err}"),
                    };
                    println!("x64sc {label:<5} {}", e.id);
                    results.lock().unwrap().push((i, r));
                }
            });
        }
    });
    let results = results.into_inner().unwrap();
    let (mut vice_fail, mut vice_pass) = (0, 0);
    for (i, r) in &results {
        let id = &entries[*i].id;
        let Some(entry) = baseline.entries.get_mut(id) else {
            if matches!(r, Ok(false)) {
                println!("note: x64sc fails {id}, badline passes it");
            }
            continue;
        };
        match r {
            Ok(false) => {
                vice_fail += 1;
                entry.0 = Tag::ViceFails;
            }
            Ok(true) => {
                vice_pass += 1;
                if entry.0 == Tag::ViceFails {
                    entry.0 = Tag::Fail;
                }
            }
            Err(_) => {}
        }
    }
    std::fs::write(baseline_path, baseline.render()).map_err(|e| e.to_string())?;
    println!(
        "baseline: {vice_fail} entries tagged vice-fails, {vice_pass} pass on x64sc ({})",
        baseline_path.display()
    );
    Ok(())
}
