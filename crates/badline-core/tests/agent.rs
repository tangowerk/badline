//! Agent reflexes and session recording (#109, M46 S1): rules steer a tiny game,
//! runs are independent of how the cycles are chunked (practice on clones relies on
//! it), and a recorded session replays bit-identically to any cycle.

use badline_core::c64::agent::{Recording, Reflexes, RuleSet};
use badline_core::c64::debug::Cond;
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

/// Like [`game`], plus lives in $FE: reaching x = $20 costs a life and puts the player
/// back at $80.
fn game_with_lives() -> C64 {
    let mut m = game();
    let code = [
        0x78, // SEI
        0xAD, 0x12, 0xD0, 0xC9, 0xFA, 0xD0, 0xF9, // wait line $FA
        0xAD, 0x00, 0xDC, 0x85, 0xFD, // LDA $DC00, STA $FD
        0x29, 0x04, 0xD0, 0x02, 0xC6, 0xFB, // left: DEC $FB
        0xA5, 0xFD, 0x29, 0x08, 0xD0, 0x02, 0xE6, 0xFB, // right: INC $FB
        0xA5, 0xFD, 0x29, 0x10, 0xD0, 0x02, 0xE6, 0xFC, // fire: INC $FC
        0xA5, 0xFB, 0xC9, 0x20, 0xD0, 0x06, // x == $20?
        0xC6, 0xFE, 0xA9, 0x80, 0x85, 0xFB, // lose a life, x = $80
        0xAD, 0x12, 0xD0, 0xC9, 0xFA, 0xF0, 0xF9, // leave line $FA
        0x4C, 0x01, 0xC0,
    ];
    m.load(0xC000, &code);
    m.poke(0xFB, 0x60);
    m.poke(0xFE, 3);
    m
}

/// The player: left 50, right 30, idle 20 frames, fire tapped every 25 frames;
/// recorded with input changes at frame starts.
fn played(frames: u64) -> (C64, Recording) {
    let mut m = game_with_lives();
    let mut rec = Recording::start(&m);
    for f in 0..frames {
        let mut joy = match f % 100 {
            0..50 => JOY_LEFT,
            50..80 => JOY_RIGHT,
            _ => 0,
        };
        if f % 25 == 0 {
            joy |= JOY_FIRE;
        }
        m.bus.input.joy2 = joy;
        assert!(rec.observe(&m));
        let fr = m.bus.vic.frame;
        while m.bus.vic.frame == fr {
            m.tick();
        }
    }
    rec.observe(&m);
    (m, rec)
}

#[test]
fn study_finds_position_lives_and_score() {
    use badline_core::c64::agent::study::{Axis, Study};
    let (_, rec) = played(1200);
    let mut st = Study::new(&rec);
    assert!(st.update(&rec) >= 1199);

    let motion = st.motion(5, false);
    let best = &motion[0];
    assert_eq!(
        (best.addr, best.port, best.axis, best.lag),
        (0xFB, 1, Axis::Horizontal, 1)
    );
    assert!(best.score > 0.9, "{best:?}");

    let c = st.counters(10, 20);
    let lives = c
        .falling
        .iter()
        .find(|c| c.addr == 0xFE)
        .expect("lives found");
    assert_eq!(lives.first, 3);
    assert!(lives.falls >= 2 && lives.rises == 0, "{lives:?}");
    assert!(c.rising.iter().any(|c| c.addr == 0xFC), "{:?}", c.rising);

    // The timeline shows each death.
    let tl = st.timeline(0xFE, 100);
    assert_eq!(tl[0], (0, 3));
    assert_eq!(tl.len() as u32, 1 + lives.falls);

    // RAM from the log equals RAM of the rebuilt machine.
    for f in [0, 1, 255, 256, 257, 700, st.frames().len() - 1] {
        let m = st.machine_at(&rec, f).unwrap();
        assert_eq!(&st.ram_at(f)[..], &m.bus.ram[..], "frame {f}");
    }

    // Near the left edge the player pressed left (the script does not look).
    let (hist, n) = st.inputs_when(&Cond::parse("[$FB] < $40").unwrap(), 1);
    assert!(n > 0);
    assert_eq!(hist[0].0 & JOY_LEFT, JOY_LEFT);
}

#[test]
fn study_catches_up_incrementally() {
    use badline_core::c64::agent::study::Study;
    let (_, full) = played(600);
    let mut a = Study::new(&full);
    a.update(&full);

    // Same session, studied while it grows.
    let mut m = game_with_lives();
    let mut rec = Recording::start(&m);
    let mut b = Study::new(&rec);
    for f in 0..600u64 {
        let mut joy = match f % 100 {
            0..50 => JOY_LEFT,
            50..80 => JOY_RIGHT,
            _ => 0,
        };
        if f % 25 == 0 {
            joy |= JOY_FIRE;
        }
        m.bus.input.joy2 = joy;
        rec.observe(&m);
        let fr = m.bus.vic.frame;
        while m.bus.vic.frame == fr {
            m.tick();
        }
        if f % 97 == 0 {
            b.update(&rec);
        }
    }
    rec.observe(&m);
    b.update(&rec);
    assert_eq!(a.frames(), b.frames());
    let last = a.frames().len() - 1;
    assert_eq!(a.ram_at(last), b.ram_at(last));
}

