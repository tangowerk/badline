//! Asset ripper (#92): music rips replay like the original, graphics are found.

mod common;

use badline_core::c64::psid::SidTune;
use badline_core::c64::rip::{self, RipOptions};
use badline_core::c64::{C64, Roms};
use badline_core::state::Blank;

fn booted(roms: &Roms) -> C64 {
    let mut m = C64::new(roms.clone());
    assert!(m.run_until_ready(10_000_000), "no READY.");
    m
}

/// Share of play calls (after the rip point) whose SID writes are identical.
fn replay_match(roms: &Roms, orig: &C64, r: &rip::SidRip, calls: usize) -> (usize, usize) {
    // The original from the rip point on: calls after the ones pass 2 saw.
    let frames = (calls as f64 / r.calls_per_frame).ceil() as u32 + 4;
    let seen = r.calls.len();
    let want = rip::play_calls(
        orig,
        r.play,
        (seen as f64 / r.calls_per_frame) as u32 + 2 + frames,
    );
    let want = &want[seen.min(want.len())..];
    let tune = SidTune::parse(&r.psid).expect("ripped PSID parses");
    let mut m = booted(roms);
    m.set_sid_model(orig.bus.sid.model());
    m.start_sid_tune(&tune, 1).expect("driver");
    let got = rip::play_calls(&m, r.play, frames);
    let n = calls.min(want.len()).min(got.len());
    let same = (0..n).filter(|&i| want[i] == got[i]).count();
    (same, n)
}

#[test]
fn ripped_hvsc_tunes_replay_identically() {
    let Some(roms) = common::load_roms() else {
        return;
    };
    let dir = common::repo_dir().join("testdata/hvsc");
    let Ok(rd) = std::fs::read_dir(&dir) else {
        eprintln!("SKIPPED: {} missing", dir.display());
        return;
    };
    let mut files: Vec<_> = rd
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|e| e == "sid"))
        .collect();
    files.sort();
    let mut bad = Vec::new();
    for f in files {
        let tune = SidTune::parse(&std::fs::read(&f).unwrap()).unwrap();
        if tune.rsid || tune.ntsc_only() {
            continue;
        }
        let mut m = booted(&roms);
        m.start_sid_tune(&tune, 0).unwrap();
        m.run_cycles(3 * 985_248);
        let opts = RipOptions {
            frames: std::env::var("BADLINE_RIP_FRAMES")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(100),
            ..RipOptions::default()
        };
        let r = rip::rip(&m, &opts);
        let name = f.file_name().unwrap().to_string_lossy().to_string();
        let Some(s) = &r.sid else {
            bad.push(format!("{name}: no rip ({:?})", r.sid_error));
            continue;
        };
        if s.play != tune.play {
            bad.push(format!(
                "{name}: play ${:04X}, file says ${:04X}",
                s.play, tune.play
            ));
            continue;
        }
        let (same, n) = replay_match(&roms, &m, s, 200);
        eprintln!(
            "{name}: {} – replay {same}/{n}",
            r.summary().trim().replace('\n', "; ")
        );
        // Players that read timers, the raster or OSC3 may drift with another driver.
        let strict = s.io_reads.is_empty();
        if n < 100 || (strict && same * 100 < n * 95) {
            bad.push(format!("{name}: replay {same}/{n}"));
        }
    }
    assert!(bad.is_empty(), "{bad:#?}");
}

/// A machine without ROMs running `code` at $C000 (I/O and RAM everywhere else).
fn bare_c64() -> C64 {
    let mut m = C64::new(Roms::blank());
    m.run_cycles(20);
    // $01 = $35: RAM at $A000/$E000, I/O at $D000.
    use badline_core::machine::Machine;
    m.poke(0x00, 0x2F);
    m.poke(0x01, 0x35);
    m
}

#[test]
fn rips_bitmap_and_sprites() {
    use badline_core::machine::Machine;
    let mut m = bare_c64();
    for i in 0..8000u16 {
        m.poke(0x2000 + i, (i * 7) as u8);
    }
    for i in 0..1000u16 {
        m.poke(0x0400 + i, i as u8);
        m.poke(0xD800 + i, (i & 15) as u8);
    }
    for i in 0..63u16 {
        m.poke(0x3000 + i, i as u8 | 0x81);
        m.poke(0x3040 + i, 0x55);
    }
    m.poke(0x07F8, 0xC0);
    m.poke(0x07F9, 0xC1);
    for (r, v) in [
        (0x11, 0x3B),
        (0x16, 0x18),
        (0x18, 0x18),
        (0x20, 0x06),
        (0x21, 0x02),
        (0x15, 0x03),
        (0x1C, 0x02),
        (0x01, 100),
        (0x03, 160),
        (0x27, 0x07),
        (0x28, 0x05),
        (0x25, 0x01),
        (0x26, 0x0B),
    ] {
        m.poke(0xD000 + r, v);
    }
    m.load(0xC000, &[0x4C, 0x00, 0xC0]);
    m.cpu.set_pc(0xC000);
    let r = rip::rip(
        &m,
        &RipOptions {
            frames: 3,
            ..RipOptions::default()
        },
    );
    assert!(r.charsets.is_empty(), "{}", r.summary());
    assert_eq!(r.bitmaps.len(), 1, "{}", r.summary());
    let b = &r.bitmaps[0];
    assert_eq!(
        (b.bitmap_addr, b.screen_addr, b.multicolor),
        (0x2000, 0x0400, true)
    );
    assert_eq!(b.bitmap[1234], (1234u16 * 7) as u8);
    assert_eq!(b.screen[999], 999u16 as u8);
    assert_eq!((b.color[17], b.bg, b.border), (1, 2, 6));
    let koala = b.file();
    assert_eq!(koala.len(), 10003);
    assert_eq!(&koala[..2], &[0x00, 0x60]);
    assert_eq!(koala[10002], 2);
    let img = b.image();
    assert_eq!((img.width, img.height), (320, 200));
    // Sprite 0 hires at $3000, sprite 1 multicolor at $3040.
    assert_eq!(
        r.sprites.len(),
        2,
        "{:?}",
        r.sprites.iter().map(|s| s.addr).collect::<Vec<_>>()
    );
    let s0 = r.sprites.iter().find(|s| s.addr == 0x3000).unwrap();
    let s1 = r.sprites.iter().find(|s| s.addr == 0x3040).unwrap();
    assert!(!s0.multicolor && s1.multicolor);
    assert_eq!((s0.color, s1.color, s1.mc), (7, 5, [1, 11]));
    assert_eq!(s0.data[5], 5 | 0x81);
    // 21 lines per frame; the first frame may start inside the sprite.
    assert!((2 * 21..=3 * 21).contains(&s0.lines), "{}", s0.lines);
    // Sprite pixel 0 of row 0: $81 → bit 7 set → color 7.
    assert_eq!(s0.image().pixels[0], 7);
    assert_eq!(rip::sprite_blocks(&r.sprites).len(), 128);
}

