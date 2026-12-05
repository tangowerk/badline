//! Modem (#77) with the stock KERNAL/BASIC: user port RS-232 through `OPEN 2,2`
//! and a SwiftLink driven by a small NMI handler. The test plays the network side.
//! Needs the C64 ROMs (`badline roms fetch`).

mod common;

use badline_core::c64::C64;
use badline_core::c64::modem::{Interface, ModemEvent};
use badline_core::machine::Machine;
use common::load_roms;

fn boot(iface: Interface) -> Option<C64> {
    let mut m = C64::new(load_roms()?);
    m.set_modem(Some(iface));
    assert!(m.run_until_ready(5_000_000));
    Some(m)
}

/// Run `frames` frames; answer dials with a connection and collect what the C64
/// sent to the remote side.
fn run(m: &mut C64, frames: u32, sent: &mut Vec<u8>, dials: &mut Vec<String>) {
    for _ in 0..frames {
        m.run_cycles(19_656);
        for e in m.modem_events() {
            match e {
                ModemEvent::Dial(d) => {
                    dials.push(d);
                    m.modem_connected(Ok(()));
                }
                ModemEvent::Data(d) => sent.extend(d),
                ModemEvent::Hangup => {}
            }
        }
    }
}

#[test]
fn kernal_rs232_dials_and_receives() {
    let Some(mut m) = boot(Interface::Userport) else {
        return;
    };
    // 1200 baud, 8N1, 3-line handshake; echo off first (the KERNAL loses
    // characters received while it sends at 1200 baud).
    let prog = "10 OPEN2,2,0,CHR$(8):PRINT#2,\"ATE0\";CHR$(13);\n\
                15 FORI=1TO500:NEXT:PRINT#2,\"ATDT HOST:23\";CHR$(13);\n\
                20 GET#2,A$:IFA$<>\"\"THENPRINTA$;\n\
                30 IFA$<>\"!\"THEN20\n\
                40 PRINT#2,\"BYE\";\n\
                50 GOTO50\n\
                RUN\n";
    assert!(m.type_text_buffered(prog, 2_000_000));
    let (mut sent, mut dials) = (Vec::new(), Vec::new());
    run(&mut m, 300, &mut sent, &mut dials);
    assert_eq!(dials, vec!["host:23".to_string()]);
    m.modem_receive(b"HELLO C64!");
    run(&mut m, 200, &mut sent, &mut dials);
    let screen = m.screen_text().join("\n");
    assert!(m.screen_contains("CONNECT 1200"), "{screen}");
    assert!(m.screen_contains("HELLO C64!"), "{screen}");
    assert_eq!(String::from_utf8_lossy(&sent), "BYE", "{screen}");
    assert_eq!(m.modem().unwrap().baud, 1200);
}

#[test]
fn swiftlink_nmi_driver() {
    let Some(mut m) = boot(Interface::SwiftLinkDe) else {
        return;
    };
    // $C000: NMI vector → handler, ACIA 38400 8N1, DTR + receive IRQ, send "ATI\r",
    // the handler appends received bytes to $C101.. (count in $C100).
    #[rustfmt::skip]
    let code: [u8; 0x55] = [
        0x78,                   // C000 SEI
        0xA9, 0x35, 0x8D, 0x18, 0x03, // LDA #<nmi, STA $0318
        0xA9, 0xC0, 0x8D, 0x19, 0x03, // LDA #>nmi, STA $0319
        0xA9, 0x1F, 0x8D, 0x03, 0xDE, // control: 19200 × 2, 8N1
        0xA9, 0x09, 0x8D, 0x02, 0xDE, // command: DTR, RX IRQ, no TX IRQ
        0xA9, 0x00, 0x8D, 0x00, 0xC1, // count = 0
        0x58,                   // C01A CLI
        0xA2, 0x00,             // C01B LDX #0
        0xBD, 0x50, 0xC0,       // C01D send: LDA msg,X
        0xF0, 0x10,             // C020 BEQ wait
        0xAD, 0x01, 0xDE,       // C022 tx: LDA $DE01
        0x29, 0x10,             // AND #TDRE
        0xF0, 0xF9,             // BEQ tx
        0xBD, 0x50, 0xC0,       // C029 LDA msg,X
        0x8D, 0x00, 0xDE,       // STA $DE00
        0xE8,                   // C02F INX
        0xD0, 0xEB,             // C030 BNE send
        0x4C, 0x32, 0xC0,       // C032 wait: JMP wait
        0x48, 0x98, 0x48,       // C035 nmi: PHA, TYA, PHA
        0xAD, 0x01, 0xDE,       // LDA $DE01
        0x29, 0x08,             // AND #RDRF
        0xF0, 0x0C,             // BEQ out
        0xAC, 0x00, 0xC1,       // C03F LDY $C100
        0xAD, 0x00, 0xDE,       // LDA $DE00
        0x99, 0x01, 0xC1,       // STA $C101,Y
        0xEE, 0x00, 0xC1,       // INC $C100
        0x68, 0xA8, 0x68, 0x40, // C04B out: PLA, TAY, PLA, RTI
        0x00,                   // C04F
        b'A', b'T', b'I', 13, 0, // C050 msg
    ];
    for (i, b) in code.iter().enumerate() {
        m.poke(0xC000 + i as u16, *b);
    }
    assert!(m.type_text_buffered("SYS49152\n", 2_000_000));
    let (mut sent, mut dials) = (Vec::new(), Vec::new());
    run(&mut m, 50, &mut sent, &mut dials);
    let n = m.peek(0xC100) as u16;
    let got: Vec<u8> = (0..n).map(|i| m.peek(0xC101 + i)).collect();
    assert_eq!(
        String::from_utf8_lossy(&got),
        "ATI\r\r\nbadline modem\r\nOK\r\n"
    );
}
