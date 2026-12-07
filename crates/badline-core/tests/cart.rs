//! Cartridges and T64 on the whole machine: synthetic CRT images built here (no
//! third-party data). Needs the stock ROMs (skipped otherwise, like `c64_boot`).

mod common;

use badline_core::c64::C64;
use badline_core::c64::cart::{Cartridge, EPYX_HOLD_CYCLES};
use badline_core::media::crt::{Chip, ChipKind, Crt};
use badline_core::media::t64::T64;
use common::load_roms;

fn crt(hw: u16, exrom: bool, game: bool, chips: Vec<(u16, u16, Vec<u8>)>) -> Crt {
    Crt {
        version: 0x100,
        hw_type: hw,
        hw_subtype: 0,
        exrom,
        game,
        name: "SYNTH".into(),
        chips: chips
            .into_iter()
            .map(|(bank, load, data)| Chip {
                kind: ChipKind::Rom,
                bank,
                load,
                data,
            })
            .collect(),
    }
}

/// 8K ROM with the CBM80 autostart signature and `code` at $8009.
fn rom8k(code: &[u8], fill: u8) -> Vec<u8> {
    let mut r = vec![fill; 0x2000];
    r[..9].copy_from_slice(&[0x09, 0x80, 0x09, 0x80, 0xC3, 0xC2, 0xCD, 0x38, 0x30]);
    r[9..9 + code.len()].copy_from_slice(code);
    r
}

/// SEI; LDA #$05; STA $D020; LDA #$AA; STA $C000; JMP *
const MARK: [u8; 14] = [
    0x78, 0xA9, 0x05, 0x8D, 0x20, 0xD0, 0xA9, 0xAA, 0x8D, 0x00, 0xC0, 0x4C, 0x14, 0x80,
];

fn plug(m: &mut C64, c: &Crt) {
    m.bus.set_cartridge(Some(Cartridge::from_crt(c).unwrap()));
}

#[test]
fn normal_8k_cart_autostarts() {
    let Some(roms) = load_roms() else { return };
    let mut m = C64::new(roms);
    plug(
        &mut m,
        &crt(0, false, true, vec![(0, 0x8000, rom8k(&MARK, 0xEA))]),
    );
    m.run_cycles(200_000);
    assert_eq!(m.bus.ram[0xC000], 0xAA, "cart code did not run");
    assert_eq!(m.bus.vic.peek(0x20) & 0x0F, 5);
    assert!((0x8014..=0x8016).contains(&m.cpu.pc));
    // BASIC is still visible at $A000 (8K mode), RAM under ROML takes writes.
    assert_eq!(m.bus.peek(0xA000), m.bus.roms.basic[0]);
    m.bus.ram[0x8100] = 0x12;
    assert_eq!(m.bus.peek(0x8100), 0xEA);
}

#[test]
fn ultimax_cart_boots_from_romh() {
    let Some(roms) = load_roms() else { return };
    let mut m = C64::new(roms);
    // SEI; LDA #$06; STA $D020; LDA #$BB; STA $0800; JMP *
    let mut r = vec![0xEA; 0x2000];
    let code = [
        0x78, 0xA9, 0x06, 0x8D, 0x20, 0xD0, 0xA9, 0xBB, 0x8D, 0x00, 0x08, 0x4C, 0x0B, 0xE0,
    ];
    r[..code.len()].copy_from_slice(&code);
    for v in [0x1FFA, 0x1FFC, 0x1FFE] {
        r[v] = 0x00;
        r[v + 1] = 0xE0;
    }
    plug(&mut m, &crt(0, true, false, vec![(0, 0xE000, r)]));
    m.run_cycles(10_000);
    assert_eq!(m.bus.ram[0x0800], 0xBB);
    assert!((0xE00B..=0xE00D).contains(&m.cpu.pc));
    // Ultimax: $1000-$7FFF and $A000-$CFFF are open.
    m.bus.ram[0x2000] = 0x77;
    assert_ne!(m.bus.peek(0x2000), 0x77);
}

