//! Cartridge smoke tests: local CRT images in `testdata/carts/` (not committed; the
//! KC-approved list is in SPEC "Decisions (M8 …)") run from power-on and must reach
//! the frames recorded in `carts-ref.txt` (checked against x64sc by eye when
//! recorded). The synthetic bank-switching carts (`testdata/carts/synth/`, built by
//! `python3 xtask/probes/cartgen.py testdata/carts/synth`, results checked against
//! x64sc) must print every bank's marker.
//! Needs ROMs, else SKIPPED. `BADLINE_CARTS_UPDATE=1` prints fresh reference lines.

use std::path::PathBuf;

use badline_cli::{fastloaders, roms, testprogs::current_frame, util};
use badline_core::c64::C64;

const M: u64 = 1_000_000;

/// (image, shot cycles)
const CARTS: &[(&str, &[u64])] = &[
    ("sbb/SBB16K.crt", &[30 * M]),
    ("4kgames/4KGames.crt", &[30 * M]),
    ("galaga2021/Galaga2021_MD.crt", &[30 * M]),
    ("galaga2021/Galaga2021_Ocean.crt", &[30 * M]),
    ("petalpanic/petalpete_ef.crt", &[30 * M]),
    ("wilde/ONS-Wilde.crt", &[30 * M]),
    // `cartconv -t rr -i rr38ppal.bin -o rr38ppal.crt` (the release is a raw ROM).
    ("rr38p/rr38ppal.crt", &[30 * M]),
];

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

#[test]
fn cartridge_smoke_frames() {
    let refs = fastloaders::parse_refs(include_str!("carts-ref.txt"));
    let update = std::env::var_os("BADLINE_CARTS_UPDATE").is_some();
    let mut fails = Vec::new();
    for &(img, shots) in CARTS {
        let Some(mut m) = machine(&repo().join("testdata/carts").join(img)) else {
            continue;
        };
        for &at in shots {
            m.run_cycles(at - m.cpu.cycles);
            let h = fastloaders::hash(&current_frame(&m));
            if update {
                println!("{img}@{at} {h:016x}");
            }
            match refs.iter().find(|(n, c, _)| n == img && *c == at) {
                Some(&(_, _, want)) if want == h => {}
                Some(&(_, _, want)) => {
                    fails.push(format!("{img}@{at}: {h:016x}, want {want:016x}"))
                }
                None => fails.push(format!("{img}@{at}: no reference ({h:016x})")),
            }
        }
    }
    assert!(update || fails.is_empty(), "{fails:#?}");
}
