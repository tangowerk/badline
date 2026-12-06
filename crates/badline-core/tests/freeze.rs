//! Cartridge freeze button (#135): VICE testprog `C64/carts/rr-freeze` scans which
//! ROM/RAM banks show at $9E/$BE/$DE/$DF/$FE after reset, after the $DE01 setup,
//! while frozen and after the freeze acknowledge. Its readme comes with dumps of the
//! same scans from real Retro Replay / Nordic Replay cartridges; we press freeze
//! where the test waits for the button and compare our scan with those dumps.
//!
//! Needs the stock ROMs and `cargo xtask fetch` (skipped otherwise).

mod common;

use badline_core::c64::C64;
use badline_core::c64::cart::Cartridge;
use badline_core::media::crt::Crt;
use common::{load_roms, repo_dir};

const SECTION: usize = 325;
const NAMES: [&str; 4] = ["RST", "CNFD", "FRZ", "ACKD"];
const AREAS: [&str; 5] = ["9E", "BE", "DE", "DF", "FE"];

/// Comparable form of a scan byte: format 1 adds bits 4/5 (write-through, $01
/// switching) that format 0 – the real-HW dumps – does not have.
fn norm(v: u8, rev: u8) -> u8 {
    if v >= 0xFE || rev == 0 { v } else { v & 0xCF }
}

fn sym(v: u8) -> String {
    match v {
        0xFF => " - ".into(),
        0xFE => " ? ".into(),
        0xAA => "err".into(),
        _ => {
            let c = if v & 0x80 != 0 {
                (b'A' + (v & 15)) as char
            } else {
                (b'0' + (v & 15)) as char
            };
            format!("{c}{:<2}", if v & 0x40 != 0 { "" } else { "*" })
        }
    }
}

/// Header registers (de00/de01 before and while frozen) and the four scans.
fn parse(buf: &[u8]) -> ([u8; 4], Vec<Vec<u8>>) {
    let rev = buf[15];
    let regs = buf[20..24].try_into().unwrap();
    let secs = (0..4)
        .map(|i| {
            buf[0x20 + i * SECTION..0x20 + (i + 1) * SECTION]
                .iter()
                .map(|&v| norm(v, rev))
                .collect()
        })
        .collect();
    (regs, secs)
}

/// Known difference outside the freeze: on the real cartridges ROM bank scans with
/// the GAME bit set find no cartridge at ROML ($9E, 16K mode) and in the I/O window
/// ($DF, or $DE in REU mode) – both real RRs and the Nordic Replay agree, x64sc shows
/// ROM there like us. Not understood yet (the scan's write/$01 checks may play a
/// part); it never touches the frozen state.
fn known(section: usize, mode: usize, rom: bool, area: usize, real: u8) -> bool {
    section != 2 && rom && mode & 1 == 1 && real == 0xFF && matches!(area, 0 | 2 | 3)
}

/// Readable differences between two scans (empty = equal).
fn diff(ours: &[Vec<u8>], real: &[Vec<u8>]) -> Vec<String> {
    let mut out = Vec::new();
    for (n, (a, b)) in ours.iter().zip(real).enumerate() {
        let row = |v: &[u8]| v.iter().map(|&x| sym(x)).collect::<String>();
        if a[..5] != b[..5] {
            out.push(format!(
                "{} areas: ours {} real {}",
                NAMES[n],
                row(&a[..5]),
                row(&b[..5])
            ));
        }
        for mode in 0..4 {
            for (half, name) in [(0, "RAM"), (40, "ROM")] {
                for (i, area) in AREAS.iter().enumerate() {
                    let o = 5 + mode * 80 + half + i * 8;
                    let same = (0..8)
                        .all(|j| a[o + j] == b[o + j] || known(n, mode, half == 40, i, b[o + j]));
                    if !same {
                        out.push(format!(
                            "{} mode {mode} {name} ${area}: ours {} real {}",
                            NAMES[n],
                            row(&a[o..o + 8]),
                            row(&b[o..o + 8])
                        ));
                    }
                }
            }
        }
    }
    out
}