#[test]
fn ocean_banks_through_the_bus() {
    let Some(roms) = load_roms() else { return };
    let mut m = C64::new(roms);
    let chips = (0..4u16)
        .map(|b| (b, 0x8000, rom8k(&MARK, 0xB0 + b as u8)))
        .collect();
    plug(&mut m, &crt(5, false, true, chips));
    m.run_cycles(200_000);
    assert_eq!(m.bus.ram[0xC000], 0xAA);
    use badline_core::cpu::Bus;
    m.bus.write(0xDE00, 2);
    assert_eq!(m.bus.peek(0x8100), 0xB2);
    // Pull it out: RAM shows again.
    m.bus.set_cartridge(None);
    m.bus.ram[0x8100] = 0x34;
    assert_eq!(m.bus.peek(0x8100), 0x34);
}

#[test]
fn cartridge_wins_its_io_page_over_a_swiftlink() {
    use badline_core::c64::modem::Interface;
    let Some(roms) = load_roms() else { return };
    let mut m = C64::new(roms);
    let chips = (0..4u16)
        .map(|b| (b, 0x8000, rom8k(&MARK, 0xB0 + b as u8)))
        .collect();
    plug(&mut m, &crt(5, false, true, chips));
    m.set_modem(Some(Interface::SwiftLinkDe));
    assert_eq!(m.io_conflict(), Some(0xDE00));
    m.run_cycles(200_000);
    use badline_core::cpu::Bus;
    m.bus.write(0xDE00, 2);
    assert_eq!(m.bus.peek(0x8100), 0xB2, "the bank register still answers");
    // A SwiftLink on $DF00 does not collide with an Ocean cartridge.
    m.set_modem(Some(Interface::SwiftLinkDf));
    assert_eq!(m.io_conflict(), None);
}

#[test]
fn magic_desk_switches_itself_off() {
    let Some(roms) = load_roms() else { return };
    let mut m = C64::new(roms);
    plug(
        &mut m,
        &crt(19, false, true, vec![(0, 0x8000, rom8k(&MARK, 0xEA))]),
    );
    m.run_cycles(200_000);
    use badline_core::cpu::Bus;
    m.bus.write(0xDE00, 0x80);
    assert!(m.bus.exrom);
    m.bus.ram[0x8100] = 0x56;
    assert_eq!(m.bus.peek(0x8100), 0x56);
}

#[test]
fn epyx_capacitor_discharges_over_time() {
    let Some(roms) = load_roms() else { return };
    let mut m = C64::new(roms);
    // No CBM80 signature: the KERNAL boots BASIC, the cartridge fades out.
    plug(
        &mut m,
        &crt(10, false, true, vec![(0, 0x8000, vec![0x11; 0x2000])]),
    );
    assert!(m.run_until_ready(5_000_000));
    m.bus.settle_cart();
    assert!(
        m.bus.exrom,
        "EXROM should be high after the capacitor discharged"
    );
    use badline_core::cpu::Bus;
    // An I/O1 read charges it again.
    m.bus.read(0xDE00);
    assert!(!m.bus.exrom);
    assert_eq!(m.bus.peek(0x8000), 0x11);
    m.run_cycles(EPYX_HOLD_CYCLES + 10);
    // Applied lazily: a ROML read sees RAM (and settles the lines).
    m.bus.ram[0x8000] = 0x99;
    assert_eq!(m.bus.peek(0x8000), 0x99);
    assert_eq!(m.bus.read(0x8000), 0x99);
    assert!(m.bus.exrom);
    // I/O2 always shows the last ROM page.
    assert_eq!(m.bus.peek(0xDF00), 0x11);
}

#[test]
fn t64_entry_injected_and_run() {
    let Some(roms) = load_roms() else { return };
    // T64 with one BASIC program: 10 PRINT "HI";2*21
    #[rustfmt::skip]
    let prog = [
        0x10, 0x08, 0x0A, 0x00, 0x99, 0x20, 0x22, 0x48, 0x49, 0x22, 0x3B, 0x32, 0xAC, 0x32,
        0x31, 0x00, 0x00, 0x00,
    ];
    let mut img = vec![0u8; 0x60];
    img[..20].copy_from_slice(b"C64S tape image file");
    img[0x22] = 1;
    img[0x24] = 1;
    img[0x40] = 1;
    img[0x41] = 0x82;
    img[0x42..0x44].copy_from_slice(&0x0801u16.to_le_bytes());
    img[0x44..0x46].copy_from_slice(&0xC3C6u16.to_le_bytes()); // the classic bogus end
    img[0x48..0x4C].copy_from_slice(&0x60u32.to_le_bytes());
    img[0x50..0x60].copy_from_slice(b"HELLO           ");
    img.extend_from_slice(&prog);
    let t = T64::parse(&img).unwrap();
    let mut m = C64::new(roms);
    assert!(m.run_until_ready(5_000_000));
    m.load_prg(&t.entries[0].to_prg()).unwrap();
    assert!(m.type_text("RUN\n", 2_000_000));
    m.run_cycles(300_000);
    assert!(m.screen_text().iter().any(|l| l == "HI 42"));
}

