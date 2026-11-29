//! `cargo xtask bench-vs-x64sc`: badline's heavy bench scenario against x64sc running
//! the same PRG (warp, sound on with a dummy device, private Xvfb if available).
//! x64sc's start-up (autostart, KERNAL boot) is cancelled out by timing two cycle
//! limits and taking the difference. Floor: badline ≥ 1.2× x64sc (SPEC).

use std::process::{Command, Stdio};
use std::time::Instant;

const PAL_HZ: f64 = 985_248.0;

fn x64sc_seconds(prg: &str, cycles: u64, display: Option<&str>) -> Result<f64, String> {
    let mut cmd = Command::new("x64sc");
    cmd.args([
        "-default",
        "-warp",
        "-sound",
        "-sounddev",
        "dummy",
        "-soundwarpmode",
        "1",
    ]);
    cmd.args(["-limitcycles", &cycles.to_string(), "-autostart", prg]);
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

pub fn run(args: &[String]) -> Result<(), String> {
    let cycles: u64 = match args.first() {
        Some(n) => n.parse().map_err(|e| format!("cycles: {e}"))?,
        None => 100_000_000,
    };
    let root = crate::root();
    let status = Command::new("cargo")
        .args(["build", "--release", "-p", "badline-cli"])
        .current_dir(&root)
        .status()
        .map_err(|e| e.to_string())?;
    if !status.success() {
        return Err("cargo build failed".into());
    }
    let out = Command::new(root.join("target/release/badline"))
        .args(["bench", "--heavy", "--cycles", &cycles.to_string()])
        .current_dir(&root)
        .output()
        .map_err(|e| e.to_string())?;
    let text = String::from_utf8_lossy(&out.stdout);
    print!("badline: {text}");
    // "... = 11.6x PAL realtime ..." → the token before "PAL".
    let words: Vec<&str> = text.split_whitespace().collect();
    let ours: f64 = words
        .windows(2)
        .find(|w| w[1] == "PAL")
        .and_then(|w| w[0].trim_end_matches('x').parse().ok())
        .ok_or("could not parse badline bench output")?;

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
    let prg = root.join("crates/badline-cli/bench/heavy.prg");
    let prg = prg.to_string_lossy();
    let base = 20_000_000;
    let result = (|| {
        let t0 = x64sc_seconds(&prg, base, display)?;
        let t1 = x64sc_seconds(&prg, base + cycles, display)?;
        Ok::<f64, String>(cycles as f64 / (t1 - t0) / PAL_HZ)
    })();
    if let Some(x) = &mut xvfb {
        let _ = x.kill();
        let _ = x.wait();
    }
    let theirs = result?;
    println!("x64sc:   {theirs:.1}x PAL realtime (heavy PRG, sound on, startup subtracted)");
    let ratio = ours / theirs;
    println!(
        "ratio:   {ratio:.2}x x64sc (floor 1.2x) – {}",
        if ratio >= 1.2 { "ok" } else { "BELOW FLOOR" }
    );
    Ok(())
}
