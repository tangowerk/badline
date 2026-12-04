//! Savestates: saving at arbitrary cycles, loading into a fresh machine and running on
//! must give exactly the state of the uninterrupted run (compared as whole state files,
//! i.e. every saved field incl. frames, audio samples and drive mechanics).

mod common;

use badline_core::c64::C64;
use badline_core::c64::cart::Cartridge;
use badline_core::c64::datasette::{Button, TapeConfig};
use badline_core::c64::vic::VicModel;
use badline_core::drive::MechConfig;
use badline_core::machine::BareMachine;
use badline_core::media::{crt::Crt, d64, tap::Tap};
use badline_core::state::{self, StateError};
use badline_core::vdrive::VDrive;
use badline_core::vdrive::dos::Storage;
use badline_core::vdrive::host::HostDir;
use common::{load_dos_rom, load_roms, repo_dir};

const HEAVY_PRG: &[u8] = include_bytes!("../../badline-cli/bench/heavy.prg");

/// Name the chunks in which two state files differ.
fn differing_chunks(a: &[u8], b: &[u8]) -> Vec<String> {
    let (ca, cb) = (state::chunks(a).unwrap(), state::chunks(b).unwrap());
    let mut out: Vec<String> = ca
        .iter()
        .zip(&cb)
        .filter(|(x, y)| x != y)
        .map(|(x, _)| {
            let y = &cb.iter().find(|c| c.0 == x.0).unwrap().1;
            let first = x.1.iter().zip(y).position(|(p, q)| p != q);
            format!(
                "{} (first byte {first:?}, len {} vs {})",
                x.0,
                x.1.len(),
                y.len()
            )
        })
        .collect();
    if ca.len() != cb.len() {
        out.push(format!("chunk count {} vs {}", ca.len(), cb.len()));
    }
    out
}

/// Run `m` for `total` cycles twice in the same pseudo-random segments (odd counts land
/// mid-instruction): once straight, once with a save → fresh load after every segment.
/// Both must end in the same state, and every saved state must survive load → save
/// byte-identically. (Same segments on both sides: run statistics such as the drive's
/// idle-skip counter depend on where `run_cycles` calls start.)
fn check(name: &str, m: C64, total: u64, points: u64, seed: u64) {
    let mut rng = seed | 1;
    let mut done = 0;
    let mut segs = Vec::new();
    for i in 0..points {
        rng ^= rng << 13;
        rng ^= rng >> 7;
        rng ^= rng << 17;
        let avg = (total - done) / (points - i + 1);
        let k = (1 + rng % (2 * avg).max(1)).min(total - done);
        segs.push(k);
        done += k;
    }
    segs.push(total - done);

    let mut reference = m.clone();
    for &k in &segs {
        reference.run_cycles(k);
    }
    let want = reference.save_state();

    let mut a = m;
    let mut at = 0;
    for &k in &segs[..segs.len() - 1] {
        a.run_cycles(k);
        at += k;
        let bytes = a.save_state();
        let mut b = C64::from_state(&bytes).unwrap_or_else(|e| panic!("{name}: load: {e}"));
        let again = b.save_state();
        assert!(
            again == bytes,
            "{name}: load → save differs at cycle {at}: {:?}",
            differing_chunks(&bytes, &again)
        );
        a = b;
    }
    a.run_cycles(*segs.last().unwrap());
    let got = a.save_state();
    assert!(
        got == want,
        "{name}: run with {points} save/load round trips ends in another state: {:?}",
        differing_chunks(&want, &got)
    );
    eprintln!(
        "{name}: {} KB state, {points} round trips OK",
        want.len() / 1024
    );
}

fn local(path: &str) -> Option<Vec<u8>> {
    let p = repo_dir().join(path);
    std::fs::read(&p)
        .map_err(|_| eprintln!("SKIPPED: {} not found", p.display()))
        .ok()
}

#[test]
fn heavy_scenario_round_trips() {
    let Some(roms) = load_roms() else { return };
    let mut m = C64::new(roms);
    assert!(m.run_until_ready(10_000_000));
    m.load_prg(HEAVY_PRG).unwrap();
    m.type_text_buffered("RUN\n", 10_000_000);
    m.run_cycles(1_000_000);
    m.set_audio_rate(48_000);
    check("heavy", m, 3_000_000, 12, 0x1234_5678);
}

#[test]
fn vic_models_round_trip() {
    let Some(roms) = load_roms() else { return };
    for (model, seed) in [
        (VicModel::Mos8565, 0x8565),
        (VicModel::Mos6567R56A, 0x0656_756A),
        (VicModel::Mos8562, 0x8562),
        (VicModel::Mos8565Early, 0x8565_EA21),
    ] {
        let mut m = C64::new(roms.clone());
        m.set_vic_model(model);
        assert!(m.run_until_ready(10_000_000));
        m.load_prg(HEAVY_PRG).unwrap();
        m.type_text_buffered("RUN\n", 10_000_000);
        m.run_cycles(1_000_000);
        let b = C64::from_state(&m.save_state()).unwrap();
        assert_eq!(b.bus.vic.model, model);
        check(&format!("heavy-{}", model.name()), m, 3_000_000, 12, seed);
    }
}