#[test]
fn easyflash_programs_flash_in_ultimax_and_saves_it() {
    use badline_core::cpu::Bus;
    let Some(roms) = load_roms() else { return };
    let mut m = C64::new(roms);
    let mut c = crt(32, true, false, vec![(0, 0xA000, vec![0xEA; 0x2000])]);
    c.chips[0].kind = ChipKind::Flash;
    plug(&mut m, &c);
    let b = &mut m.bus;
    // 16K mode: flash ignores writes (they go to RAM); bank 3.
    b.write(0xDE00, 3);
    b.write(0xDE02, 0x07);
    for (a, v) in [
        (0x8555, 0xAA),
        (0x82AA, 0x55),
        (0x8555, 0xA0),
        (0x8123, 0x42),
    ] {
        b.write(a, v);
    }
    assert!(!b.cart.as_ref().unwrap().dirty());
    assert_eq!(b.ram[0x8123], 0x42);
    // Ultimax (EAPI's mode for programming): the byte lands in the ROML chip.
    b.write(0xDE02, 0x05);
    for (a, v) in [
        (0x8555, 0xAA),
        (0x82AA, 0x55),
        (0x8555, 0xA0),
        (0x8123, 0x5A),
    ] {
        b.write(a, v);
    }
    let cart = b.cart.as_ref().unwrap();
    assert!(cart.dirty());
    let out = cart.to_crt().unwrap();
    let chip = out
        .chips
        .iter()
        .find(|c| c.bank == 3 && c.load == 0x8000)
        .expect("programmed bank saved");
    assert_eq!(chip.data[0x123], 0x5A);
    assert!(out.chips.iter().any(|c| c.bank == 0 && c.load == 0xA000));
    // Round trip through the CRT bytes.
    let back = Cartridge::from_crt(&Crt::parse(&out.to_bytes()).unwrap()).unwrap();
    assert_eq!(
        back.peek_roml(0x8123, 0),
        Some(0xFF),
        "bank 0 is selected after reset"
    );
    // $DF00 RAM.
    b.write(0xDF10, 0x77);
    assert_eq!(b.peek(0xDF10), 0x77);
}

#[test]
fn retro_replay_ram_banks_and_io_window() {
    use badline_core::cpu::Bus;
    let Some(roms) = load_roms() else { return };
    let mut m = C64::new(roms);
    let chips = (0..8).map(|b| (b, 0x8000, rom8k(&MARK, b as u8))).collect();
    plug(&mut m, &crt(36, false, true, chips));
    let b = &mut m.bus;
    // Ultimax + RAM, bank 2: RAM at $8000 and (bank 0 without AllowBank) at $DF00.
    b.write(0xDE00, 0x23 | 0x10);
    b.write(0x9F05, 0x99);
    assert_eq!(b.peek(0x9F05), 0x99);
    assert_ne!(b.peek(0xDF05), 0x99, "I/O window shows RAM bank 0");
    // AllowBank (write once); bits 3/4/7 mirror the bank bits, so keep bank 2.
    b.write(0xDE01, 0x02 | 0x10);
    assert_eq!(b.peek(0xDF05), 0x99);
    assert_eq!(
        b.peek(0xDE00) & 0x1A,
        0x12,
        "status: bank bit 14 + AllowBank"
    );
    b.write(0xDE01, 0x10); // locked: AllowBank stays
    assert_eq!(b.peek(0xDE01) & 0x02, 0x02);
    // 8K mode ROM, bank 5: the ROM bank's byte, writes to $8000 reach only C64 RAM.
    b.write(0xDE00, 0b1000_1000); // bank = A13 + A15 = 5, ROM, 8K
    assert_eq!(b.peek(0x9000), 5);
    b.write(0x9000, 0x11);
    assert_eq!(b.ram[0x9000], 0x11);
    assert_eq!(b.peek(0x9000), 5);
    // Disable: lines high, registers gone until reset.
    b.write(0xDE00, 0x04);
    assert_eq!(b.peek(0x9000), 0x11);
    b.write(0xDE00, 0x00);
    assert_eq!(b.peek(0x9000), 0x11);
}

