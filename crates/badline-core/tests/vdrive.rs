//! Virtual drive: the stock KERNAL talks to it over the serial bus (traps off) or
//! through the LOAD/SAVE traps. Needs the C64 ROMs (`badline roms fetch`).

mod common;

use badline_core::c64::C64;
use badline_core::machine::Machine;
use badline_core::media::d64;
use badline_core::vdrive::fs::Image;
use badline_core::vdrive::host::{HostChange, HostDir};
use badline_core::vdrive::{Storage, VDrive};
use common::load_roms;

/// 10 PRINT "LOADED OK" plus padding so the file spans three blocks.
fn basic_prg() -> Vec<u8> {
    let mut basic = vec![0, 0, 10, 0];
    basic.extend_from_slice(b"\x99\"LOADED OK\"");
    basic.push(0);
    let end = 0x0801 + basic.len() as u16;
    basic[0] = end as u8;
    basic[1] = (end >> 8) as u8;
    basic.extend_from_slice(&[0, 0]);
    let mut prg = vec![0x01, 0x08];
    prg.extend_from_slice(&basic);
    prg.extend((0..600).map(|i| i as u8));
    prg
}

fn c64_with_vdrive(storage: Storage, traps: bool) -> Option<C64> {
    let mut m = C64::new(load_roms()?);
    let mut v = VDrive::new(8);
    v.dos.storage = storage;
    v.traps = traps;
    m.set_vdrive(8, Some(v));
    assert!(m.run_until_ready(5_000_000));
    Some(m)
}

fn image_storage(files: &[(&str, &[u8])]) -> Storage {
    let img = d64::build("BADLINE TEST", b"BT", files).unwrap();
    Storage::Image {
        img: Image::from_d64(&img).unwrap(),
        write_protect: false,
        dirty: false,
    }
}

/// Type `text` and run until the screen editor waits for keys again with an empty
/// keyboard buffer (up to `secs` seconds).
fn run_cmd(m: &mut C64, text: &str, _n: usize, secs: u32) -> bool {
    assert!(m.type_text_buffered(text, 2_000_000));
    let mut idle = 0;
    for _ in 0..secs * 50 {
        m.run_cycles(20_000);
        if (0xE5CD..=0xE5D6).contains(&m.cpu.pc) && m.peek(0xC6) == 0 {
            idle += 1;
            if idle == 3 {
                return true;
            }
        } else {
            idle = 0;
        }
    }
    false
}

fn dump(m: &C64) -> String {
    format!(
        "{} cycles PC ${:04X} lines ${:02X} {:?}\n{}",
        m.cpu.cycles,
        m.cpu.pc,
        m.bus.cia2_pa_pins(),
        m.vdrive(8).map(|v| v.debug_state()),
        m.screen_text().join("\n")
    )
}

#[test]
fn directory_over_the_bus() {
    let prg = basic_prg();
    let Some(mut m) = c64_with_vdrive(image_storage(&[("HELLO", &prg)]), false) else {
        return;
    };
    assert!(run_cmd(&mut m, "LOAD\"$\",8\n", 2, 20), "{}", dump(&m));
    assert!(run_cmd(&mut m, "LIST\n", 3, 5), "{}", dump(&m));
    eprintln!("{}", dump(&m));
    assert!(m.screen_contains("\"BADLINE TEST    \" BT 2A"));
    assert!(m.screen_contains("3    \"HELLO\"            PRG"));
    assert!(m.screen_contains("661 BLOCKS FREE."));
}

fn load_and_run(traps: bool) -> Option<u64> {
    let prg = basic_prg();
    let mut m = c64_with_vdrive(image_storage(&[("PROG", &prg)]), traps)?;
    let start = m.cpu.cycles;
    assert!(run_cmd(&mut m, "LOAD\"*\",8,1\n", 2, 20), "{}", dump(&m));
    let took = m.cpu.cycles - start;
    eprintln!("traps {traps}: {}", dump(&m));
    assert!(m.screen_contains("SEARCHING FOR *"));
    assert!(m.screen_contains("LOADING"));
    for (i, &b) in prg[2..].iter().enumerate() {
        assert_eq!(m.peek(0x0801 + i as u16), b, "byte {i}");
    }
    assert_eq!(
        u16::from_le_bytes([m.peek(0xAE), m.peek(0xAF)]),
        0x0801 + prg.len() as u16 - 2
    );
    assert!(run_cmd(&mut m, "RUN\n", 3, 2), "{}", dump(&m));
    assert!(m.screen_contains("LOADED OK"));
    Some(took)
}

