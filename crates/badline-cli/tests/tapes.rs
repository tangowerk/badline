//! Tape smoke tests: local TAP images in `testdata/tapes/` (not committed; the
//! KC-approved list is in SPEC "Tape smoke list (M8 S2 …)") are loaded with
//! `LOAD` + PLAY on an ideal datasette and must reach the frames recorded in
//! `tapes-ref.txt` (title screens, checked by eye when recorded).
//! The update mode also writes the frames to `target/tapes-ref/`.
//! Needs ROMs, else SKIPPED. `BADLINE_TAPES_UPDATE=1` prints fresh reference lines.

use std::path::PathBuf;

use badline_cli::{fastloaders, roms, screenshot, testprogs::current_frame};
use badline_core::c64::C64;
use badline_core::c64::datasette::TapeConfig;
use badline_core::media::tap::Tap;

const TAPES: &[&str] = &[
    "amazon-intro.tap",
    "amazon1.tap",
    "amazon2.tap",
    "amazon-se.tap",
    "amazon-tales.tap",
    "darkland2.tap",
    "esb.tap",
    "iceblox.tap",
    "sheepoid.tap",
    "subhunter.tap",
    "vicesquad.tap",
    "woollyjumper.tap",
];

fn repo() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// Load `name` and return (shot cycle, frame hash), or `None` when skipped.
fn run(name: &str) -> Option<Result<(u64, u64), String>> {
    let rom_dir = std::env::var_os("BADLINE_ROMS")
        .map(PathBuf::from)
        .unwrap_or_else(|| repo().join("roms"));
    let Ok(r) = roms::load(&rom_dir) else {
        eprintln!("SKIPPED: ROMs not found in {}", rom_dir.display());
        return None;
    };
    let path = repo().join("testdata/tapes").join(name);
    let Ok(data) = std::fs::read(&path) else {
        eprintln!("SKIPPED: {} not found", path.display());
        return None;
    };
    let tap = Tap::parse(&data).unwrap();
    let mut m = C64::new(r);
    m.set_tape_config(TapeConfig::ideal());
    if !m.run_until_ready(10_000_000) {
        return Some(Err(format!("{name}: no READY")));
    }
    m.insert_tape(Some(&tap));
    // Shot 90 s after the end of the tape (whole seconds of PAL cycles;
    // loaders stop the motor to unpack, so a load takes longer than the tape).
    let at = (tap.cycles() / tap.clock_hz() as u64 + 90) * 985_248;
    if let Err(e) = m.autoload_tape(at) {
        return Some(Err(format!("{name}: {e}")));
    }
    m.run_cycles(at.saturating_sub(m.cpu.cycles));
    if std::env::var_os("BADLINE_TAPES_UPDATE").is_some() {
        let out = repo().join("target/tapes-ref");
        std::fs::create_dir_all(&out).unwrap();
        let png = screenshot::png(
            &m.bus.vic.last_frame[..],
            screenshot::Crop::by_name("visible").unwrap(),
            1,
        )
        .unwrap();
        std::fs::write(out.join(name.replace(".tap", ".png")), png).unwrap();
    }
    Some(Ok((at, fastloaders::hash(&current_frame(&m)))))
}

#[test]
fn tape_smoke_frames() {
    let refs = fastloaders::parse_refs(include_str!("tapes-ref.txt"));
    let update = std::env::var_os("BADLINE_TAPES_UPDATE").is_some();
    let results: Vec<_> = std::thread::scope(|s| {
        let hs: Vec<_> = TAPES
            .iter()
            .map(|&n| s.spawn(move || (n, run(n))))
            .collect();
        hs.into_iter().map(|h| h.join().unwrap()).collect()
    });
    let mut fails = Vec::new();
    for (name, r) in results {
        let (at, h) = match r {
            None => continue,
            Some(Err(e)) => {
                fails.push(e);
                continue;
            }
            Some(Ok(v)) => v,
        };
        if update {
            println!("{name}@{at} {h:016x}");
        }
        match refs.iter().find(|(n, c, _)| n == name && *c == at) {
            Some(&(_, _, want)) if want == h => {}
            Some(&(_, _, want)) => fails.push(format!("{name}@{at}: {h:016x}, want {want:016x}")),
            None => fails.push(format!("{name}@{at}: no reference ({h:016x})")),
        }
    }
    assert!(update || fails.is_empty(), "{fails:#?}");
}
