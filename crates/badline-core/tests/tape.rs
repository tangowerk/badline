//! Datasette on the whole machine: KERNAL SAVE to a blank tape, rewind, KERNAL LOAD.

mod common;

use badline_core::c64::C64;
use badline_core::c64::datasette::{Button, TapeConfig};
use badline_core::machine::Machine;
use badline_core::media::tap::Tap;
use common::load_roms;

/// The BASIC editor waits for a key with an empty keyboard buffer.
fn idle(m: &C64) -> bool {
    (0xE5CD..=0xE5D6).contains(&m.cpu.pc) && m.peek(0xC6) == 0
}

/// Run until the editor is idle again (or `secs` emulated seconds passed).
fn run_until_ready(m: &mut C64, secs: u32) -> bool {
    let mut n = 0;
    for _ in 0..secs * 50 {
        m.run_cycles(20_000);
        if idle(m) {
            n += 1;
            if n == 3 {
                return true;
            }
        } else {
            n = 0;
        }
    }
    false
}

/// Run until `text` is on the screen.
fn run_until_screen(m: &mut C64, text: &str, secs: u32) -> bool {
    for _ in 0..secs * 50 {
        m.run_cycles(20_000);
        if m.screen_contains(text) {
            return true;
        }
    }
    false
}

fn dump(m: &C64) -> String {
    format!(
        "{} cycles PC ${:04X} tape {:?} {:.2}s motor {}\n{}",
        m.cpu.cycles,
        m.cpu.pc,
        m.bus.tape.button(),
        m.bus.tape.seconds(),
        m.bus.tape.motor_running(),
        m.screen_text().join("\n")
    )
}

fn booted(cfg: TapeConfig) -> Option<C64> {
    let mut m = C64::new(load_roms()?);
    m.set_tape_config(cfg);
    assert!(run_until_ready(&mut m, 5));
    Some(m)
}

/// SAVE a BASIC line to tape, then NEW + LOAD it back; returns the recorded tape.
fn save_and_load(cfg: TapeConfig) -> Option<Tap> {
    let mut m = booted(cfg)?;
    m.insert_tape(Some(&Tap::blank()));
    assert!(m.type_text_buffered("10 PRINT\"HELLO TAPE\"\nSAVE\"T\"\n", 2_000_000));
    assert!(
        run_until_screen(&mut m, "PRESS RECORD & PLAY ON TAPE", 5),
        "{}",
        dump(&m)
    );
    m.tape_press(Button::Record);
    assert!(run_until_screen(&mut m, "SAVING T", 5), "{}", dump(&m));
    assert!(run_until_ready(&mut m, 60), "{}", dump(&m));
    m.tape_press(Button::Stop);
    let tap = m.tape_image().unwrap();
    assert!(m.bus.tape.modified);

    m.tape_rewind_to_start();
    assert!(m.type_text_buffered("NEW\nLOAD\n", 2_000_000));
    assert!(
        run_until_screen(&mut m, "PRESS PLAY ON TAPE", 5),
        "{}",
        dump(&m)
    );
    m.tape_press(Button::Play);
    assert!(run_until_screen(&mut m, "FOUND T", 30), "{}", dump(&m));
    assert!(run_until_ready(&mut m, 60), "{}", dump(&m));
    m.tape_press(Button::Stop);
    assert!(m.type_text_buffered("LIST\n", 2_000_000));
    assert!(run_until_ready(&mut m, 5));
    assert!(m.screen_contains("10 PRINT\"HELLO TAPE\""), "{}", dump(&m));
    Some(tap)
}

#[test]
fn kernal_save_load_round_trip_ideal() {
    let Some(tap) = save_and_load(TapeConfig::ideal()) else {
        return;
    };
    eprintln!(
        "pulses {} total {:.1}s",
        tap.pulses.len(),
        tap.cycles() as f64 / 985248.0
    );
    // KERNAL format: short/medium/long pulses around $30/$42/$56 (×8 cycles).
    let short = tap
        .pulses
        .iter()
        .filter(|&&p| (0x28 * 8..0x36 * 8).contains(&p))
        .count();
    assert!(
        short > 20_000,
        "{short} short pulses of {}",
        tap.pulses.len()
    );
    // The image survives serialization.
    assert_eq!(
        Tap::parse(&tap.to_bytes()).unwrap().pulses.len(),
        tap.pulses.len()
    );
}

#[test]
fn kernal_save_load_round_trip_with_mechanics() {
    save_and_load(TapeConfig::default());
}

/// VICE `tape/tap204060` (once variants): writes a long pause, then pulses of known
/// length by toggling the write line with exact cycle counts.
fn tap204060(name: &str) -> Option<Vec<u32>> {
    let path = common::repo_dir()
        .join("testdata/testprogs/tape/tap204060")
        .join(name);
    let Ok(prg) = std::fs::read(&path) else {
        eprintln!("SKIPPED: {} missing (cargo xtask fetch)", path.display());
        return None;
    };
    let mut m = booted(TapeConfig::ideal())?;
    m.insert_tape(Some(&Tap::blank()));
    m.tape_press(Button::Record);
    m.load_prg(&prg).unwrap();
    assert!(m.type_text_buffered("RUN\n", 2_000_000));
    m.run_cycles(4_000_000);
    m.tape_press(Button::Stop);
    // RECORD is down from the start, so the KERNAL IRQ already runs the motor before
    // the program does: in the inverted variant the first rise of the write line ends
    // a short pulse ahead of the long pause. Start at the pause.
    let p = m.tape_image().unwrap().pulses;
    let pause = p.iter().position(|&x| x > 1_000_000).expect("long pause");
    Some(p[pause..].to_vec())
}

#[test]
fn tap204060_records_exact_pulses() {
    let Some(p) = tap204060("tap204060once.prg") else {
        return;
    };
    eprintln!("{p:?}");
    assert!(p[0] > 1_000_000, "long pause first: {p:?}");
    assert_eq!(p[1..5], [0x20 * 8, 0x40 * 8, 0x60 * 8, 0x40 * 8], "{p:?}");
}

#[test]
fn tap204060_inverted_records_exact_pulses() {
    let Some(p) = tap204060("tap204060invonce.prg") else {
        return;
    };
    eprintln!("{p:?}");
    assert!(p[0] > 1_000_000, "long pause first: {p:?}");
    assert_eq!(p[1..4], [0x30 * 8, 0x50 * 8, 0x50 * 8], "{p:?}");
}