#[test]
fn load_over_the_bus_and_with_traps() {
    let Some(slow) = load_and_run(false) else {
        return;
    };
    let fast = load_and_run(true).unwrap();
    eprintln!("bus {slow} cycles, trap {fast} cycles");
    assert!(fast * 5 < slow, "trap load is not faster");
}

fn file_not_found(traps: bool) {
    let Some(mut m) = c64_with_vdrive(image_storage(&[]), traps) else {
        return;
    };
    assert!(run_cmd(&mut m, "LOAD\"NOPE\",8\n", 2, 20), "{}", dump(&m));
    assert!(m.screen_contains("?FILE NOT FOUND  ERROR"), "{}", dump(&m));
}

#[test]
fn file_not_found_bus_and_trap() {
    file_not_found(false);
    file_not_found(true);
}

fn save_and_verify(traps: bool) {
    let Some(mut m) = c64_with_vdrive(image_storage(&[]), traps) else {
        return;
    };
    assert!(run_cmd(
        &mut m,
        "10 PRINT\"SAVED\"\nSAVE\"MINE\",8\n",
        2,
        30
    ));
    assert!(run_cmd(&mut m, "VERIFY\"MINE\",8\n", 3, 30), "{}", dump(&m));
    eprintln!("traps {traps}: {}", dump(&m));
    assert!(m.screen_contains("VERIFYING"));
    assert!(!m.screen_contains("?VERIFY ERROR"));
    let v = m.vdrive(8).unwrap();
    let Storage::Image { img, dirty, .. } = &v.dos.storage else {
        panic!()
    };
    assert!(dirty);
    let e = img.entries();
    assert_eq!(e[0].name, b"MINE");
    let data = img.read_chain(e[0].first).unwrap();
    assert_eq!(&data[..2], &[0x01, 0x08]);
    assert!(
        run_cmd(&mut m, "NEW\nLOAD\"MINE\",8\n", 5, 30),
        "{}",
        dump(&m)
    );
    assert!(run_cmd(&mut m, "RUN\n", 6, 2), "{}", dump(&m));
    assert!(m.screen_contains("SAVED"), "{}", dump(&m));
}

#[test]
fn save_verify_load_bus_and_trap() {
    save_and_verify(false);
    save_and_verify(true);
}

#[test]
fn sequential_files_and_status_channel() {
    let Some(mut m) = c64_with_vdrive(image_storage(&[]), true) else {
        return;
    };
    let prog = "10 OPEN2,8,2,\"NOTES,S,W\":PRINT#2,\"HELLO VDRIVE\":CLOSE2\n\
                20 OPEN2,8,2,\"NOTES,S,R\":INPUT#2,A$:CLOSE2:PRINT\"GOT \";A$\n\
                30 OPEN15,8,15,\"R:MEMO=NOTES\":INPUT#15,E,E$,T,S:PRINTE;E$\n\
                40 OPEN2,8,2,\"NOTES\":INPUT#15,E,E$,T,S:PRINTE;E$:CLOSE2:CLOSE15\n\
                RUN\n";
    assert!(run_cmd(&mut m, prog, 2, 30), "{}", dump(&m));
    eprintln!("{}", dump(&m));
    assert!(m.screen_contains("GOT HELLO VDRIVE"));
    assert!(m.screen_contains(" 0 OK"));
    assert!(m.screen_contains(" 62 FILE NOT FOUND"));
}

#[test]
fn host_directory_changes() {
    let prg = basic_prg();
    let host = HostDir::new("games", vec![("prog.prg".into(), prg.clone())]);
    let Some(mut m) = c64_with_vdrive(Storage::Host(host), true) else {
        return;
    };
    assert!(run_cmd(&mut m, "LOAD\"PROG\",8\n", 2, 5), "{}", dump(&m));
    assert!(run_cmd(&mut m, "SAVE\"COPY\",8\n", 3, 5), "{}", dump(&m));
    let changes = m.take_host_changes(8);
    let [HostChange::Write { host_name, data }] = &changes[..] else {
        panic!("{changes:?}")
    };
    assert_eq!(host_name, "copy.prg");
    assert_eq!(data[..], prg[..prg.len()]);
    assert!(m.take_host_changes(8).is_empty());
}
