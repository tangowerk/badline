//! Differential tests: the same BASIC program runs against a true-drive 1541 (stock DOS
//! ROM) and against the virtual drive; screen output must match. The true drive is the
//! oracle for DOS behaviour the vdrive re-implements (REL files, direct-access buffers,
//! block and memory commands). Needs the C64 ROMs and the 1541-II ROM.

mod common;

use badline_core::c64::C64;
use badline_core::drive::MechConfig;
use badline_core::machine::Machine;
use badline_core::media::{Disk, d64};
use badline_core::vdrive::fs::Image;
use badline_core::vdrive::{Storage, VDrive};
use common::{load_dos_rom, load_roms};

/// Run until the screen editor waits for keys with an empty buffer (up to `secs`).
fn wait_ready(m: &mut C64, secs: u32) -> bool {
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

/// Type the program (one BASIC line per line), RUN it and return the screen.
fn run_program(m: &mut C64, program: &str, secs: u32) -> Vec<String> {
    for line in program.lines().map(str::trim).filter(|l| !l.is_empty()) {
        assert!(
            line.len() < 80,
            "line too long for the screen editor: {line}"
        );
        assert!(m.type_text_buffered(&format!("{line}\n"), 2_000_000));
        assert!(wait_ready(m, 2), "typing {line}");
    }
    assert!(m.type_text_buffered("RUN\n", 2_000_000));
    let done = wait_ready(m, secs);
    let screen = m.screen_text();
    assert!(done, "program did not finish:\n{}", screen.join("\n"));
    screen
}

fn blank_disk() -> Vec<u8> {
    d64::build("DIFF TEST", b"DT", &[("HELLO", &[0x01, 0x08, 0, 0])]).unwrap()
}

/// Run on the true drive; returns the screen and the disk afterwards (D64).
fn on_1541(program: &str, disk: &[u8], secs: u32) -> Option<(Vec<String>, Vec<u8>)> {
    let (roms, dos) = (load_roms()?, load_dos_rom()?);
    let mut m = C64::new(roms);
    m.set_drive(8, Some(dos));
    assert!(m.set_drive_config(8, MechConfig::ideal()));
    assert!(m.attach_disk(8, Some(Disk::from_image(disk).unwrap())));
    assert!(m.run_until_ready(5_000_000));
    let screen = run_program(&mut m, program, secs);
    let img = m.disk_mut(8).unwrap().to_image("d64").unwrap();
    Some((screen, img))
}

/// Run on the vdrive (traps on – programs here use OPEN/GET#/PRINT# over the bus).
fn on_vdrive(program: &str, disk: &[u8], secs: u32) -> Option<(Vec<String>, Vec<u8>)> {
    let mut m = C64::new(load_roms()?);
    let mut v = VDrive::new(8);
    v.dos.storage = Storage::Image {
        img: Image::from_d64(disk).unwrap(),
        write_protect: false,
        dirty: false,
    };
    v.dos.set_rom(load_dos_rom());
    m.set_vdrive(8, Some(v));
    assert!(m.run_until_ready(5_000_000));
    let screen = run_program(&mut m, program, secs);
    let img = m
        .vdrive(8)
        .unwrap()
        .dos
        .storage
        .to_image("d64")
        .unwrap()
        .unwrap();
    Some((screen, img))
}

/// Logical disk contents: per file name, type, block count, data; REL files also
/// record length, side-sector count and the last data block's end pointer.
fn files(d64: &[u8]) -> Vec<String> {
    let img = Image::from_d64(d64).unwrap();
    // Total only: block placement is not bit-identical to the DOS (by design).
    let mut out = vec![format!("free {}", img.blocks_free())];
    for e in img.entries() {
        let data = img.read_chain(e.first).unwrap_or_default();
        let mut line = format!(
            "{} kind {:02X} blocks {} len {} hash {:016x}",
            String::from_utf8_lossy(&e.name),
            e.kind,
            e.blocks,
            data.len(),
            data.iter()
                .fold(0xcbf29ce484222325u64, |h, &b| (h ^ b as u64)
                    .wrapping_mul(0x100000001b3))
        );
        if e.ftype() == 4 {
            let mut sides = Vec::new();
            let (mut t, mut s) = e.side;
            while t != 0 && sides.len() < 10 {
                let b = img.read(t, s).unwrap();
                // b[1] of a non-last side sector is a link (allocation-dependent).
                sides.push((
                    b[2],
                    b[3],
                    if b[0] == 0 { b[1] } else { 0 },
                    b[4..16].to_vec(),
                ));
                (t, s) = (b[0], b[1]);
            }
            let mut last = (e.first, 0u8);
            let (mut t, mut s) = e.first;
            while t != 0 {
                let b = img.read(t, s).unwrap();
                last = ((t, s), b[1]);
                (t, s) = (b[0], b[1]);
            }
            line += &format!(
                " reclen {} sides {:?} last_end {}",
                e.reclen,
                sides.iter().map(|x| (x.0, x.1, x.2)).collect::<Vec<_>>(),
                last.1
            );
        }
        out.push(line);
    }
    out
}

fn compare_with_disk(program: &str, disk: &[u8], secs: u32) -> Option<(Vec<u8>, Vec<u8>)> {
    let (real, real_img) = on_1541(program, disk, secs)?;
    eprintln!("1541 files: {:#?}", files(&real_img));
    let (virt, virt_img) = on_vdrive(program, disk, secs)?;
    show("1541", &real);
    show("vdrive", &virt);
    eprintln!("vdrive files: {:#?}", files(&virt_img));
    assert_eq!(real, virt, "screens differ");
    assert_eq!(files(&real_img), files(&virt_img), "disk contents differ");
    Some((real_img, virt_img))
}

fn show(tag: &str, s: &[String]) {
    eprintln!("--- {tag}");
    for l in s.iter().map(|l| l.trim_end()).filter(|l| !l.is_empty()) {
        eprintln!("{l}");
    }
}

/// Run on both and compare the screens (the program's own output lines).
fn compare(program: &str, disk: &[u8], secs: u32) -> Option<(Vec<u8>, Vec<u8>)> {
    let (real, real_img) = on_1541(program, disk, secs)?;
    let (virt, virt_img) = on_vdrive(program, disk, secs)?;
    show("1541", &real);
    show("vdrive", &virt);
    assert_eq!(real, virt, "screens differ");
    Some((real_img, virt_img))
}

#[test]
fn direct_buffers_u1_bp_ba() {
    let prog = r##"
10 OPEN15,8,15:OPEN2,8,2,"#":GET#2,A$:PRINTASC(A$+CHR$(0));ST
20 OPEN3,8,3,"#":GET#3,A$:PRINTASC(A$+CHR$(0));ST
30 INPUT#15,A,B$,C,D:PRINTA;B$;C;D
40 PRINT#15,"U1 2 0 18 0":INPUT#15,A,B$,C,D:PRINTA;B$;C;D
50 FORI=0TO3:GET#2,A$:PRINTASC(A$+CHR$(0));ST;:NEXT:PRINT
60 PRINT#15,"B-P 2 254":FORI=0TO3:GET#2,A$:PRINTASC(A$+CHR$(0));ST;:NEXT:PRINT
70 PRINT#15,"B-R 3 0 18 1":INPUT#15,A,B$,C,D:PRINTA;B$;C;D
80 FORI=0TO3:GET#3,A$:PRINTASC(A$+CHR$(0));ST;:NEXT:PRINT
90 PRINT#15,"B-A 0 18 0":INPUT#15,A,B$,C,D:PRINTA;B$;C;D
100 PRINT#15,"B-A 0 1 0":INPUT#15,A,B$,C,D:PRINTA;B$;C;D
110 OPEN4,8,4,"#1":INPUT#15,A,B$,C,D:PRINTA;B$;C;D
120 CLOSE4:CLOSE3:CLOSE2:CLOSE15
"##;
    compare(prog, &blank_disk(), 30);
}

#[test]
fn block_read_write_and_memory_commands() {
    let prog = r##"
5 PRINTCHR$(147);:OPEN15,8,15:OPEN2,8,2,"#"
10 PRINT#15,"U1 2 0 18 0":N=0:FORI=0TO259:GET#2,A$:IFST=64THENPRINT"EOI"I;
20 IFI>254THENPRINTASC(A$+CHR$(0));
30 NEXT:PRINT
40 PRINT#15,"B-P 2 0":PRINT#2,CHR$(5)"ABCDEFG";:PRINT#15,"U2 2 0 1 5"
50 PRINT#15,"B-R 2 0 1 5":FORI=0TO9:GET#2,A$:PRINTASC(A$+CHR$(0))ST;:NEXT:PRINT
60 PRINT#15,"B-P 2 1":PRINT#2,"XYZ";:PRINT#15,"B-W 2 0 1 6"
70 PRINT#15,"U1 2 0 1 6":FORI=0TO5:GET#2,A$:PRINTASC(A$+CHR$(0))ST;:NEXT:PRINT
80 PRINT#15,"M-R"CHR$(0)CHR$(6)CHR$(4)
85 FORI=0TO7:GET#15,A$:PRINTASC(A$+CHR$(0))ST;:NEXT:PRINT
90 PRINT#15,"M-W"CHR$(0)CHR$(5)CHR$(2)"QR":PRINT#15,"M-R"CHR$(0)CHR$(5)
100 FORI=0TO3:GET#15,A$:PRINTASC(A$+CHR$(0))ST;:NEXT:PRINT
110 PRINT#15,"M-R"CHR$(119)CHR$(0)CHR$(2)
115 FORI=0TO3:GET#15,A$:PRINTASC(A$+CHR$(0))ST;:NEXT:PRINT
120 PRINT#15,"M-R"CHR$(0)CHR$(6)CHR$(0)
125 FORI=0TO257:GET#15,A$:IFST THENPRINTI;ST;
126 NEXT:PRINT
127 FORI=0TO3:GET#15,A$:PRINTASC(A$+CHR$(0))ST;:NEXT:PRINT
130 CLOSE2:CLOSE15
"##;
    compare(prog, &blank_disk(), 30);
}

#[test]
fn rel_create_position_write_read() {
    let prog = r##"
5 PRINTCHR$(147);:OPEN15,8,15:OPEN2,8,2,"R1,L,"+CHR$(10):GOSUB900
10 P=1:B=1:GOSUB800:PRINT#2,"ONE":GOSUB900
20 P=40:GOSUB800:PRINT#2,"FORTY";:GOSUB900
30 P=1:GOSUB800:N=6:GOSUB700
40 P=2:GOSUB800:N=3:GOSUB700
50 P=100:GOSUB800:N=3:GOSUB700:GOSUB900
60 P=1:B=3:GOSUB800:PRINT#2,"XY";:P=1:B=1:GOSUB800:N=7:GOSUB700
70 P=5:GOSUB800:PRINT#2,"ABCDEFGHIJKL";:GOSUB900
80 P=5:GOSUB800:N=11:GOSUB700
85 P=1:B=11:GOSUB800:GOSUB900
90 CLOSE2:OPEN2,8,2,"R1":GOSUB900:P=40:GOSUB800:N=6:GOSUB700
95 CLOSE2:OPEN2,8,2,"R1,L,"+CHR$(9):GOSUB900:CLOSE2
96 OPEN2,8,2,"R1,L,"+CHR$(10):P=41:GOSUB800:N=2:GOSUB700:CLOSE2
99 CLOSE15:END
700 FORI=1TON:GET#2,A$:PRINTASC(A$+CHR$(0))ST;:NEXT:PRINT:RETURN
800 PRINT#15,"P"CHR$(98)CHR$(PAND255)CHR$(P/256)CHR$(B);:GOSUB900:B=1:RETURN
900 INPUT#15,A,B$,C,D:PRINT"E"MID$(STR$(A),2);:RETURN
"##;
    let (real, virt) = compare_with_disk(prog, &blank_disk(), 60).unwrap_or_default();
    let _ = (real, virt);
}

#[test]
fn rel_length_parsing_spanning_records_errors() {
    let prog = r##"
5 PRINTCHR$(147);:OPEN15,8,15:A$=CHR$(17):B$=CHR$(23)
10 N$="N2,L"+A$+B$:GOSUB600:N$="N3,L,"+A$+B$:GOSUB600
20 N$="N4,L"+A$+","+B$:GOSUB600:N$="N5,L,"+A$+","+B$:GOSUB600
30 N$="N6,L,,"+A$+","+B$:GOSUB600:N$="N7,L"+A$+",,"+B$:GOSUB600
40 N$="N8,L"+A$:GOSUB600:PRINT
50 OPEN2,8,2,"R2,L,"+CHR$(100):GOSUB900:P=3:GOSUB800:PRINT#2,"SPAN":CLOSE2
60 OPEN2,8,2,"R3,L,"+CHR$(20):GOSUB900:CLOSE2:OPEN2,8,2,"R3,L":GOSUB900
70 P=1:GOSUB800:PRINT#2,"ONXY";:P=1:B=2:GOSUB800:PRINT#2,"Z";
80 P=1:GOSUB800:N=5:GOSUB700:P=26:GOSUB800:N=2:GOSUB700:GOSUB900
90 PRINT#15,"P"CHR$(98)CHR$(1)CHR$(0):GOSUB900:CLOSE2
100 PRINT#15,"P"CHR$(98)CHR$(1)CHR$(0)CHR$(1):GOSUB900
110 OPEN3,8,3,"HELLO,P,R":PRINT#15,"P"CHR$(99)CHR$(1)CHR$(0)CHR$(1):GOSUB900
120 CLOSE3:OPEN2,8,2,"HELLO,L,"+CHR$(9):GOSUB900:CLOSE2
130 PRINT#15,"S:R3":GOSUB900:OPEN2,8,2,"R2":P=3:GOSUB800:N=5:GOSUB700
140 CLOSE2:CLOSE15:END
600 OPEN2,8,2,N$:GOSUB900:P=1:GOSUB800:PRINT#2,"HALLO";:GOSUB900:CLOSE2:RETURN
700 FORI=1TON:GET#2,A$:PRINTASC(A$+CHR$(0))ST;:NEXT:PRINT:RETURN
800 PRINT#15,"P"CHR$(98)CHR$(PAND255)CHR$(P/256)CHR$(B);:GOSUB900:B=1:RETURN
900 INPUT#15,A,B$,C,D:PRINT"E"MID$(STR$(A),2);:RETURN
"##;
    compare_with_disk(prog, &blank_disk(), 90);
}

#[test]
fn rel_two_side_sectors() {
    let prog = r##"
5 PRINTCHR$(147);:OPEN15,8,15:OPEN2,8,2,"BIG,L,"+CHR$(254)
10 P=130:GOSUB800:PRINT#2,"LAST":GOSUB900:P=121:GOSUB800:PRINT#2,"X";
20 P=130:GOSUB800:N=5:GOSUB700:P=131:GOSUB800:CLOSE2
30 OPEN2,8,2,"BIG":P=121:GOSUB800:N=2:GOSUB700:CLOSE2:CLOSE15:END
700 FORI=1TON:GET#2,A$:PRINTASC(A$+CHR$(0))ST;:NEXT:PRINT:RETURN
800 PRINT#15,"P"CHR$(98)CHR$(PAND255)CHR$(P/256)CHR$(1);:GOSUB900:RETURN
900 INPUT#15,A,B$,C,D:PRINT"E"MID$(STR$(A),2);:RETURN
"##;
    compare_with_disk(prog, &blank_disk(), 240);
}

#[test]
fn direct_errors_and_block_allocation() {
    let prog = r##"
5 PRINTCHR$(147);:OPEN15,8,15:OPEN2,8,2,"#"
7 FORI=0TO3:GET#2,A$:PRINTASC(A$+CHR$(0));:NEXT:PRINT
10 FORK=3TO7:OPENK,8,K,"#":GOSUB900:GET#K,A$:PRINTASC(A$+CHR$(0));:NEXT:PRINT
20 FORK=3TO7:CLOSEK:NEXT:OPEN3,8,3,"#4":GOSUB900:CLOSE3:OPEN3,8,3,"#0":GOSUB900
30 PRINT#15,"U1 2 0 36 0":GOSUB900:PRINTC;D
35 PRINT#15,"B-R 2 0 1 21":GOSUB900:PRINTC;D
40 PRINT#15,"U1:2,0,17,0":GOSUB900:PRINT#15,"B-A 0 1 5":GOSUB900
45 PRINT#15,"B-A 0 1 5":GOSUB900
50 PRINT#15,"B-F 0 1 5":GOSUB900:PRINT#15,"B-A 0 1 5":GOSUB900
55 PRINT#15,"B-A 0 35 0":GOSUB900
60 FORS=0TO16:PRINT#15,"B-A 0 35"S:NEXT:PRINT#15,"B-A 0 35 3":GOSUB900:PRINTC;D
70 PRINT#15,"B-P 9 1":GOSUB900:PRINT#15,"B-X":GOSUB900
75 PRINT#15,"U1 9 0 18 0":GOSUB900
80 PRINT#15,"I":GOSUB900:CLOSE2:CLOSE3:CLOSE15:END
900 INPUT#15,A,B$,C,D:PRINT"E"MID$(STR$(A),2);:RETURN
"##;
    // Screens only: the 1541 caches the BAM and here writes track 1 as fully allocated
    // (x64sc's true drive does the same) – DOS-internal BAM buffering isn't modelled.
    compare(prog, &blank_disk(), 60);
}

/// Without other files open, `#` hands out buffers 3, 2, 1, 0, then 70. (With files
/// open the 1541 shares its buffers with them in an order the vdrive does not model.)
#[test]
fn direct_buffer_numbers() {
    let prog = r##"
5 PRINTCHR$(147);:OPEN15,8,15:GOSUB500:OPEN7,8,7,"#2":GOSUB900:GOSUB500
10 CLOSE7:CLOSE15:END
500 FORC=2TO6:OPENC,8,C,"#":INPUT#15,A:IFA=0THENGET#C,A$:PRINTASC(A$+CHR$(0));
510 IFA THENPRINT"E"MID$(STR$(A),2);
520 NEXT:FORC=2TO6:CLOSEC:NEXT:PRINT:RETURN
900 INPUT#15,A,B$,C,D:PRINT"E"MID$(STR$(A),2);:RETURN
"##;
    compare_with_disk(prog, &blank_disk(), 60);
}

/// B-A/B-F before the drive has read the disk: 29 DISK ID MISMATCH; after `I` they work.
#[test]
fn block_allocate_needs_initialized_disk() {
    let prog = r##"
5 PRINTCHR$(147);:OPEN15,8,15:PRINT#15,"B-A 0 1 5":GOSUB900
10 PRINT#15,"I":GOSUB900:PRINT#15,"B-A 0 1 5":GOSUB900
15 PRINT#15,"B-A 0 1 5":GOSUB900:PRINT#15,"B-F 0 1 5":GOSUB900
20 PRINT#15,"B-A 0 1 5":GOSUB900:OPEN2,8,2,"X,S,W":PRINT#2,"X":CLOSE2
80 CLOSE15:END
900 INPUT#15,A,B$,C,D:PRINT"E"MID$(STR$(A),2);:RETURN
"##;
    compare_with_disk(prog, &blank_disk(), 60);
}
