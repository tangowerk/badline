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

/// Run until `n` lines contain `READY.` (a command finished), up to `secs` seconds.
fn wait_ready(m: &mut C64, n: usize, secs: u32) -> bool {
    for _ in 0..secs {
        m.run_cycles(1_000_000);
        if m.screen_text()
            .iter()
            .filter(|l| l.contains("READY."))
            .count()
            >= n
        {
            return true;
        }
    }
    false
}

#[test]
fn format_save_and_write_back() {
    let Some(mut m) = c64_with_drive() else {
        return;
    };
    assert!(m.insert_disk(8, Some(Disk::blank())));
    assert!(m.type_text_buffered(
        "10 PRINT\"WRITTEN BY BADLINE\"\nOPEN1,8,15,\"N:BADLINE,BL\":CLOSE1\n",
        2_000_000
    ));
    assert!(wait_ready(&mut m, 2, 120), "{:#?}", m.screen_text());
    assert!(m.type_text_buffered("SAVE\"WRITTEN\",8\n", 2_000_000));
    assert!(wait_ready(&mut m, 3, 40), "{:#?}", m.screen_text());
    let screen = m.screen_text().join("\n");
    eprintln!("{} cycles\n{screen}", m.cpu.cycles);
    assert!(!screen.contains("ERROR"));
    m.run_cycles(3_000_000); // let the drive finish and stop the motor

    let disk = m.disk_mut(8).unwrap();
    assert!(disk.dirty);
    let d64 = disk
        .to_image("d64")
        .expect("formatted disk decodes cleanly");
    let g64 = disk.to_image("g64").unwrap();
    let bam = d64::offset(18, 0);
    assert_eq!(&d64[bam + 0xA2..bam + 0xA4], b"BL");
    assert_eq!(
        Disk::from_image(&g64).unwrap().to_image("d64").unwrap(),
        d64,
        "G64 round trip"
    );
    // SCP keeps the flux exactly.
    let scp = disk.to_image("scp").unwrap();
    let from_scp = Disk::from_image(&scp).unwrap();
    for (i, (a, b)) in disk.tracks.iter().zip(&from_scp.tracks).enumerate() {
        assert_eq!(a.flux, b.flux, "SCP round trip, half-track {i}");
    }
    assert_eq!(from_scp.to_image("d64").unwrap(), d64, "SCP → D64");

    // Fresh machine, the saved SCP image (the drive's own flux): LOAD and RUN.
    let Some(mut m) = c64_with_drive() else {
        return;
    };
    assert!(m.insert_disk(8, Some(from_scp)));
    assert!(m.type_text_buffered("LOAD\"WRITTEN\",8\n", 2_000_000));
    assert!(wait_ready(&mut m, 2, 40), "{:#?}", m.screen_text());
    assert!(m.type_text_buffered("RUN\n", 2_000_000));
    m.run_cycles(500_000);
    assert!(
        m.screen_contains("WRITTEN BY BADLINE"),
        "{:#?}",
        m.screen_text()
    );
}

/// Swapping disks runs the light-barrier sequence: the DOS sees the write-protect
/// sense change (its WPS change flag at $1C goes to 1) and the new disk is read.
#[test]
fn disk_change_is_seen_by_dos() {
    let Some(mut m) = c64_with_drive() else {
        return;
    };
    let first = d64::build("FIRST DISK", b"S1", &[("FIRST", &[0x01, 0x08, 0, 0])]).unwrap();
    assert!(m.attach_disk(8, Some(Disk::from_image(&first).unwrap())));
    assert!(m.type_text_buffered("LOAD\"$\",8\n", 2_000_000));
    assert!(wait_ready(&mut m, 2, 40), "{:#?}", m.screen_text());
    let wps_flag = |m: &mut C64| {
        m.sync_drives();
        m.drive(8).unwrap().bus.peek(0x1C)
    };
    // Reading the disk cleared the flag (the DOS starts with it set); a swap sets it.
    let img = d64::build("SECOND DISK", b"S2", &[("SECOND", &[0x01, 0x08, 0, 0])]).unwrap();
    assert_eq!(wps_flag(&mut m), 0);
    assert!(m.insert_disk(8, Some(Disk::from_image(&img).unwrap())));
    let mut seen = false;
    for _ in 0..50 {
        m.run_cycles(10_000);
        seen |= wps_flag(&mut m) != 0;
    }
    assert!(seen, "DOS did not flag the disk change");
    assert!(m.type_text_buffered("LOAD\"$\",8\n", 2_000_000));
    assert!(wait_ready(&mut m, 3, 40), "{:#?}", m.screen_text());
    assert!(m.type_text_buffered("LIST\n", 2_000_000));
    m.run_cycles(500_000);
    assert!(m.screen_contains("SECOND DISK"), "{:#?}", m.screen_text());
    assert!(m.screen_contains("\"SECOND\""), "{:#?}", m.screen_text());
}

