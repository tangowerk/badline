//! `cargo xtask bench-vs-x64sc`: badline's bench scenarios against x64sc running the
//! same programs (warp, sound on with a dummy device, private Xvfb if available).
//! x64sc's start-up (autostart, KERNAL boot) is cancelled out by timing two cycle
//! limits and taking the difference. Floor: badline ≥ 1.2× x64sc (SPEC), measured
//! against x64sc's default drive idle method; idle method 0 ("no traps", every drive
//! cycle emulated) is printed for reference.
//!
//! Scenarios:
//! - `heavy`: heavy PRG, no true drive on either side.
//! - `heavy+drive`: heavy PRG with an idle true-drive 1541-II (no disk).
//! - `load`: Hessian (Covert Bitops loader, `testdata/fastloaders/cadaver/hessian.d64`,
//!   local only) autoloaded on a true drive, cycles 10M..30M after power-on – the drive
//!   streams the whole window on both emulators (checked by screenshots).

use std::process::{Command, Stdio};
use std::time::Instant;

const PAL_HZ: f64 = 985_248.0;

const X64SC_BASE: &[&str] = &[
    "-default",
    "-warp",
    "-sound",
    "-sounddev",
    "dummy",
    "-soundwarpmode",
    "1",
];

fn x64sc_seconds(args: &[&str], cycles: u64, display: Option<&str>) -> Result<f64, String> {
    let mut cmd = Command::new("x64sc");
    cmd.args(X64SC_BASE)
        .arg("-limitcycles")
        .arg(cycles.to_string());
    cmd.args(args);
    if let Some(d) = display {
        cmd.env_remove("WAYLAND_DISPLAY")
            .env("DISPLAY", d)
            .env("GDK_BACKEND", "x11");
    }
    let t = Instant::now();
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map_err(|e| format!("x64sc: {e}"))?;
    Ok(t.elapsed().as_secs_f64())
}

/// x64sc speed (× PAL) over cycles `base..base + cycles` (median of 3 differences).
fn x64sc_speed(
    args: &[&str],
    base: u64,
    cycles: u64,
    display: Option<&str>,
    fresh: &dyn Fn() -> Result<(), String>,
) -> Result<f64, String> {
    let mut v = Vec::new();
    for _ in 0..3 {
        fresh()?;
        let t0 = x64sc_seconds(args, base, display)?;
        fresh()?;
        let t1 = x64sc_seconds(args, base + cycles, display)?;
        v.push(cycles as f64 / (t1 - t0) / PAL_HZ);
    }
    v.sort_by(f64::total_cmp);
    Ok(v[1])
}

/// badline speed (× PAL) of `bench <args>` (median of 3 runs).
fn badline_speed(root: &std::path::Path, args: &[&str]) -> Result<f64, String> {
    let mut v = Vec::new();
    for _ in 0..3 {
        let out = Command::new(root.join("target/dist/badline"))
            .arg("bench")
            .args(args)
            .current_dir(root)
            .output()
            .map_err(|e| e.to_string())?;
        if !out.status.success() {
            return Err(format!(
                "badline bench {args:?}: {}",
                String::from_utf8_lossy(&out.stderr)
            ));
        }
        let text = String::from_utf8_lossy(&out.stdout);
        // "... = 11.6x PAL realtime ..." → the token before "PAL".
        let words: Vec<&str> = text.split_whitespace().collect();
        let x: f64 = words
            .windows(2)
            .find(|w| w[1] == "PAL")
            .and_then(|w| w[0].trim_end_matches('x').parse().ok())
            .ok_or("could not parse badline bench output")?;
        v.push(x);
    }
    v.sort_by(f64::total_cmp);
    Ok(v[1])
}

struct Scenario {
    name: &'static str,
    badline: Vec<String>,
    /// x64sc arguments with the default drive idle method; `None` = no idle variant.
    x64sc: Vec<String>,
    idle0: bool,
    base: u64,
    cycles: u64,
    /// Disk image copied fresh before each x64sc run (its autostart may write).
    image: Option<std::path::PathBuf>,
}

