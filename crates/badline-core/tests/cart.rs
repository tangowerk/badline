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