/// Our EasyAPI driver on the whole machine: init, single writes, write errors, the
/// three pointer wrap modes, ReadFlashInc with EOF and a sector erase. The image
/// only carries the "EAPI" signature, so loading it injects the driver; the test
/// copies it from $B800 to $C800 like a cartridge would.
#[test]
fn easyflash_eapi_driver() {
    use badline_core::c64::cart::EAPI_DRIVER;
    let Some(roms) = load_roms() else { return };
    let mut m = C64::new(roms);
    // ROMH bank 0: reset → JMP $0800 (RAM is visible in Ultimax below $1000), the
    // EAPI signature at $B800; ROML bank 0 marked so the erase can be seen.
    let mut romh = vec![0xFF; 0x2000];
    romh[..3].copy_from_slice(&[0x4C, 0x00, 0x08]);
    romh[0x1800..0x1804].copy_from_slice(b"eapi");
    romh[0x1FFC] = 0x00;
    romh[0x1FFD] = 0xE0;
    let mut c = crt(
        32,
        true,
        false,
        vec![(0, 0x8000, vec![0x11; 0x2000]), (0, 0xA000, romh)],
    );
    for ch in &mut c.chips {
        ch.kind = ChipKind::Flash;
    }
    plug(&mut m, &c);

    // Stub: setup, copy $B800-$BAFF to $C800, then the calls. Each call stores
    // A/X/Y/P after it returns at $0F00 + 4·n.
    let mut p: Vec<u8> = vec![
        0x78, 0xA2, 0xFF, 0x9A, // SEI; LDX #$FF; TXS
        0xA9, 0x37, 0x85, 0x01, 0xA9, 0x2F, 0x85, 0x00, // $01 = $37, $00 = $2F
        0xA9, 0x00, 0x8D, 0x00, 0xDE, 0xA9, 0x07, 0x8D, 0x02, 0xDE, // bank 0, 16K
        0xA2, 0x00, // LDX #0
        0xBD, 0x00, 0xB8, 0x9D, 0x00, 0xC8, // copy loop
        0xBD, 0x00, 0xB9, 0x9D, 0x00, 0xC9, //
        0xBD, 0x00, 0xBA, 0x9D, 0x00, 0xCA, //
        0xE8, 0xD0, 0xEB, // INX; BNE loop
    ];
    let mut slot = 0u16;
    let mut call = |p: &mut Vec<u8>, addr: u16, a: u8, x: u8, y: u8| {
        let s = 0x0F00 + slot * 4;
        slot += 1;
        p.extend_from_slice(&[0xA9, a, 0xA2, x, 0xA0, y, 0x18]); // LDA/LDX/LDY, CLC
        p.extend_from_slice(&[0x20, addr as u8, (addr >> 8) as u8]);
        for (op, off) in [(0x8D, 0), (0x8E, 1), (0x8C, 2)] {
            p.extend_from_slice(&[op, (s + off) as u8, ((s + off) >> 8) as u8]);
        }
        p.extend_from_slice(&[0x08, 0x68, 0x8D, (s + 3) as u8, ((s + 3) >> 8) as u8]);
    };
    const INIT: u16 = 0xC814;
    let jt = |n: u16| 0xDF80 + 3 * n;
    let (write, erase, setbank, getbank, setptr, setlen, readinc, writeinc) =
        (jt(0), jt(1), jt(2), jt(3), jt(4), jt(5), jt(6), jt(7));
    call(&mut p, INIT, 0, 0, 0); // 0
    call(&mut p, setbank, 1, 0, 0); // 1
    call(&mut p, write, 0x12, 0x00, 0x80); // 2: bank 1 ROML $0000
    call(&mut p, write, 0x34, 0x05, 0xA0); // 3: bank 1 ROMH $0005 ($A000 accepted)
    call(&mut p, write, 0xFF, 0x00, 0x80); // 4: 0 → 1 bits: error
    call(&mut p, setbank, 2, 0, 0); // 5
    call(&mut p, setptr, 0xB0, 0xFF, 0x9F); // 6: llll
    call(&mut p, writeinc, 0x56, 0, 0); // 7: bank 2 ROML $1FFF
    call(&mut p, writeinc, 0x78, 0, 0); // 8: bank 3 ROML $0000
    call(&mut p, getbank, 0, 0, 0); // 9: A = 3
    call(&mut p, setbank, 4, 0, 0); // 10
    call(&mut p, setptr, 0xD0, 0xFF, 0x9F); // 11: lhlh
    call(&mut p, writeinc, 0x01, 0, 0); // 12: bank 4 ROML $1FFF
    call(&mut p, writeinc, 0x02, 0, 0); // 13: bank 4 ROMH $0000
    call(&mut p, setptr, 0xD0, 0xFF, 0xBF); // 14
    call(&mut p, writeinc, 0x03, 0, 0); // 15: bank 4 ROMH $1FFF
    call(&mut p, writeinc, 0x04, 0, 0); // 16: bank 5 ROML $0000
    call(&mut p, setptr, 0xD4, 0xFF, 0xBF); // 17: hhhh
    call(&mut p, writeinc, 0x05, 0, 0); // 18: bank 5 ROMH $1FFF
    call(&mut p, writeinc, 0x06, 0, 0); // 19: bank 6 ROMH $0000
    call(&mut p, setbank, 2, 0, 0); // 20
    call(&mut p, setptr, 0xB0, 0xFF, 0x9F); // 21
    call(&mut p, setlen, 0x00, 0x01, 0x00); // 22: one byte
    call(&mut p, readinc, 0, 0, 0); // 23: $56, no EOF
    call(&mut p, readinc, 0, 0, 0); // 24: $78 from bank 3, EOF
    call(&mut p, erase, 0, 0x55, 0x80); // 25: ROML banks 0-7
    p.extend_from_slice(&[0x4C, 0, 0]);
    let end = 0x0800 + p.len() as u16 - 3;
    let n = p.len();
    p[n - 2] = end as u8;
    p[n - 1] = (end >> 8) as u8;
    m.bus.ram[0x0800..0x0800 + p.len()].copy_from_slice(&p);

    m.run_cycles(1_500_000); // the sector erase takes 1 s
    assert!((end..=end + 2).contains(&m.cpu.pc), "stub finished");
    let r = |n: usize| {
        let a = 0x0F00 + 4 * n;
        let v = &m.bus.ram[a..a + 4];
        (v[0], v[1], v[2], v[3])
    };
    const C: u8 = 0x01;
    // Init: A device, X manufacturer, Y banks, C clear.
    assert_eq!((r(0).0, r(0).1, r(0).2, r(0).3 & C), (0xA4, 0x01, 0x40, 0));
    // Writes: registers kept, C = error.
    assert_eq!(r(2), (0x12, 0x00, 0x80, r(2).3 & !C), "{:02X?}", r(2));
    assert_eq!(r(3).3 & C, 0);
    assert_eq!((r(4).0, r(4).3 & C), (0xFF, C), "0 → 1 must fail");
    assert_eq!(r(9).0, 3, "llll wrapped into bank 3");
    assert_eq!((r(23).0, r(23).3 & C), (0x56, 0));
    assert_eq!((r(24).0, r(24).3 & C), (0x78, C), "EOF after the length");
    assert_eq!((r(25).0, r(25).2, r(25).3 & C), (0, 0x80, 0), "erase ok");

    let out = m.bus.cart.as_ref().unwrap().to_crt().unwrap();
    let chip = |bank: u16, load: u16| {
        out.chips
            .iter()
            .find(|c| c.bank == bank && c.load == load)
            .map(|c| c.data.clone())
            .unwrap_or_else(|| vec![0xFF; 0x2000])
    };
    // The erase cleared ROML banks 0-7.
    for b in 0..8 {
        assert!(chip(b, 0x8000).iter().all(|&v| v == 0xFF), "bank {b}");
    }
    assert_eq!(chip(1, 0xA000)[5], 0x34);
    assert_eq!(chip(4, 0xA000)[0], 0x02);
    assert_eq!(chip(4, 0xA000)[0x1FFF], 0x03);
    assert_eq!(chip(5, 0xA000)[0x1FFF], 0x05);
    assert_eq!(chip(6, 0xA000)[0], 0x06);
    // The injected driver is in the image at $B800.
    assert_eq!(
        &chip(0, 0xA000)[0x1800..0x1800 + EAPI_DRIVER.len()],
        EAPI_DRIVER
    );
}