/// A write-protected disk refuses SAVE with 26, WRITE PROTECT ON.
#[test]
fn write_protect_blocks_save() {
    let Some(mut m) = c64_with_drive() else {
        return;
    };
    let img = d64::build("PROTECTED", b"WP", &[]).unwrap();
    let mut disk = Disk::from_image(&img).unwrap();
    disk.write_protect = true;
    assert!(m.attach_disk(8, Some(disk)));
    assert!(m.type_text_buffered(
        "10 OPEN1,8,15:INPUT#1,A,B$:CLOSE1:PRINTA;B$\nSAVE\"X\",8\nRUN\n",
        2_000_000
    ));
    assert!(wait_ready(&mut m, 3, 40), "{:#?}", m.screen_text());
    assert!(
        m.screen_contains("26 WRITE PROTECT ON"),
        "{:#?}",
        m.screen_text()
    );
    assert!(!m.disk_mut(8).unwrap().dirty);
}

/// The idle fast-forward (also with a spinning disk, wobble and flux noise on) and the
/// lagging mechanics (backlog #139 a) are bit-identical to ticking every drive cycle
/// with a mechanics step per cycle: a KERNAL load of a long file.
#[test]
fn idle_skip_matches_ticking() {
    let prg: Vec<u8> = [0x01, 0x08]
        .into_iter()
        .chain((0..20 * 254u32).map(|i| (i * 7 + i / 254) as u8))
        .collect();
    let run = |skip: bool, lazy: bool| {
        let mut m = c64_with_disk(&[("LONG", &prg)])?;
        m.bus.iec.no_idle_skip = !skip;
        m.bus.iec.drives[0].as_mut().unwrap().lazy_disk = lazy;
        let before = m.bus.iec.idle_skipped;
        assert!(m.type_text_buffered("LOAD\"LONG\",8,1\n", 2_000_000));
        // Drive state every 997 cycles (transient differences like a CA1 flag or V
        // vanish later), the C64 RAM at the end.
        let mut state = Vec::new();
        for _ in 0..20_000 {
            m.run_cycles(997);
            m.sync_drives();
            m.bus.iec.drives[0].as_mut().unwrap().sync_disk();
            let d = m.drive(8).unwrap();
            state.extend((0..16u16).flat_map(|r| [d.bus.peek(0x1800 | r), d.bus.peek(0x1C00 | r)]));
            let c = &d.cpu;
            state.extend([c.a, c.x, c.y, c.s, c.p, d.bus.mech.half_track]);
            state.extend(c.pc.to_le_bytes());
            state.extend(c.cycles.to_le_bytes());
            state.extend(d.bus.led_cycles.to_le_bytes());
        }
        let d = m.drive(8).unwrap();
        state.extend((0..0x800u16).map(|a| d.bus.peek(a)));
        state.extend(m.bus.ram.iter());
        let batched = m.drive(8).unwrap().bus.batched;
        Some((state, m.bus.iec.idle_skipped - before, batched))
    };
    let Some((ticked, none, _)) = run(false, false) else {
        return;
    };
    let (lazy, _, batched) = run(false, true).unwrap();
    assert!(
        batched > 1_000_000,
        "run-ahead hardly used: {batched} cycles"
    );
    assert!(ticked == lazy, "lagging mechanics changed the result");
    let (skipped, n, _) = run(true, true).unwrap();
    assert_eq!(none, 0);
    assert!(n > 100_000, "fast-forward hardly used: {n} cycles");
    assert!(ticked == skipped, "fast-forward changed the result");
}
