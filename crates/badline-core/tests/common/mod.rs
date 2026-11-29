//! Shared helpers for integration tests that need the stock ROMs or test data.

use std::path::PathBuf;

use badline_core::c64::Roms;

pub fn repo_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// Load the stock ROMs from `$BADLINE_ROMS` or `<repo>/roms`; `None` (and a SKIPPED
/// note) if they are missing.
pub fn load_roms() -> Option<Roms> {
    let dir = std::env::var_os("BADLINE_ROMS")
        .map(PathBuf::from)
        .unwrap_or_else(|| repo_dir().join("roms"));
    let read = |names: &[&str]| names.iter().find_map(|n| std::fs::read(dir.join(n)).ok());
    let basic = read(&["basic.901226-01.bin", "basic-901226-01.bin"]);
    let kernal = read(&["kernal.901227-03.bin", "kernal-901227-03.bin"]);
    let chargen = read(&["characters.901225-01.bin", "chargen-901225-01.bin"]);
    match (basic, kernal, chargen) {
        (Some(b), Some(k), Some(c)) => Some(Roms::new(&b, &k, &c).unwrap()),
        _ => {
            eprintln!("SKIPPED: C64 ROMs not found in {}", dir.display());
            None
        }
    }
}