/// The driver is only injected into a blank EasyAPI area.
#[test]
fn easyflash_eapi_injection_only_when_blank() {
    let mut romh = vec![0xFF; 0x2000];
    romh[0x1800..0x1804].copy_from_slice(b"eapi");
    romh[0x1810] = 0x42; // someone else's driver
    let mut c = crt(32, true, false, vec![(0, 0xA000, romh)]);
    c.chips[0].kind = ChipKind::Flash;
    let cart = Cartridge::from_crt(&c).unwrap();
    let out = cart.to_crt().unwrap();
    let d = &out.chips.iter().find(|c| c.load == 0xA000).unwrap().data;
    assert_eq!(d[0x1810], 0x42);
    assert_eq!(d[0x1804], 0xFF);
}

/// 8K bank `b` filled with `b`, no CBM80 signature (BASIC boots), and in bank 0 a
/// freeze handler at $1F00 behind the NMI vector at $1FFA: it marks $0334 and jumps
/// to $0340 in RAM (the test puts the acknowledge + RTI there; Ultimax mode only has
/// RAM below $1000).
fn freeze_bank(b: u8) -> Vec<u8> {
    freeze_bank_filled(b, b)
}

fn freeze_bank_filled(b: u8, fill: u8) -> Vec<u8> {
    let mut r = vec![fill; 0x2000];
    if b == 0 {
        // LDA #$AA; STA $0334; TSX; STX $0335; JMP $0340
        r[0x1F00..0x1F0C].copy_from_slice(&[
            0xA9, 0xAA, 0x8D, 0x34, 0x03, 0xBA, 0x8E, 0x35, 0x03, 0x4C, 0x40, 0x03,
        ]);
        r[0x1FFA..0x1FFC].copy_from_slice(&[0x00, 0xFF]);
    }
    r
}

