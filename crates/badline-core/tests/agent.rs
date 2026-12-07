//! Agent reflexes and session recording (#109, M46 S1): rules steer a tiny game,
//! runs are independent of how the cycles are chunked (practice on clones relies on
//! it), and a recorded session replays bit-identically to any cycle.

use badline_core::c64::agent::{Recording, Reflexes, RuleSet};
use badline_core::c64::input::{JOY_FIRE, JOY_LEFT, JOY_RIGHT};
use badline_core::c64::{C64, Roms};
use badline_core::machine::Machine;
use badline_core::state::Blank;

/// Once per frame (raster line $FA): joystick 2 left/right moves $FB, fire counts $FC.
fn game() -> C64 {
    let mut m = C64::new(Roms::blank());
    m.run_cycles(20);
    m.poke(0x00, 0x2F);
    m.poke(0x01, 0x35);
    let code = [
        0x78, // SEI
        0xAD, 0x12, 0xD0, 0xC9, 0xFA, 0xD0, 0xF9, // wait line $FA
        0xAD, 0x00, 0xDC, 0x85, 0xFD, // LDA $DC00, STA $FD
        0x29, 0x04, 0xD0, 0x02, 0xC6, 0xFB, // left: DEC $FB
        0xA5, 0xFD, 0x29, 0x08, 0xD0, 0x02, 0xE6, 0xFB, // right: INC $FB
        0xA5, 0xFD, 0x29, 0x10, 0xD0, 0x02, 0xE6, 0xFC, // fire: INC $FC
        0xAD, 0x12, 0xD0, 0xC9, 0xFA, 0xF0, 0xF9, // leave line $FA
        0x4C, 0x01, 0xC0,
    ];
    m.load(0xC000, &code);
    m.poke(0xD011, 0x1B);
    m.poke(0xFB, 0);
    m.poke(0xFC, 0);
    m.cpu.set_pc(0xC000);
    m
}

/// Sums joystick port 2 in a tight loop (~16 cycles per read) into $FB/$FC: any
/// input applied a cycle early or late changes the sum.
fn sampler() -> C64 {
    let mut m = game();
    let code = [
        0x78, // SEI
        0xAD, 0x00, 0xDC, // LDA $DC00
        0x18, 0x65, 0xFB, 0x85, 0xFB, // CLC, ADC $FB, STA $FB
        0x90, 0x02, 0xE6, 0xFC, // BCC +2, INC $FC
        0x4C, 0x01, 0xC0,
    ];
    m.load(0xC000, &code);
    m
}

const RULES: &str = "\
right: [$FB] < 100 => joy2 right
left: [$FB] > 140 => joy2 left
shoot: 1 => joy2 fire rest 1
";

/// Small deterministic generator for chunk sizes and inputs.
struct Lcg(u64);
impl Lcg {
    fn next(&mut self, n: u64) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        (self.0 >> 33) % n
    }
}

#[test]
fn reflexes_steer_the_game() {
    let mut m = game();
    let mut r = Reflexes::new(RuleSet::parse(RULES).unwrap());
    r.run_frames(&mut m, 300);
    let x = m.peek(0xFB);
    assert!((100..=141).contains(&x), "x = {x}");
    // Fire is tapped every second frame.
    let shots = m.peek(0xFC) as i32;
    assert!((shots - 150).abs() <= 2, "shots = {shots}");
    assert!(r.state()[0].fired >= 99);
}

#[test]
fn chunking_does_not_change_the_run() {
    let base = game();
    let total = 8_000_000;
    let mut a = base.clone();
    let mut ra = Reflexes::new(RuleSet::parse(RULES).unwrap());
    ra.run(&mut a, total);

    let mut b = base.clone();
    let mut rb = Reflexes::new(RuleSet::parse(RULES).unwrap());
    let mut rng = Lcg(7);
    let mut done = 0;
    while done < total {
        let n = (1 + rng.next(40_000)).min(total - done);
        // A copy taken mid-run carries on identically too.
        if rng.next(10) == 0 {
            let (c, rc) = (b.clone(), rb.clone());
            b = c;
            rb = rc;
        }
        rb.run(&mut b, n);
        done += n;
    }
    assert_eq!(a.cpu.cycles, b.cpu.cycles);
    assert_eq!(a.save_state(), b.save_state());
}

#[test]
fn recording_replays_to_any_cycle() {
    let mut m = sampler();
    // Small checkpoint distance and cap: exercises seeking and thinning.
    let mut rec = Recording::with_checkpoints(&m, 300_000, 4);
    let mut rng = Lcg(42);
    let mut mid = None;
    let dirs = [0, JOY_LEFT, JOY_RIGHT, JOY_FIRE, JOY_LEFT | JOY_FIRE];
    for i in 0..400 {
        if rng.next(3) == 0 {
            m.bus.input.joy2 = dirs[rng.next(dirs.len() as u64) as usize];
        }
        rec.observe(&m);
        m.run_cycles(1 + rng.next(30_000));
        if i == 200 {
            mid = Some(m.clone());
        }
    }
    rec.observe(&m);
    assert!(rec.events().len() > 50);
    assert!(rec.checkpoints() >= 2 && rec.checkpoints() <= 4);

    let mut end = rec.machine_at(rec.end_cycle());
    assert_eq!(end.save_state(), m.save_state());

    let mut mid = mid.unwrap();
    let mut at = rec.machine_at(mid.cpu.cycles);
    assert_eq!(at.save_state(), mid.save_state());

    // Frame walk: one call per frame start, with the input in effect there.
    let (f0, f1) = (rec.start_machine().bus.vic.frame, m.bus.vic.frame);
    let mut seen = Vec::new();
    rec.for_each_frame(|c| {
        seen.push((c.bus.vic.frame, c.bus.input.joy2, c.cpu.cycles));
        true
    });
    assert_eq!(seen.len() as u64, f1 - f0);
    assert!(seen.windows(2).all(|w| w[1].0 == w[0].0 + 1));
    for &(_, joy, cycle) in seen.iter().step_by(37) {
        assert_eq!(rec.machine_at(cycle).bus.input.joy2, joy);
    }
}
