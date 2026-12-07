//! WiC64 (#61) on the whole machine: an own probe (`wic64/probe.asm`, the WiC64
//! library's handshake order) sends a request over the user port; the test plays
//! the host and answers it.
//! Needs the original ROMs (see `c64_boot.rs`); skipped otherwise.

mod common;

use badline_core::c64::C64;
use badline_core::c64::wic64::{Protocol, Request, Response};
use common::load_roms;

const PROBE: &[u8] = include_bytes!("wic64/probe.prg");

/// Run the probe with `req`; `answer` builds the host's answer. Returns the
/// request the host saw, the header and the data the probe received.
fn run(
    req: &[u8],
    header_len: u8,
    answer: impl Fn(&Request) -> Response,
) -> Option<(Request, Vec<u8>, Vec<u8>)> {
    let mut m = C64::new(load_roms()?);
    assert!(m.run_until_ready(5_000_000));
    m.set_wic64(true);
    m.load_prg(PROBE).unwrap();
    m.bus.ram[0xC400..0xC400 + req.len()].copy_from_slice(req);
    m.bus.ram[0xC0F0] = req.len() as u8;
    m.bus.ram[0xC0F1] = header_len;
    m.bus.ram[0xC0FF] = 0;
    m.cpu.set_pc(0xC000);
    let mut seen = None;
    for _ in 0..2000 {
        m.run_cycles(1000);
        if let Some(r) = m.wic64_pending().cloned() {
            let a = answer(&r);
            m.wic64_respond(r.id, a);
            seen = Some(r);
        }
        if m.bus.ram[0xC0FF] != 0 {
            break;
        }
    }
    assert_eq!(m.bus.ram[0xC0FF], 0xA5, "probe timed out");
    let size = m.bus.ram[0xC0FE] as usize;
    let header = m.bus.ram[0xC200..0xC200 + header_len as usize].to_vec();
    let data = m.bus.ram[0xC300..0xC300 + size].to_vec();
    Some((seen.expect("no request"), header, data))
}

#[test]
fn standard_echo() {
    let Some((r, header, data)) = run(b"R\xfe\x05\x00HELLO", 3, |r| Response {
        status: 0,
        data: r.payload.clone(),
        reported: None,
    }) else {
        return;
    };
    assert_eq!((r.protocol, r.command), (Protocol::Standard, 0xFE));
    assert_eq!(r.payload, b"HELLO");
    assert_eq!(header, [0, 5, 0]);
    assert_eq!(data, b"HELLO");
}

#[test]
fn legacy_header_only() {
    let Some((r, header, data)) = run(b"W\x04\x00\x06", 2, |_| Response {
        status: 0,
        data: b"192.168.1.64".to_vec(),
        reported: None,
    }) else {
        return;
    };
    assert_eq!((r.protocol, r.command), (Protocol::Legacy, 0x06));
    assert!(r.payload.is_empty());
    assert_eq!(header, [0, 12]);
    assert_eq!(data, b"192.168.1.64");
}

#[test]
fn extended_error_without_data() {
    let Some((r, header, data)) = run(b"E\x01\x03\x00\x00\x00abc", 5, |_| Response {
        status: 4,
        data: vec![],
        reported: None,
    }) else {
        return;
    };
    assert_eq!(
        (r.protocol, r.command, &r.payload[..]),
        (Protocol::Extended, 0x01, &b"abc"[..])
    );
    assert_eq!(header, [4, 0, 0, 0, 0]);
    assert!(data.is_empty());
}

#[test]
fn savestate_keeps_a_running_transfer() {
    let Some(roms) = load_roms() else { return };
    let mut m = C64::new(roms);
    assert!(m.run_until_ready(5_000_000));
    m.set_wic64(true);
    m.load_prg(PROBE).unwrap();
    let req = b"R\xfe\x02\x00ok";
    m.bus.ram[0xC400..0xC400 + req.len()].copy_from_slice(req);
    m.bus.ram[0xC0F0] = req.len() as u8;
    m.bus.ram[0xC0F1] = 3;
    m.bus.ram[0xC0FF] = 0;
    m.cpu.set_pc(0xC000);
    while m.wic64_pending().is_none() {
        m.run_cycles(1000);
    }
    let mut b = C64::from_state(&m.save_state()).unwrap();
    for c in [&mut m, &mut b] {
        let id = c.wic64_pending().unwrap().id;
        c.wic64_respond(
            id,
            Response {
                status: 0,
                data: b"ok".to_vec(),
                reported: None,
            },
        );
        c.run_cycles(200_000);
        assert_eq!(c.bus.ram[0xC0FF], 0xA5);
        assert_eq!(&c.bus.ram[0xC300..0xC302], b"ok");
    }
    assert_eq!(m.save_state(), b.save_state());
}