#[test]
fn practice_scores_rule_sets() {
    use badline_core::c64::agent::practice::{Trial, play};
    let (m, _) = played(300);
    let trial = Trial {
        frames: 400,
        score: Cond::parse("[$FE] * 100 + [$FC]").unwrap(),
        until: Some(Cond::parse("[$FE] == 0").unwrap()),
    };
    let careful =
        RuleSet::parse("away: [$FB] < $40 => joy2 right\nshoot: 1 => joy2 fire rest 1").unwrap();
    let reckless = RuleSet::parse("run: 1 => joy2 left").unwrap();
    let good = play(&m, &careful, &trial);
    let bad = play(&m, &reckless, &trial);
    assert!(!good.ended && good.frames == 400);
    assert_eq!(good.score, 200, "{good:?}");
    assert!(good.presses >= 150 && good.gains > 0, "{good:?}");
    assert_eq!(bad.presses, 0);
    assert!(bad.score < 0 && bad.score % 100 == 0, "{bad:?}");
    // Deterministic.
    assert_eq!(play(&m, &careful, &trial), good);
}

#[test]
fn agent_time_is_counted() {
    let mut m = game();
    let mut rec = Recording::start(&m);
    m.run_cycles(1000);
    rec.set_control(&m, true);
    m.run_cycles(500);
    rec.set_control(&m, false);
    m.run_cycles(200);
    rec.set_control(&m, true);
    m.run_cycles(300);
    assert_eq!(rec.agent_cycles(m.cpu.cycles), 800);
    assert!(rec.agent_at(m.cpu.cycles));
}

/// Walk right with joystick 2 ($FB = place, one step per frame); the pits at $40 and
/// $80 cost a life ($FE) and send the player back to $10 unless up is held there.
fn pit_game() -> C64 {
    let mut m = game();
    let code = [
        0x78, // SEI
        0xAD, 0x12, 0xD0, 0xC9, 0xFA, 0xD0, 0xF9, // wait line $FA
        0xAD, 0x00, 0xDC, 0x85, 0xFD, // LDA $DC00, STA $FD
        0x29, 0x08, 0xD0, 0x02, 0xE6, 0xFB, // right: INC $FB
        0xA5, 0xFB, 0xC9, 0x40, 0xF0, 0x06, 0xC9, 0x80, 0xF0, 0x02, 0xD0, 0x0C, // pit?
        0xA5, 0xFD, 0x29, 0x01, 0xF0, 0x06, // up held: safe
        0xC6, 0xFE, 0xA9, 0x10, 0x85, 0xFB, // lose a life, back to $10
        0xAD, 0x12, 0xD0, 0xC9, 0xFA, 0xF0, 0xF9, // leave line $FA
        0x4C, 0x01, 0xC0,
    ];
    m.load(0xC000, &code);
    m.poke(0xFB, 0x10);
    m.poke(0xFE, 3);
    m
}

/// The player walks right, forgets to jump at the first pit once, then holds up
/// around each pit.
fn pit_played(frames: u64) -> (C64, Recording) {
    use badline_core::c64::input::JOY_UP;
    let mut m = pit_game();
    let start = m.clone();
    let mut rec = Recording::start(&m);
    let mut died = false;
    for _ in 0..frames {
        let x = m.peek(0xFB);
        died |= m.peek(0xFE) < 3;
        let near_pit = (0x3D..=0x40).contains(&x) || (0x7D..=0x80).contains(&x);
        m.bus.input.joy2 = JOY_RIGHT | if near_pit && died { JOY_UP } else { 0 };
        rec.observe(&m);
        let fr = m.bus.vic.frame;
        while m.bus.vic.frame == fr {
            m.tick();
        }
    }
    rec.observe(&m);
    assert_eq!(m.peek(0xFE), 2, "the player died once");
    (start, rec)
}