/// Freeze a running machine, acknowledge from RAM with `ack` (address, value) and
/// check that BASIC carries on.
fn freeze_and_resume(m: &mut C64, ack: (u16, u8), basic: bool) {
    use badline_core::machine::Machine;
    // 10 A=A+1:GOTO10 – the interpreter runs in BASIC ROM, which is gone in Ultimax
    // mode: the freeze mapping must wait until the CPU has taken the NMI.
    let prg = [
        0x0F, 0x08, 0x0A, 0x00, 0x41, 0xB2, 0x41, 0xAA, 0x31, 0x3A, 0x89, 0x31, 0x30, 0x00, 0x00,
        0x00,
    ];
    m.load(0x0801, &prg);
    m.bus.ram[0x2D] = 0x11;
    m.bus.ram[0x2E] = 0x08;
    if basic {
        m.bus.ram[0x277..0x27B].copy_from_slice(b"RUN\r");
        m.bus.ram[0xC6] = 4;
    }
    m.run_cycles(500_000);
    // Variable A after the program: name (2 bytes), then the float.
    let counter = |m: &C64| m.bus.ram[0x0813..0x0818].to_vec();
    let before = counter(m);
    // LDA #ack; STA ack.addr; RTI
    let [lo, hi] = ack.0.to_le_bytes();
    m.load(0x0340, &[0xA9, ack.1, 0x8D, lo, hi, 0x40]);
    assert!(m.bus.freeze_cart());
    m.run_cycles(2_000);
    assert_eq!(m.bus.ram[0x0334], 0xAA, "freeze handler did not run");
    // The interrupt frame holds the interrupted PC and an NMI status (B clear).
    let sp = m.bus.ram[0x0335] as usize;
    let pc = u16::from_le_bytes([m.bus.ram[0x100 + sp + 2], m.bus.ram[0x100 + sp + 3]]);
    assert!(
        !(0x0100..0xA000).contains(&pc),
        "interrupted PC ${pc:04X} is not in ROM or CHRGET"
    );
    assert_eq!(
        m.bus.ram[0x100 + sp + 1] & 0x10,
        0,
        "B set: the CPU ran into cartridge bytes before taking the NMI"
    );
    assert!(!m.bus.cart.as_ref().unwrap().nmi, "NMI still pulled");
    let jiffy = m.bus.ram[0xA2];
    m.run_cycles(100_000);
    assert_ne!(m.bus.ram[0xA2], jiffy, "machine did not resume");
    if basic {
        assert_ne!(counter(m), before, "the BASIC loop does not count");
    }
    // KERNAL ROM is back at $E000.
    assert_eq!(m.peek(0xFFFC), 0xE2);
}