pub fn run(args: &[String]) -> Result<(), String> {
    let cycles: u64 = match args.first() {
        Some(n) => n.parse().map_err(|e| format!("cycles: {e}"))?,
        None => 100_000_000,
    };
    let root = crate::root();
    let status = Command::new("cargo")
        .args(["build", "--profile", "dist", "-p", "badline-cli"])
        .current_dir(&root)
        .status()
        .map_err(|e| e.to_string())?;
    if !status.success() {
        return Err("cargo build failed".into());
    }
    let prg = root.join("crates/badline-cli/bench/heavy.prg");
    let prg = prg.to_string_lossy().to_string();
    let c = cycles.to_string();
    let tde = ["-drive8type", "1542", "-drive8truedrive"].map(String::from);
    let mut scenarios = vec![
        Scenario {
            name: "heavy",
            badline: ["--heavy", "--cycles", &c].map(String::from).to_vec(),
            x64sc: ["+drive8truedrive", "-autostart", &prg]
                .map(String::from)
                .to_vec(),
            idle0: false,
            base: 20_000_000,
            cycles,
            image: None,
        },
        // #141: the perf floor holds for NTSC too (x64sc in NTSC mode).
        Scenario {
            name: "heavy NTSC",
            badline: ["--heavy", "--machine", "ntsc", "--cycles", &c]
                .map(String::from)
                .to_vec(),
            x64sc: ["-ntsc", "+drive8truedrive", "-autostart", &prg]
                .map(String::from)
                .to_vec(),
            idle0: false,
            base: 20_000_000,
            cycles,
            image: None,
        },
        Scenario {
            name: "heavy + idle 1541",
            badline: ["--heavy", "--drive", "--cycles", &c]
                .map(String::from)
                .to_vec(),
            x64sc: [&tde[..], &["-autostart".into(), prg.clone()]].concat(),
            idle0: true,
            base: 20_000_000,
            cycles,
            image: None,
        },
    ];
    let hessian = root.join("testdata/fastloaders/cadaver/hessian.d64");
    if hessian.exists() {
        let copy = std::env::temp_dir().join("badline-bench-hessian.d64");
        let h = hessian.to_string_lossy().to_string();
        scenarios.push(Scenario {
            name: "load (Hessian, 10M..30M)",
            badline: ["--disk", &h, "--from", "10000000", "--cycles", "20000000"]
                .map(String::from)
                .to_vec(),
            x64sc: [
                &tde[..],
                &[
                    "+autostart-handle-tde",
                    "+autostart-delay-random",
                    "+basicload",
                    "-autostart",
                ]
                .map(String::from),
                &[copy.to_string_lossy().to_string()],
            ]
            .concat(),
            idle0: true,
            base: 10_000_000,
            cycles: 20_000_000,
            image: Some(copy),
        });
    } else {
        println!("(no {} – load scenario skipped)", hessian.display());
    }

    // Private X server so x64sc's window stays off the desktop.
    let mut xvfb = Command::new("Xvfb")
        .args([":97", "-screen", "0", "1024x768x24"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .ok();
    if xvfb.is_some() {
        std::thread::sleep(std::time::Duration::from_millis(500));
    }
    let display = xvfb.as_ref().map(|_| ":97");
    let result = (|| {
        let mut below = false;
        for s in &scenarios {
            let ba: Vec<&str> = s.badline.iter().map(String::as_str).collect();
            let ours = badline_speed(&root, &ba)?;
            let fresh = || match &s.image {
                Some(copy) => std::fs::copy(&hessian, copy)
                    .map(|_| ())
                    .map_err(|e| e.to_string()),
                None => Ok(()),
            };
            let xa: Vec<&str> = s.x64sc.iter().map(String::as_str).collect();
            let theirs = x64sc_speed(&xa, s.base, s.cycles, display, &fresh)?;
            let ratio = ours / theirs;
            below |= ratio < 1.2;
            print!(
                "{:<26} badline {ours:5.1}x  x64sc {theirs:5.1}x  ratio {ratio:.2}{}",
                s.name,
                if ratio >= 1.2 { "" } else { " BELOW FLOOR" }
            );
            if s.idle0 {
                let xa0: Vec<&str> = xa.iter().copied().chain(["-drive8idle", "0"]).collect();
                let t0 = x64sc_speed(&xa0, s.base, s.cycles, display, &fresh)?;
                print!("  (x64sc idle 0: {t0:.1}x, ratio {:.2})", ours / t0);
            }
            println!();
        }
        Ok::<bool, String>(below)
    })();
    if let Some(x) = &mut xvfb {
        let _ = x.kill();
        let _ = x.wait();
    }
    let below = result?;
    println!(
        "floor 1.2x vs x64sc default idle method: {}",
        if below { "BELOW FLOOR" } else { "ok" }
    );
    Ok(())
}
