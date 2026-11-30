//! 1541 on the IEC bus: DOS boots, the C64 talks to it over the serial bus.
//! Needs the C64 ROMs and the 1541-II ROM (`badline roms fetch`); skipped otherwise.

mod common;

use badline_core::c64::C64;
use badline_core::machine::Machine;
use badline_core::media::{Disk, d64};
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

fn c64_with_disk(files: &[(&str, &[u8])]) -> Option<C64> {
    let mut m = c64_with_drive()?;
    let img = d64::build("BADLINE TEST", b"BT", files).unwrap();
    assert!(m.insert_disk(8, Some(Disk::from_image(&img).unwrap())));
    Some(m)
}

#[test]
fn load_directory() {
    let prg = [0x01, 0x08, 0x00, 0x00, 0x00];
    let Some(mut m) = c64_with_disk(&[("HELLO", &prg)]) else {
        return;
    };
    assert!(m.type_text_buffered("LOAD\"$\",8\nLIST\n", 2_000_000));
    let mut ok = false;
    for _ in 0..40 {
        m.run_cycles(1_000_000);
        if m.screen_contains("BLOCKS FREE") {
            ok = true;
            break;
        }
    }
    let screen = m.screen_text();
    eprintln!("{} cycles\n{}", m.cpu.cycles, screen.join("\n"));
    assert!(ok);
    assert!(m.screen_contains("\"BADLINE TEST    \" BT 2A"));
    assert!(m.screen_contains("1    \"HELLO\"            PRG"));
    assert!(m.screen_contains("663 BLOCKS FREE."));
}

#[test]
fn load_and_run_program() {
    // 10 PRINT "LOADED OK" – plus padding so the file spans three sectors.
    let mut prg = vec![0x01, 0x08];
    let line = b"\x99\"LOADED OK\"";
    let mut basic = vec![0, 0, 10, 0];
    basic.extend_from_slice(line);
    basic.push(0);
    let end = 0x0801 + basic.len() as u16;
    basic[0] = end as u8;
    basic[1] = (end >> 8) as u8;
    basic.extend_from_slice(&[0, 0]);
    prg.extend_from_slice(&basic);
    prg.extend((0..600).map(|i| i as u8));
    let Some(mut m) = c64_with_disk(&[("PROG", &prg)]) else {
        return;
    };
    assert!(m.type_text_buffered("LOAD\"*\",8,1\n", 2_000_000));
    let mut ok = false;
    for _ in 0..40 {
        m.run_cycles(1_000_000);
        if m.screen_contains("READY.")
            && m.screen_text()
                .iter()
                .filter(|l| l.contains("READY."))
                .count()
                >= 2
        {
            ok = true;
            break;
        }
    }
    eprintln!("{} cycles\n{}", m.cpu.cycles, m.screen_text().join("\n"));
    assert!(ok);
    for (i, &b) in prg[2..].iter().enumerate() {
        assert_eq!(m.peek(0x0801 + i as u16), b, "byte {i}");
    }
    assert!(m.type_text_buffered("RUN\n", 2_000_000));
    m.run_cycles(500_000);
    assert!(m.screen_contains("LOADED OK"));
}
