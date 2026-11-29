//! Boot the stock KERNAL/BASIC to READY and run a line of BASIC.
//! Needs the original ROMs in `$BADLINE_ROMS` or `<repo>/roms` (see `badline roms fetch`);
//! skipped otherwise.

use std::path::PathBuf;

use badline_core::c64::{C64, Roms};

fn load_roms() -> Option<Roms> {
    let dir = std::env::var_os("BADLINE_ROMS")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../roms"));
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

#[test]
fn boots_to_ready_and_runs_basic() {
    let Some(roms) = load_roms() else { return };
    let mut m = C64::new(roms);
    assert!(
        m.run_until_ready(5_000_000),
        "no READY.: {:#?}",
        m.screen_text()
    );
    let screen = m.screen_text();
    eprintln!("ready after {} cycles\n{}", m.cpu.cycles, screen.join("\n"));
    assert_eq!(screen[1].trim(), "**** COMMODORE 64 BASIC V2 ****");
    assert_eq!(screen[3].trim(), "64K RAM SYSTEM  38911 BASIC BYTES FREE");
    assert_eq!(screen[5], "READY.");
    // KERNAL PAL/NTSC detection via raster line 311.
    assert_eq!(m.bus.ram[0x02A6], 1, "PAL flag");

    assert!(m.type_text("PRINT 6*7\n", 2_000_000));
    m.run_cycles(200_000);
    let screen = m.screen_text();
    eprintln!("{}", screen.join("\n"));
    assert_eq!(screen[6], "PRINT 6*7");
    assert_eq!(screen[7], " 42");
    assert_eq!(screen[9], "READY.");
}

#[test]
fn runs_a_loaded_basic_prg() {
    let Some(roms) = load_roms() else { return };
    let mut m = C64::new(roms);
    assert!(m.run_until_ready(5_000_000));
    // 10 PRINT "HI";2*21
    #[rustfmt::skip]
    let prg = [
        0x01, 0x08,
        0x10, 0x08, 0x0A, 0x00, 0x99, 0x20, 0x22, 0x48, 0x49, 0x22, 0x3B, 0x32, 0xAC, 0x32,
        0x31, 0x00, 0x00, 0x00,
    ];
    m.load_prg(&prg).unwrap();
    assert!(m.type_text("RUN\n", 2_000_000));
    m.run_cycles(300_000);
    let screen = m.screen_text();
    eprintln!("{}", screen.join("\n"));
    assert!(screen.iter().any(|l| l == "HI 42"), "{screen:#?}");
}