/// Run the test with the `key`-th $DE01 value, freeze, return the result buffer.
fn run(crt: &str, key: u8) -> Option<Vec<u8>> {
    let roms = load_roms()?;
    let dir = repo_dir().join("testdata/testprogs/C64/carts/rr-freeze");
    let data = std::fs::read(dir.join(crt)).ok()?;
    let mut m = C64::new(roms);
    m.bus.set_cartridge(Some(
        Cartridge::from_crt(&Crt::parse(&data).unwrap()).unwrap(),
    ));
    let typed = |m: &mut C64, k: u8| {
        m.run_cycles(1_000_000);
        m.bus.ram[0x277] = k;
        m.bus.ram[0xC6] = 1;
    };
    m.run_cycles(3_000_000);
    typed(&mut m, key);
    typed(&mut m, 13);
    // The test waits for the button in a JMP-to-self in its RAM code ($0DA0-$0FFF).
    let mut waited = 0;
    loop {
        m.run_cycles(20_000);
        waited += 20_000;
        let pc = m.cpu.pc;
        let at = |a: u16| m.bus.ram[a as usize];
        if (0x0DA0..0x1000).contains(&pc)
            && at(pc) == 0x4C
            && u16::from_le_bytes([at(pc + 1), at(pc + 2)]) == pc
        {
            break;
        }
        assert!(
            waited < 60_000_000,
            "{crt} ${key:02X}: never waited for freeze"
        );
    }
    assert!(m.bus.freeze_cart(), "freeze refused");
    m.run_cycles(20_000_000);
    let buf = m.bus.ram[0x0800..0x0800 + 0x20 + 4 * SECTION].to_vec();
    assert_eq!(&buf[..9], b"RR-FREEZE", "no result header");
    Some(buf)
}

fn check(crt: &str, dumps: &[(u8, &str)]) {
    let dir = repo_dir().join("testdata/testprogs/C64/carts/rr-freeze/dumps");
    let mut bad = Vec::new();
    for (i, &(de01, dump)) in dumps.iter().enumerate() {
        let Ok(real) = std::fs::read(dir.join(dump)) else {
            eprintln!("{dump} missing – run `cargo xtask fetch`");
            return;
        };
        let Some(ours) = run(crt, b'1' + i as u8) else {
            return;
        };
        assert_eq!(ours[16], de01, "selected the wrong $DE01 value");
        let (r_ours, s_ours) = parse(&ours);
        let (r_real, s_real) = parse(&real[2..]);
        if r_ours != r_real {
            bad.push(format!(
                "${de01:02X} registers (de00/de01 before, frozen): ours {r_ours:02X?} real {r_real:02X?}"
            ));
        }
        for d in diff(&s_ours, &s_real) {
            bad.push(format!("${de01:02X} {d}"));
        }
    }
    assert!(
        bad.is_empty(),
        "{crt} differs from real HW:\n{}",
        bad.join("\n")
    );
}

#[test]
fn retro_replay_freeze_matches_real_hw() {
    check(
        "rr-freeze.crt",
        &[
            (0x40, "dump_rr_40_impetigo.prg"),
            (0x00, "dump_rr_00_impetigo.prg"),
            (0x42, "dump_rr_42_impetigo.prg"),
            (0x02, "dump_rr_02_impetigo.prg"),
        ],
    );
}

#[test]
fn nordic_replay_freeze_matches_real_hw() {
    check(
        "nr-freeze.crt",
        &[
            (0x40, "dump_nr_40_cz.prg"),
            (0x00, "dump_nr_00_cz.prg"),
            (0x42, "dump_nr_42_cz.prg"),
            (0x02, "dump_nr_02_cz.prg"),
        ],
    );
}
