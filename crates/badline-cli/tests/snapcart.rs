//! Snapshot cartridge (#58): a running BASIC program exported as an EasyFlash CRT
//! must come back on a fresh machine with the same RAM, CPU registers and chip
//! registers, and keep running. Needs ROMs, else SKIPPED.

use std::path::PathBuf;

use badline_cli::{roms, snapcart};
use badline_core::c64::C64;
use badline_core::c64::cart::Cartridge;
use badline_core::media::crt::Crt;

fn roms() -> Option<badline_core::c64::roms::Roms> {
    let dir = std::env::var_os("BADLINE_ROMS")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../roms"));
    match roms::load(&dir) {
        Ok(r) => Some(r),
        Err(_) => {
            eprintln!("SKIPPED: ROMs not found in {}", dir.display());
            None
        }
    }
}

#[test]
fn snapshot_cart_restores_the_machine() {
    let Some(r) = roms() else { return };
    let mut a = C64::new(r.clone());
    a.run_cycles(3_000_000);
    assert!(a.type_text(
        "10 POKE 53280,A AND 15:A=A+1:POKE 49152,A AND 255:PRINT A;:GOTO 10\rRUN\r",
        20_000_000
    ));
    a.run_cycles(2_000_000);
    snapcart::settle(&mut a);
    let crt = snapcart::build(&a, "test").unwrap();

    let mut b = C64::new(r);
    let cart = Cartridge::from_crt(&Crt::parse(&crt).unwrap()).unwrap();
    b.bus.set_cartridge(Some(cart));
    // Until the program's PC comes back with the cartridge gone.
    let mut n = 0u64;
    loop {
        b.tick();
        n += 1;
        assert!(n < 5_000_000, "never got back to ${:04X}", a.cpu.pc);
        if b.cpu.at_instruction_boundary() && b.cpu.pc == a.cpu.pc && n > 100_000 {
            break;
        }
    }
    eprintln!("restored after {n} cycles");
    let (ca, cb) = (&a.cpu, &b.cpu);
    assert_eq!(
        (ca.a, ca.x, ca.y, ca.s, ca.p & 0xCF),
        (cb.a, cb.x, cb.y, cb.s, cb.p & 0xCF)
    );
    let s = a.cpu.s as usize;
    let bad: Vec<String> = (2..0x10000usize)
        .filter(|&addr| !(0x100 + s - 22..=0x100 + s).contains(&addr))
        .filter(|&addr| a.bus.ram[addr] != b.bus.ram[addr])
        .map(|addr| {
            format!(
                "${addr:04X}: {:02X}/{:02X}",
                a.bus.ram[addr], b.bus.ram[addr]
            )
        })
        .collect();
    assert!(
        bad.is_empty(),
        "{} RAM bytes differ: {:?}",
        bad.len(),
        &bad[..bad.len().min(40)]
    );
    assert_eq!(a.bus.color[..], b.bus.color[..]);
    assert_eq!(a.bus.vic.regs[..0x19], b.bus.vic.regs[..0x19]);
    assert_eq!(a.bus.vic.regs[0x20..0x2F], b.bus.vic.regs[0x20..0x2F]);
    assert_eq!(a.bus.sid.regs(), b.bus.sid.regs());
    assert_eq!(
        (a.bus.port.ddr, a.bus.port.data),
        (b.bus.port.ddr, b.bus.port.data)
    );
    for (x, y) in [(&a.bus.cia1, &b.bus.cia1), (&a.bus.cia2, &b.bus.cia2)] {
        assert_eq!(
            (x.pra, x.prb, x.ddra, x.ddrb, x.imr),
            (y.pra, y.prb, y.ddra, y.ddrb, y.imr)
        );
        assert_eq!(
            (x.ta.latch, x.tb.latch, x.ta.cr, x.tb.cr),
            (y.ta.latch, y.tb.latch, y.ta.cr, y.tb.cr)
        );
    }
    // And it keeps running: the counter at $C000 moves on, the screen keeps printing.
    let c = b.bus.ram[0xC000];
    b.run_cycles(2_000_000);
    assert_ne!(b.bus.ram[0xC000], c);
    assert!(b.bus.cart.is_some());
}
