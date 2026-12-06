//! Frame-hash smoke tests (#90): every spec in `tests/hashtests/` (NTSC demos, fast
//! loaders, cartridges, tapes, protected NIB dumps – all local, KC-approved, never
//! committed). Cases whose file is missing are skipped, as is everything without ROMs.
//! New references: `badline hashtest [spec] --update` (frames in `target/hashtest/`).

use std::path::PathBuf;

use badline_cli::{hashtest as ht, roms};

#[test]
fn frame_hash_specs() {
    let here = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let rom_dir = std::env::var_os("BADLINE_ROMS")
        .map(PathBuf::from)
        .unwrap_or_else(|| here.join("../../roms"));
    let Ok(c64) = roms::load(&rom_dir) else {
        eprintln!("SKIPPED: ROMs not found in {}", rom_dir.display());
        return;
    };
    let dos = roms::load_dos(&rom_dir, roms::DriveModel::Ii).ok();
    let mut specs: Vec<PathBuf> = std::fs::read_dir(here.join("tests/hashtests"))
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|e| e == "txt"))
        .collect();
    specs.sort();
    let workers = std::thread::available_parallelism().map_or(4, |n| n.get());
    let mut fails = Vec::new();
    for spec in specs {
        let cases = ht::load(&spec).unwrap();
        for (c, r) in cases
            .iter()
            .zip(ht::run_all(&cases, &c64, dos.as_ref(), workers))
        {
            match r {
                Err(e) if e.starts_with("missing") => eprintln!("SKIPPED: {e}"),
                Err(e) => fails.push(format!("{}: {e}", c.name)),
                Ok(shots) => {
                    for s in shots.iter().filter(|s| !s.ok()) {
                        fails.push(format!(
                            "{}@{}: {:016x}, expected {:016x?}",
                            c.name, s.cycle, s.hash, s.want
                        ));
                    }
                }
            }
        }
    }
    assert!(fails.is_empty(), "frames differ:\n{}", fails.join("\n"));
}