#[test]
fn follow_plays_the_players_way_by_place() {
    use badline_core::c64::agent::path::{Path, PathSpec};
    use badline_core::c64::agent::study::Study;
    use std::sync::Arc;
    let (start, rec) = pit_played(260);
    let mut st = Study::new(&rec);
    st.update(&rec);
    let place = Cond::parse("[$FB]").unwrap();
    let run = |path: Path, poke_x: Option<u8>| {
        let mut set = RuleSet::parse("go: 1 => follow").unwrap();
        set.path = Some(Arc::new(path));
        let mut m = start.clone();
        if let Some(x) = poke_x {
            m.poke(0xFB, x);
        }
        let mut r = Reflexes::new(set);
        r.run_frames(&mut m, 200);
        (m.peek(0xFE), m.peek(0xFB))
    };

    // Cutting the frames before the lost life: the agent never dies.
    let spec = PathSpec {
        lives: Some(Cond::parse("[$FE]").unwrap()),
        cut: 8,
        ..PathSpec::default()
    };
    let cut = Path::from_study(&st, place.clone(), 1, &spec);
    let (lives, x) = run(cut.clone(), None);
    assert_eq!(lives, 3);
    assert!(x > 0xC0, "x = ${x:02X}");

    // The whole session, nothing cut: at every place the player's last visit wins,
    // so the try that died is skipped too.
    let all = Path::from_study(&st, place, 1, &PathSpec::default());
    let (lives, x) = run(all.clone(), Some(0x30));
    assert_eq!(lives, 3);
    assert!(x > 0xC0, "x = ${x:02X}");
    // A stretch appended later wins at its places: here one that never jumps.
    let mut bad = all.clone();
    let walk: Vec<(i64, u8)> = (0x38..0x48).map(|p| (p, JOY_RIGHT)).collect();
    bad.append(&walk);
    let (lives, _) = run(bad, None);
    assert_ne!(lives, 3, "the appended stretch was played");

    // Starting somewhere else: the follower finds its place.
    let (lives, x) = run(cut.clone(), Some(0x30));
    assert_eq!(lives, 3);
    assert!(x > 0x90, "x = ${x:02X}");

    // Text form round trip.
    let back = Path::parse(&cut.to_text()).unwrap();
    assert_eq!(back.steps(), cut.steps());
    assert_eq!(back.port, 1);
    // A follow rule takes no input of its own.
    assert!(RuleSet::parse("x: 1 => joy2 up follow").is_err());
}

/// A copy started at a recorded moment with [`Recording::reflexes_at`] plays on
/// exactly like the live session did there: hold/rest phases, `@n` history, rule
/// changes and handovers between player and rules are all rebuilt.
#[test]
fn recorded_moments_continue_with_the_rules_state() {
    const A: &str = "\
right: [$FB] < 100 => joy2 right hold 3 rest 2
left: [$FB] > 140 => joy2 left
shoot: [$FB] - [$FB]@4 > 2 => joy2 fire hold 2 rest 3
";
    const B: &str = "\
left: [$FB] > 60 => joy2 left hold 5 rest 1
shoot: 1 => joy2 fire hold 1 rest 2
right: [$FB]@7 < 200 => joy2 right hold 4
";
    let mut m = game();
    let mut rec = Recording::with_checkpoints(&m, 200_000, 6);
    let mut r = Reflexes::new(RuleSet::parse(A).unwrap());
    let mut rng = Lcg(7);
    let mut agent = false;
    let mut truth: Vec<(C64, Reflexes)> = Vec::new();
    let dirs = [0, JOY_LEFT, JOY_RIGHT, JOY_FIRE];
    for i in 0..300 {
        // Chunk start, as the GUI does it.
        rec.observe_with(&m, Some(&r));
        match rng.next(10) {
            0 => {
                agent = !agent;
                if agent {
                    rec.mark_reflexes(&m, &r);
                }
                rec.set_control(&m, agent);
            }
            1 => {
                r.set_rules(RuleSet::parse(if i % 2 == 0 { A } else { B }).unwrap());
                rec.mark_reflexes(&m, &r);
            }
            _ => {}
        }
        if !agent && rng.next(2) == 0 {
            m.bus.input.joy2 = dirs[rng.next(4) as usize];
            rec.observe_with(&m, Some(&r));
        }
        // After everything the front end does at this cycle.
        if i % 23 == 11 {
            truth.push((m.clone(), r.clone()));
        }
        for _ in 0..1 + rng.next(40_000) {
            if agent && r.on_cycle(&mut m) {
                rec.observe_with(&m, Some(&r));
            }
            m.tick();
        }
        // Chunks end like `run_cycles` does (drives caught up).
        m.sync_drives();
    }
    rec.observe_with(&m, Some(&r));
    assert!(rec.checkpoints() >= 2, "checkpoints carry rule state");
    let mut fresh_differs = false;
    for (live, lr) in &truth {
        let (mut at, ar) = rec.reflexes_at(live.cpu.cycles);
        assert_eq!(at.save_state(), live.clone().save_state());
        let mut ar = ar.expect("rule state known");
        // Both play on with their rules: identical machines afterwards.
        let (mut a, mut b) = (live.clone(), at.clone());
        let mut lr = lr.clone();
        lr.run_frames(&mut a, 120);
        ar.run_frames(&mut b, 120);
        assert_eq!(
            a.save_state(),
            b.save_state(),
            "at cycle {}",
            live.cpu.cycles
        );
        // Rules started fresh there would (mostly) play differently.
        let mut c = at.clone();
        Reflexes::new(lr.rules().clone()).run_frames(&mut c, 120);
        fresh_differs |= c.save_state() != a.save_state();
    }
    assert!(fresh_differs, "the test must tell rebuilt from fresh state");
}