#[test]
fn true_drive_fast_loader_round_trips() {
    let Some(roms) = load_roms() else { return };
    let Some(dos) = load_dos_rom() else { return };
    let Some(img) = local("testdata/fastloaders/cadaver/hessian.d64") else {
        return;
    };
    let mut m = C64::new(roms);
    m.set_drive(8, Some(dos));
    // Default mechanics: wobble, read noise and motor/head inertia (seeded RNG state).
    m.set_drive_config(8, MechConfig::default());
    m.attach_disk(8, Some(d64::parse(&img).unwrap()));
    assert!(m.run_until_ready(10_000_000));
    m.type_text_buffered("LOAD\"*\",8,1\n", 10_000_000);
    m.run_cycles(2_000_000);
    check("hessian", m, 25_000_000, 10, 0x9E37_79B9);
}

/// NTSC machine: the clock-derived state (drive time base, SID clock, TOD mains) is
/// not saved but re-derived from the VIC model on load.
#[test]
fn ntsc_true_drive_round_trips() {
    let Some(roms) = load_roms() else { return };
    let Some(dos) = load_dos_rom() else { return };
    let Some(img) = local("testdata/fastloaders/cadaver/hessian.d64") else {
        return;
    };
    let mut m = C64::new(roms);
    m.set_vic_model(VicModel::Mos6567R8);
    m.set_drive(8, Some(dos));
    m.set_drive_config(8, MechConfig::default());
    m.attach_disk(8, Some(d64::parse(&img).unwrap()));
    assert!(m.run_until_ready(10_000_000));
    m.type_text_buffered("LOAD\"*\",8,1\n", 10_000_000);
    m.run_cycles(2_000_000);
    m.set_audio_rate(48_000);
    let b = C64::from_state(&m.save_state()).unwrap();
    assert_eq!(b.bus.vic.model, VicModel::Mos6567R8);
    assert_eq!(b.clock_hz(), 1_022_727);
    check("hessian-ntsc", m, 25_000_000, 10, 0x6567);
}

#[test]
fn easyflash_cartridge_round_trips() {
    let Some(roms) = load_roms() else { return };
    let Some(crt) = local("testdata/carts/petalpanic/petalpete_ef.crt") else {
        return;
    };
    let mut m = C64::new(roms);
    m.bus.set_cartridge(Some(
        Cartridge::from_crt(&Crt::parse(&crt).unwrap()).unwrap(),
    ));
    m.run_cycles(500_000);
    check("easyflash", m, 8_000_000, 8, 0xDEAD_BEEF);
}

#[test]
fn turbo_tape_round_trips() {
    let Some(roms) = load_roms() else { return };
    let Some(tap) = local("testdata/tapes/iceblox.tap") else {
        return;
    };
    let mut m = C64::new(roms);
    // Default transport: motor ramps plus wow & flutter (seeded).
    m.set_tape_config(TapeConfig::default());
    m.insert_tape(Some(&Tap::parse(&tap).unwrap()));
    assert!(m.run_until_ready(10_000_000));
    m.type_text_buffered("LOAD\n", 10_000_000);
    m.tape_press(Button::Play);
    m.run_cycles(1_000_000);
    check("tape", m, 30_000_000, 10, 0x0BAD_F00D);
}

#[test]
fn vdrive_bus_transfer_round_trips() {
    let Some(roms) = load_roms() else { return };
    let mut m = C64::new(roms);
    let mut v = VDrive::new(8);
    let prg: Vec<u8> = std::iter::once(0x01)
        .chain(std::iter::once(0x08))
        .chain((0..4000u32).map(|i| (i * 7) as u8))
        .collect();
    v.dos.storage = Storage::Host(HostDir::new("HOST", vec![("data.prg".into(), prg)]));
    v.traps = false;
    m.set_vdrive(8, Some(v));
    assert!(m.run_until_ready(10_000_000));
    m.type_text_buffered("LOAD\"DATA\",8\nSAVE\"COPY\",8\n", 10_000_000);
    m.run_cycles(200_000);
    check("vdrive", m, 12_000_000, 10, 0x5EED_5EED);
}

#[test]
fn bare_machine_round_trips() {
    let mut m = BareMachine::new();
    // INC $0200 / INX / JMP $1000, with the access log on.
    m.bus.mem[0x1000..0x1007].copy_from_slice(&[0xEE, 0x00, 0x02, 0xE8, 0x4C, 0x00, 0x10]);
    m.cpu.pc = 0x1000;
    m.bus.log = Some(Vec::new());
    m.breakpoints.push(0x2000);
    for _ in 0..1001 {
        m.tick();
    }
    let bytes = m.save_state();
    let mut b = BareMachine::from_state(&bytes).unwrap();
    assert!(
        b.breakpoints.is_empty(),
        "breakpoints are not part of the state"
    );
    assert_eq!(b.save_state(), bytes);
    for _ in 0..999 {
        m.tick();
        b.tick();
    }
    assert_eq!(m.save_state(), b.save_state());
    assert!(matches!(
        C64::from_state(&bytes),
        Err(StateError::Machine { found: 1 })
    ));
}
