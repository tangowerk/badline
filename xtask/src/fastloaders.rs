//! `cargo xtask fastloaders-vice [filter…]`: the fast-loader smoke test shots on
//! x64sc (true drive 1541-II, binary monitor) next to badline's, for the one-time
//! visual check behind `tests/fastloaders-ref.txt`. Writes
//! `target/fastloaders/<shot>.pair.png` (badline | x64sc | difference).
//!
//! Run `badline fastloaders` first (it writes the badline shots). x64sc's autostart
//! types LOAD at a different cycle than badline, so frames are compared by eye
//! (same demo part, no crash), not by hash.

use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};

use badline_cli::fastloaders::{self as fl, Demo};
use badline_cli::testprogs as tp;

use crate::vice::{self, Monitor, RESP_STOPPED};

/// Key presses badline types through the matrix, done on x64sc by jumping from the
/// demo's key-wait loop to the handler of that key: (loop PC, handler PC).
fn key_jump(demo: &Demo) -> Option<(u16, u16)> {
    match demo.name {
        // Matrix poll at $06EA..$06FA; '1' (6581) continues at $06FD.
        "1m-lightyears" => Some((0x06FA, 0x06FD)),
        _ => None,
    }
}

fn shoot(root: &Path, demo: &Demo, cycle: u64, out: &Path, port: u16) -> Result<(), String> {
    let _ = std::fs::remove_file(out);
    let mut args = vice::base_args(false);
    args.extend(
        [
            "-drive8type",
            "1542",
            "-drive8truedrive",
            "-limitcycles",
            &cycle.to_string(),
            "-exitscreenshot",
            &out.to_string_lossy(),
        ]
        .map(String::from),
    );
    let mut m = Monitor::launch_args(port, args, Some(":94"))?;
    let jump = key_jump(demo);
    if let Some((at, _)) = jump {
        m.checkpoint_once(at)?;
    }
    m.autostart(&root.join(demo.image))?;
    m.resume()?;
    if let Some((_, to)) = jump {
        // The checkpoint stops x64sc once the prompt waits (if before the cycle limit).
        if m.wait_for(RESP_STOPPED).is_ok() {
            m.set_register("PC", to)?;
            m.resume()?;
        }
    }
    m.wait_exit()
}

pub fn run(args: &[String]) -> Result<(), String> {
    let repo = crate::root();
    let root = repo.join("testdata/fastloaders");
    let dir = repo.join("target/fastloaders");
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let jobs: Vec<(&Demo, u64)> = fl::DEMOS
        .iter()
        .filter(|d| args.is_empty() || args.iter().any(|f| d.name.contains(f.as_str())))
        .flat_map(|d| d.shots.iter().map(move |&c| (d, c)))
        .collect();
    let mut xvfb = std::process::Command::new("Xvfb")
        .args([":94", "-screen", "0", "1024x768x24"])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map_err(|e| format!("Xvfb: {e}"))?;
    std::thread::sleep(std::time::Duration::from_millis(500));
    let next = AtomicUsize::new(0);
    let workers = std::thread::available_parallelism()
        .map_or(4, |n| n.get())
        .min(8);
    std::thread::scope(|s| {
        for w in 0..workers {
            let (next, jobs, root, dir) = (&next, &jobs, &root, &dir);
            s.spawn(move || {
                while let Some(&(d, c)) = jobs.get(next.fetch_add(1, Ordering::Relaxed)) {
                    let name = fl::shot_name(d, c);
                    let vice_png = dir.join(format!("{name}.x64sc.png"));
                    let r = shoot(root, d, c, &vice_png, 6510 + w as u16).and_then(|_| {
                        let ours = tp::load_reference(&dir.join(format!("{name}.png")))?;
                        let theirs = tp::load_reference(&vice_png)?;
                        let diff = ours.iter().zip(&theirs).filter(|(a, b)| a != b).count();
                        std::fs::write(
                            dir.join(format!("{name}.pair.png")),
                            tp::diff_png(&ours, &theirs)?,
                        )
                        .map_err(|e| e.to_string())?;
                        Ok(diff)
                    });
                    match r {
                        Ok(n) => println!("{name:<28} {n:>6} px differ"),
                        Err(e) => println!("{name:<28} ERROR {e}"),
                    }
                }
            });
        }
    });
    let _ = xvfb.kill();
    let _ = xvfb.wait();
    Ok(())
}