#[test]
fn action_replay_banks_ram_and_freeze() {
    use badline_core::machine::Machine;
    let Some(roms) = load_roms() else { return };
    let mut m = C64::new(roms);
    let chips = (0..4).map(|b| (b, 0x8000, freeze_bank(b as u8))).collect();
    plug(&mut m, &crt(1, false, true, chips));
    m.run_cycles(3_000_000);
    // 8K mode, bank 0; I/O2 shows the bank's last page.
    assert_eq!(m.peek(0x8000), 0);
    assert_eq!(m.peek(0xDF00), 0xA9);
    m.poke(0xDE00, 0x18); // bank 3
    assert_eq!(m.peek(0x8000), 3);
    assert_eq!(m.peek(0xDF00), 3);
    // RAM at ROML and I/O2 (8K, one bank): writes in I/O2 land in RAM $1F00.
    m.poke(0xDE00, 0x20);
    m.poke(0xDF10, 0x5A);
    assert_eq!(m.peek(0x9F10), 0x5A);
    // The register sits in all of I/O1; bank bit 7 does not exist.
    m.poke(0xDE80, 0x88);
    assert_eq!(m.peek(0x8000), 1);
    m.poke(0xDE00, 0x00);
    assert_eq!(m.peek(0x8000), 0);
    freeze_and_resume(&mut m, (0xDE00, 0x40), true);
    assert_eq!(m.peek(0x8000), 0, "8K mode after the acknowledge");
}

#[test]
fn final_cartridge_3_register_and_freeze() {
    use badline_core::machine::Machine;
    let Some(roms) = load_roms() else { return };
    let mut m = C64::new(roms);
    // 16K banks: ROML part filled with b, ROMH part with $10 + b and the freeze
    // handler (Ultimax shows ROMH at $E000).
    let chips = (0..4u16)
        .map(|b| {
            let mut d = vec![b as u8; 0x2000];
            d[0x1F00] = 0xA9;
            d.extend(freeze_bank_filled(b as u8, 0x10 + b as u8));
            (b, 0x8000, d)
        })
        .collect();
    plug(&mut m, &crt(3, false, false, chips));
    m.run_cycles(3_000_000);
    // 16K mode, bank 0 (no CBM80: BASIC ROM is hidden, but the KERNAL boots).
    assert_eq!(m.peek(0x8000), 0);
    assert_eq!(m.peek(0xA000), 0x10);
    // I/O1/I/O2 show the last two pages of ROML.
    assert_eq!(m.peek(0xDF00), 0xA9);
    m.poke(0xDFFF, 0x42); // bank 2, 16K, NMI released
    assert_eq!(
        (m.peek(0x8000), m.peek(0xA000), m.peek(0xDE00)),
        (2, 0x12, 2)
    );
    // Lines high: cartridge off, I/O still shows the ROM (its fast loader runs there).
    m.poke(0xDFFF, 0x71);
    assert_eq!(m.peek(0xA000), m.bus.roms.basic[0]);
    assert_eq!(m.peek(0xDE00), 1);
    // Hidden: the register ignores writes until reset.
    m.poke(0xDFFF, 0xF0);
    m.poke(0xDFFF, 0x40);
    assert_eq!(
        m.peek(0x8000),
        m.bus.ram[0x8000],
        "hidden register changed the lines"
    );
    // Freeze reaches the hidden cartridge; the handler releases NMI with bit 6.
    // (No BASIC here: the 16K mode at power-on hid it from the KERNAL's cold start.)
    freeze_and_resume(&mut m, (0xDFFF, 0x70), false);
    assert!(m.bus.cart.as_ref().unwrap().can_freeze());
}

#[test]
fn freeze_needs_a_freeze_cartridge() {
    let Some(roms) = load_roms() else { return };
    let mut m = C64::new(roms);
    assert!(!m.bus.freeze_cart());
    plug(
        &mut m,
        &crt(0, false, true, vec![(0, 0x8000, rom8k(&MARK, 0xEA))]),
    );
    assert!(!m.bus.freeze_cart());
}
