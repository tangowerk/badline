//! Synthetic bank-switching carts (`testdata/carts/synth/`, built by
//! `python3 xtask/probes/cartgen.py testdata/carts/synth`, results checked against
//! x64sc) must print every bank's marker. The real cartridge images' frames are a
//! frame-hash spec (`tests/hashtests/carts.txt`, run by `tests/hashtests.rs`).
//! Needs ROMs, else SKIPPED.

use std::path::PathBuf;

use badline_cli::{roms, util};
use badline_core::c64::C64;

const M: u64 = 1_000_000;

/// (image, banks): row 0 shows the $9000 byte of each bank (A, B, …), row 1 $9001.
const SYNTH: &[(&str, usize)] = &[
    ("synth/synth-gs.crt", 8),
    ("synth/synth-ocean.crt", 8),
    ("synth/synth-dinamic.crt", 8),
    ("synth/synth-funplay.crt", 8),
    ("synth/synth-supergames.crt", 4),
];

fn repo() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn machine(path: &std::path::Path) -> Option<C64> {
    let rom_dir = std::env::var_os("BADLINE_ROMS")
        .map(PathBuf::from)
        .unwrap_or_else(|| repo().join("roms"));
    let Ok(r) = roms::load(&rom_dir) else {
        eprintln!("SKIPPED: ROMs not found in {}", rom_dir.display());
        return None;
    };
    if !path.exists() {
        eprintln!("SKIPPED: {} not found", path.display());
        return None;
    }
    let mut m = C64::new(r);
    m.bus
        .set_cartridge(Some(util::load_cartridge(path).unwrap()));
    Some(m)
}

#[test]
fn synthetic_bank_switching_carts() {
    for &(img, banks) in SYNTH {
        let Some(mut m) = machine(&repo().join("testdata/carts").join(img)) else {
            continue;
        };
        m.run_cycles(3 * M);
        let screen = m.screen_text();
        let letters: String = (0..banks).map(|b| (b'A' + b as u8) as char).collect();
        let digits: String = (0..banks).map(|b| (b'0' + b as u8) as char).collect();
        assert_eq!(screen[0].trim_end(), letters, "{img}");
        assert_eq!(screen[1].trim_end(), digits, "{img}");
    }
}
