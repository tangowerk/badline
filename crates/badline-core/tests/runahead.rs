//! Run-ahead (#35): the copy shows what the program will show for the current input,
//! so the input lag seen on screen shrinks by the run-ahead frames.

use badline_core::c64::input::JOY_FIRE;
use badline_core::c64::{C64, Roms};
use badline_core::machine::Machine;
use badline_core::state::Blank;

/// Reads fire (port 2) at raster line 250, writes the border colour at line $40 of the
/// next frame: two frames of input lag, like many games.
fn laggy() -> C64 {
    let mut m = C64::new(Roms::blank());
    m.run_cycles(20);
    m.poke(0x00, 0x2F);
    m.poke(0x01, 0x35);
    let code = [
        0x78, // SEI
        0xAD, 0x12, 0xD0, 0xC9, 0xFA, 0xD0, 0xF9, // wait line $FA
        0xAD, 0x00, 0xDC, 0x29, 0x10, 0xD0, 0x04, // fire?
        0xA9, 0x02, 0xD0, 0x02, // LDA #2
        0xA9, 0x00, // LDA #0
        0x85, 0xFB, // STA $FB
        0xAD, 0x12, 0xD0, 0xC9, 0x40, 0xD0, 0xF9, // wait line $40
        0xA5, 0xFB, 0x8D, 0x20, 0xD0, // border = $FB
        0x4C, 0x01, 0xC0,
    ];
    m.load(0xC000, &code);
    m.poke(0xD011, 0x1B);
    m.poke(0xD020, 0x00);
    m.poke(0xD021, 0x06);
    m.cpu.set_pc(0xC000);
    m
}

fn next_frame(m: &mut C64) {
    let f = m.bus.vic.frame;
    while m.bus.vic.frame == f {
        m.tick();
    }
}

/// Raster line 200 of the shown frame has red border pixels.
fn shows_red(fb: &[u8], width: usize) -> bool {
    fb[200 * width..201 * width].iter().any(|&p| p & 15 == 2)
}

/// Frames from pressing fire (at a frame boundary) until a shown frame reacts.
fn latency(ahead: u32) -> u32 {
    let mut m = laggy();
    for _ in 0..3 {
        next_frame(&mut m);
    }
    m.bus.input.joy2 = JOY_FIRE;
    let width = m.bus.vic.timing().fb_width;
    for n in 0..10 {
        let shown = if ahead == 0 {
            m.bus.vic.last_frame.to_vec()
        } else {
            m.run_ahead(ahead).bus.vic.last_frame.to_vec()
        };
        if shows_red(&shown, width) {
            return n;
        }
        next_frame(&mut m);
    }
    panic!("no reaction");
}

#[test]
fn run_ahead_cuts_the_lag_frame_by_frame() {
    let base = latency(0);
    assert_eq!(base, 2, "test program lag");
    assert_eq!(latency(1), 1);
    assert_eq!(latency(2), 0);
}

#[test]
fn run_ahead_leaves_the_machine_alone() {
    let mut m = laggy();
    next_frame(&mut m);
    let before = m.save_state();
    let a = m.run_ahead(3);
    assert_eq!(a.bus.vic.frame, m.bus.vic.frame + 3);
    assert_eq!(m.save_state(), before);
    // The copy runs on exactly like the machine would.
    let mut b = Box::new(m.clone());
    for _ in 0..3 {
        next_frame(&mut b);
    }
    assert_eq!(b.bus.vic.last_frame, a.bus.vic.last_frame);
    assert_eq!(b.bus.ram, a.bus.ram);
}

/// Frames until the laggy program reacts to fire pressed at cycle `at` of a frame,
/// measured like the GUI's automatic run-ahead (#148).
fn measured(at: u64) -> badline_core::c64::lag::Lag {
    use badline_core::c64::lag::{Lag, LagProbe};
    let mut m = laggy();
    for _ in 0..3 {
        next_frame(&mut m);
    }
    let start = m.clone();
    m.run_cycles(at);
    m.bus.input.joy2 = JOY_FIRE;
    let mut probe = LagProbe::new(&start, |c| c.bus.input.joy2 = JOY_FIRE);
    loop {
        next_frame(&mut m);
        match probe.frame(&m) {
            Lag::Pending => {}
            done => return done,
        }
    }
}

#[test]
fn lag_probe_measures_the_reaction_frame() {
    use badline_core::c64::lag::{Lag, run_ahead_for};
    // Fire read at line $FA, shown from line $40 of the next frame: the second frame
    // reacts – wherever in the frame the press came (before or after the read).
    assert_eq!(measured(1000), Lag::Reacted(2));
    assert_eq!(measured(17_000), Lag::Reacted(2));
    assert_eq!(run_ahead_for(2), 1);
    // With the measured run-ahead an early press shows on the first published frame.
    let mut m = laggy();
    for _ in 0..3 {
        next_frame(&mut m);
    }
    m.run_cycles(1000);
    m.bus.input.joy2 = JOY_FIRE;
    next_frame(&mut m);
    let width = m.bus.vic.timing().fb_width;
    assert!(
        !shows_red(&m.bus.vic.last_frame, width),
        "without run-ahead: late"
    );
    assert!(shows_red(&m.run_ahead(1).bus.vic.last_frame, width));
}

#[test]
fn lag_probe_sees_no_reaction_to_ignored_input() {
    use badline_core::c64::lag::{Lag, LagProbe};
    let mut m = laggy();
    next_frame(&mut m);
    // The program only reads fire.
    let mut probe = LagProbe::new(&m, |c| c.bus.input.joy2 = 0x01);
    m.bus.input.joy2 = 0x01;
    let mut r = Lag::Pending;
    while r == Lag::Pending {
        next_frame(&mut m);
        r = probe.frame(&m);
    }
    assert_eq!(r, Lag::NoReaction);
}