#[test]
fn rips_text_charsets_per_split() {
    use badline_core::machine::Machine;
    let mut m = bare_c64();
    for i in 0..2048u16 {
        m.poke(0x3800 + i, (i >> 3) as u8);
    }
    // Text mode, charset $3800 (D018 = $1E); character ROM at $1000 in the lower half
    // via a raster IRQ switching D018 at line $80 and back at line 0.
    let code = [
        0x78, // SEI
        0xA9, 0x14, 0x8D, 0x18, 0xD0, // LDA #$14 STA $D018 (charset ROM $1000)
        0xAD, 0x12, 0xD0, 0xC9, 0x80, 0xD0, 0xF9, // wait raster $80
        0xA9, 0x1E, 0x8D, 0x18, 0xD0, // LDA #$1E STA $D018
        0xAD, 0x12, 0xD0, 0xD0, 0xFB, // wait raster 0
        0x4C, 0x01, 0xC0,
    ];
    m.load(0xC000, &code);
    m.poke(0xD011, 0x1B);
    m.poke(0xD016, 0x08);
    m.cpu.set_pc(0xC000);
    let r = rip::rip(
        &m,
        &RipOptions {
            frames: 3,
            sid: false,
            ..RipOptions::default()
        },
    );
    assert_eq!(r.charsets.len(), 2, "{}", r.summary());
    let ram = r
        .charsets
        .iter()
        .find(|c| c.addr == 0x3800)
        .expect("RAM charset");
    let rom = r
        .charsets
        .iter()
        .find(|c| c.addr == 0x1000)
        .expect("ROM charset");
    assert!(!ram.rom && rom.rom);
    assert_eq!(ram.data[8 * 65], 65);
    assert_eq!(ram.prg().len(), 2050);
    assert_eq!(ram.sheet().width, 256);
}

#[test]
fn finds_the_play_routine_in_a_raster_irq() {
    use badline_core::machine::Machine;
    let mut m = bare_c64();
    // Table at $1000, play at $1100, IRQ handler at $1200, main loop at $C000.
    for i in 0..256u16 {
        m.poke(0x1000 + i, (i ^ 0x5A) as u8);
    }
    let play = [
        0xE6, 0xFB, // INC $FB
        0xA6, 0xFB, // LDX $FB
        0xBD, 0x00, 0x10, // LDA $1000,X
        0x8D, 0x01, 0xD4, // STA $D401
        0x8E, 0x00, 0xD4, // STX $D400
        0x60,
    ];
    m.load(0x1100, &play);
    let irq = [
        0x48, // PHA
        0x20, 0x00, 0x11, // JSR $1100
        0xA9, 0xFF, 0x8D, 0x19, 0xD0, // ack
        0x68, 0x40,
    ];
    m.load(0x1200, &irq);
    m.poke(0xFFFE, 0x00);
    m.poke(0xFFFF, 0x12);
    m.load(0xC000, &[0x20, 0x10, 0xC0, 0x4C, 0x00, 0xC0]);
    m.load(0xC010, &[0x4C, 0x10, 0xC0]); // main loop inside a JSR
    m.poke(0xD011, 0x1B);
    m.poke(0xD012, 0x10);
    m.poke(0xD01A, 0x01);
    m.cpu.set_pc(0xC000);
    m.cpu.p &= !0x04;
    let r = rip::rip(
        &m,
        &RipOptions {
            frames: 20,
            ..RipOptions::default()
        },
    );
    let s = r.sid.as_ref().unwrap_or_else(|| panic!("{}", r.summary()));
    assert_eq!(s.play, 0x1100);
    assert!(
        (s.calls_per_frame - 1.0).abs() < 0.1,
        "{}",
        s.calls_per_frame
    );
    assert!(s.load <= 0x1000 && s.end > 0x110D, "{}", r.summary());
    assert_eq!(s.restored, 1, "only $FB");
    let tune = SidTune::parse(&s.psid).unwrap();
    assert_eq!((tune.play, tune.init, tune.load), (0x1100, s.init, s.load));
    assert!(s.calls.len() >= 19 && s.calls.iter().all(|c| c.len() == 2));
    assert!(s.io_reads.is_empty());
}
