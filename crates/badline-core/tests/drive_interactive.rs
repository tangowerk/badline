//! VICE `drive/` tests the test list marks as interactive, with the interaction
//! scripted: disk changes (diskchange/pollwp), a write-protected image
//! (writeprotect), the LED brightness over time (pwm), a freezer-style pause of the
//! C64 (interrupts/watchdog). Needs ROMs and `cargo xtask fetch`; skipped otherwise.

mod common;

use badline_core::c64::C64;
use badline_core::drive::MechConfig;
use badline_core::media::Disk;
use common::{load_dos_rom, load_roms, repo_dir};

fn read(rel: &str) -> Option<Vec<u8>> {
    let p = repo_dir().join("testdata/testprogs/drive").join(rel);
    match std::fs::read(&p) {
        Ok(d) => Some(d),
        Err(_) => {
            eprintln!("SKIPPED: {} missing (cargo xtask fetch)", p.display());
            None
        }
    }
}

/// Booted C64 with a true 1541 (ideal mechanics), `disk` in the drive since power-on,
/// `prg` loaded and RUN typed.
fn start(prg: &[u8], disk: Option<Disk>) -> Option<C64> {
    let (roms, dos) = (load_roms()?, load_dos_rom()?);
    let mut m = C64::new(roms);
    m.set_drive(8, Some(dos));
    m.set_drive_config(8, MechConfig::ideal());
    m.attach_disk(8, disk);
    assert!(m.run_until_ready(5_000_000));
    m.load_prg(prg).unwrap();
    m.type_text_buffered("RUN\n", 1_000_000);
    Some(m)
}

fn screen(m: &C64) -> String {
    m.screen_text()
        .iter()
        .map(|l| l.trim_end())
        .filter(|l| !l.is_empty())
        .collect::<Vec<_>>()
        .join("\n")
}

/// pollwp: the drive reports VIA2 PB4 (write-protect light barrier), the C64 prints
/// every transition with the time the previous state lasted (CIA1 ticks). A disk
/// change must show the jacket blocking the barrier on the way out and in, each for
/// at least $20000 ticks (readme: faster is hardly possible by hand); a protected
/// disk keeps it blocked.
#[test]
fn diskchange_pollwp() {
    let (Some(prg), Some(d1), Some(d2)) = (
        read("diskchange/pollwp.prg"),
        read("diskchange/disk1.d64"),
        read("diskchange/disk2.d64"),
    ) else {
        return;
    };
    let disk = |img: &[u8], wp: bool| {
        let mut d = Disk::from_image(img).unwrap();
        d.write_protect = wp;
        Some(d)
    };
    let Some(mut m) = start(&prg, disk(&d1, false)) else {
        return;
    };
    m.run_cycles(3_000_000);
    m.insert_disk(8, disk(&d2, false)); // change: out (blocked), empty, in (blocked)
    m.run_cycles(3_000_000);
    m.insert_disk(8, None); // eject
    m.run_cycles(2_000_000);
    m.insert_disk(8, disk(&d1, true)); // protected disk in: stays blocked
    m.run_cycles(2_000_000);
    m.insert_disk(8, None); // and out again
    m.run_cycles(2_000_000);
    let text = screen(&m);
    let lines: Vec<(bool, Option<u32>)> = text
        .lines()
        .filter_map(|l| {
            let rest = l.strip_prefix("WRITE-PROTECT IS ")?;
            let on = rest.starts_with("ON");
            let t = rest[3..].trim();
            Some((on, u32::from_str_radix(t, 16).ok()))
        })
        .collect();
    let states: Vec<bool> = lines.iter().map(|l| l.0).collect();
    #[rustfmt::skip]
    let want = [
        false, // disk1 in
        true, false, true, // change: jacket out, empty, jacket in
        false, // disk2 in
        true, // eject: jacket out
        false, // empty
        true, // protected disk: jacket in, then the covered notch
        false, // eject: empty
    ];
    assert_eq!(states, want, "{text}");
    for (i, &(on, t)) in lines.iter().enumerate() {
        // Jacket phases and the empty gap of the change have defined lengths.
        if (on && i != 7) || i == 2 {
            let t = t.unwrap();
            assert!(
                (0x2_0000..0x4_0000).contains(&t),
                "line {i}: {t:#x}\n{text}"
            );
        }
    }
}

