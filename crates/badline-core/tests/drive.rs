//! 1541 on the IEC bus: DOS boots, the C64 talks to it over the serial bus.
//! Needs the C64 ROMs and the 1541-II ROM (`badline roms fetch`); skipped otherwise.

mod common;

use badline_core::c64::C64;
use common::{load_dos_rom, load_roms};

fn c64_with_drive() -> Option<C64> {
    let (roms, dos) = (load_roms()?, load_dos_rom()?);
    let mut m = C64::new(roms);
    m.set_drive(8, Some(dos));
    assert!(m.run_until_ready(5_000_000));
    Some(m)
}

#[test]
fn drive_boots_and_reports_dos_version() {
    let Some(mut m) = c64_with_drive() else {
        return;
    };
    eprintln!(
        "READY at {} cycles, drive PC ${:04X}",
        m.cpu.cycles,
        m.drive(8).unwrap().cpu.pc
    );
    assert!(m.type_text_buffered(
        "10 OPEN1,8,15:INPUT#1,A,B$,C,D:CLOSE1:PRINTA;B$\nRUN\n",
        2_000_000
    ));
    m.run_cycles(3_000_000);
    let screen = m.screen_text();
    eprintln!("{}", screen.join("\n"));
    assert!(
        screen.iter().any(|l| l.contains("73 CBM DOS V2.6 1541")),
        "{screen:#?}"
    );
}