/// writeprotect: drive code writes track 18 through the VIAs (no DOS, so no error
/// from the sensor) – a write-protected disk must stay untouched. Control run without
/// protection: the track is overwritten.
#[test]
fn writeprotect_blocks_raw_writes() {
    let (Some(prg), Some(img)) = (
        read("writeprotect/writer.prg"),
        read("writeprotect/writer.d64"),
    ) else {
        return;
    };
    for wp in [true, false] {
        let mut d = Disk::from_image(&img).unwrap();
        d.write_protect = wp;
        let before = d.tracks[34].flux.clone();
        let Some(mut m) = start(&prg, Some(d)) else {
            return;
        };
        m.run_cycles(10_000_000);
        let drive = m.drive(8).unwrap();
        // The drive code has finished (motor and LED off, back in the DOS).
        assert!(!drive.motor() && drive.cpu.pc >= 0xC000, "wp={wp}");
        let d = m.disk_mut(8).unwrap();
        let unchanged = d.tracks[34].flux == before;
        assert_eq!(unchanged, wp, "wp={wp}");
        assert_eq!(d.dirty, !wp, "wp={wp}");
    }
}

/// pwm: a drive IRQ job dims the LED by PWM (16-slot patterns, one level per 256
/// IRQs), fading 2/16 → 16/16 → 2/16 over ~2.8 s per ramp. Duty measured with
/// `DriveBus::led_cycles` per 176k-cycle window (about one level), in 1/160.
#[test]
fn pwm_led_fades() {
    let Some(prg) = read("pwm/pwm.prg") else {
        return;
    };
    let Some(mut m) = start(&prg, None) else {
        return;
    };
    m.run_cycles(8_000_000); // the job starts after the DOS gave up on the empty drive
    let sample = |m: &mut C64| {
        m.sync_drives();
        let d = m.drive(8).unwrap();
        (d.bus.led_cycles, d.cpu.cycles)
    };
    let mut last = sample(&mut m);
    let mut duty = Vec::new();
    for _ in 0..40 {
        m.run_cycles(176_000);
        let now = sample(&mut m);
        duty.push((now.0 - last.0) * 160 / (now.1 - last.1));
        last = now;
    }
    let (lo, hi) = (*duty.iter().min().unwrap(), *duty.iter().max().unwrap());
    assert!(lo <= 25 && hi >= 155, "{duty:?}");
    // Smooth: one level (10/160) per window, a bit more where a window holds a turn.
    assert!(
        duty.windows(2).all(|w| w[0].abs_diff(w[1]) <= 13),
        "{duty:?}"
    );
    let turns = duty
        .windows(3)
        .filter(|w| (w[1] > w[0]) != (w[2] > w[1]))
        .count();
    assert!(turns >= 2, "{duty:?}");
}

/// watchdog: the drive's VIA2 timer IRQ resets the drive unless the C64 keeps polling
/// it. A freezer stops the C64 (NMI) while the drive runs on – stand-in: an NMI
/// handler that busy-waits without touching the bus. A pause shorter than the timer
/// ($8000 cycles) is survived; a longer one resets the drive and the C64 side hangs
/// (real behaviour per the test's readme).
#[test]
fn interrupts_watchdog_freeze() {
    let Some(prg) = read("interrupts/watchdog.prg") else {
        return;
    };
    let Some(mut m) = start(&prg, None) else {
        return;
    };
    let limit = m.cpu.cycles + 15_000_000;
    while m.bus.ram[0x400] != 0x23 && m.cpu.cycles < limit {
        m.run_cycles(10_000);
    }
    assert_eq!(m.bus.ram[0x400], 0x23, "{}", screen(&m));
    // NMI handler: `outer` × 256 × 5 cycles of busy wait, registers preserved.
    #[rustfmt::skip]
    let stub = |outer: u8| [
        0x48, 0x8A, 0x48, // pha txa pha
        0xA9, outer, 0x85, 0xFB, // lda #outer sta $fb
        0xA2, 0x00, 0xCA, 0xD0, 0xFD, // ldx #0, dex bne
        0xC6, 0xFB, 0xD0, 0xF7, // dec $fb bne
        0x68, 0xAA, 0x68, 0x40, // pla tax pla rti
    ];
    m.bus.ram[0x318] = 0x00;
    m.bus.ram[0x319] = 0xC0;
    let counting = |m: &mut C64| {
        let a = m.bus.ram[0x500];
        m.run_cycles(300_000);
        m.bus.ram[0x500] != a && m.bus.ram[0x400] == 0x23
    };
    assert!(counting(&mut m), "not polling before the freeze");
    for (outer, survives) in [(8u8, true), (255, false)] {
        let s = stub(outer);
        m.bus.ram[0xC000..0xC000 + s.len()].copy_from_slice(&s);
        m.bus.input.restore = true;
        m.run_cycles(100);
        m.bus.input.restore = false;
        m.run_cycles(400_000);
        let alive = counting(&mut m);
        let drive_pc = m.drive(8).unwrap().cpu.pc;
        assert_eq!(alive, survives, "freeze ×{outer}: drive PC ${drive_pc:04X}");
        if !survives {
            assert!(drive_pc >= 0xC000, "drive not reset: PC ${drive_pc:04X}");
        }
    }
}
