//! Live disks (#70): tracks come from a `TrackSource` when the head first lands on
//! them. The machine must run exactly as with the whole disk inserted, and writes
//! must be reported per half-track. Needs the ROMs; skipped otherwise.

mod common;

use badline_core::c64::C64;
use badline_core::machine::Machine;
use badline_core::media::{self, Disk, FluxTrack, HALF_TRACKS, TrackSource, d64};
use common::{load_dos_rom, load_roms};
use std::sync::{Arc, Mutex};

/// Serves the tracks of a disk and logs which positions were asked for.
struct Source {
    disk: Disk,
    log: Mutex<Vec<usize>>,
}

impl TrackSource for Source {
    fn fetch(&self, half: usize) -> Option<FluxTrack> {
        self.log.lock().unwrap().push(half);
        let t = &self.disk.tracks[half];
        (!t.flux.is_empty()).then(|| t.clone())
    }
}

const ALL: u128 = (1u128 << HALF_TRACKS) - 1;

fn machine() -> Option<C64> {
    let (roms, dos) = (load_roms()?, load_dos_rom()?);
    let mut m = C64::new(roms);
    m.set_drive(8, Some(dos));
    assert!(m.run_until_ready(5_000_000));
    Some(m)
}

fn program() -> Vec<u8> {
    // 10 PRINT "LIVE OK", padded over several sectors and tracks.
    let mut prg = vec![0x01, 0x08, 0x10, 0x08, 10, 0, 0x99];
    prg.extend_from_slice(b"\"LIVE OK\"");
    prg.extend_from_slice(&[0, 0, 0]);
    prg.extend((0..12_000).map(|i| (i * 7) as u8));
    prg
}

/// What the C64 side shows: memory outside I/O (peeking SID registers clones the
/// chip – far too slow here), CPU registers, cycle count.
fn observe(m: &C64) -> (Vec<u8>, String) {
    let ram = (0..=0xFFFFu16)
        .filter(|a| !(0xD000..0xE000).contains(a))
        .map(|a| m.peek(a))
        .collect();
    let c = &m.cpu;
    (
        ram,
        format!(
            "{} {:04x} {:02x} {:02x} {:02x} {:02x}",
            c.cycles, c.pc, c.a, c.x, c.y, c.p
        ),
    )
}

#[test]
fn live_disk_runs_like_the_whole_disk() {
    let prg = program();
    let img = d64::build("LIVE", b"LV", &[("PROG", &prg)]).unwrap();
    let disk = Disk::from_image(&img).unwrap();
    let Some(mut whole) = machine() else {
        return;
    };
    let mut live = whole.clone();
    let source = Arc::new(Source {
        disk: disk.clone(),
        log: Mutex::new(Vec::new()),
    });
    assert!(whole.insert_disk(8, Some(disk)));
    assert!(live.insert_disk(8, Some(Disk::live(source.clone(), ALL, false))));
    for m in [&mut whole, &mut live] {
        assert!(m.type_text_buffered("LOAD\"*\",8,1\n", 2_000_000));
    }
    for step in 0..30 {
        whole.run_cycles(1_000_000);
        live.run_cycles(1_000_000);
        assert!(observe(&whole) == observe(&live), "diverged after {step} s");
    }
    assert!(live.type_text_buffered("RUN\n", 2_000_000));
    live.run_cycles(500_000);
    assert!(live.screen_contains("LIVE OK"), "{:#?}", live.screen_text());
    // Only the positions the head visited, each once, track 18 first.
    let log = source.log.lock().unwrap().clone();
    eprintln!("fetched {log:?}");
    assert_eq!(log.first(), Some(&34));
    let mut sorted = log.clone();
    sorted.sort_unstable();
    sorted.dedup();
    assert_eq!(sorted.len(), log.len(), "a position was fetched twice");
    assert!(
        log.len() < HALF_TRACKS / 2,
        "fetched more than needed: {log:?}"
    );
}

#[test]
fn live_disk_reports_written_tracks() {
    let Some(mut m) = machine() else {
        return;
    };
    let source = Arc::new(Source {
        disk: Disk::blank(),
        log: Mutex::new(Vec::new()),
    });
    assert!(m.insert_disk(8, Some(Disk::live(source, ALL, false))));
    assert!(m.type_text_buffered("OPEN1,8,15,\"N:LIVE,LV\":CLOSE1\n", 2_000_000));
    for _ in 0..120 {
        m.run_cycles(1_000_000);
        if m.screen_text()
            .iter()
            .filter(|l| l.contains("READY."))
            .count()
            >= 2
        {
            break;
        }
    }
    m.run_cycles(3_000_000);
    let disk = m.disk_mut(8).unwrap();
    let live = disk.live.as_ref().unwrap();
    // Formatting writes every whole track 1-35 and nothing else.
    let want: u128 = (0..35).map(|t| 1u128 << (2 * t)).sum();
    assert_eq!(live.written, want, "written {:#x}", live.written);
    let d64 = disk.to_image("d64").expect("formatted disk decodes");
    let bam = d64::offset(18, 0);
    assert_eq!(&d64[bam + 0xA2..bam + 0xA4], b"LV");
}

#[test]
fn savestate_of_a_live_disk_is_plain() {
    let Some(mut m) = machine() else {
        return;
    };
    let img = d64::build("LIVE", b"LV", &[("A", &[1, 8, 0])]).unwrap();
    let source = Arc::new(Source {
        disk: Disk::from_image(&img).unwrap(),
        log: Mutex::new(Vec::new()),
    });
    assert!(m.attach_disk(8, Some(Disk::live(source, ALL, false))));
    let state = m.save_state();
    let back = C64::from_state(&state).unwrap();
    let mut back = back;
    let d = back.disk_mut(8).unwrap();
    assert!(d.live.is_none());
    // Track 18 was fetched at attach (head starts there), the rest is empty.
    assert!(!d.tracks[34].flux.is_empty());
    assert!(d.tracks[0].flux.is_empty());
}

#[test]
fn tracks_streamed_in_while_the_head_waits_still_load() {
    // The real drive streams a track only once the head got there: first a part
    // with a hole (the real head was still on its way), the whole track 30 ms later.
    let prg = program();
    let img = d64::build("LIVE", b"LV", &[("PROG", &prg)]).unwrap();
    let whole = Disk::from_image(&img).unwrap();
    let Some(mut m) = machine() else {
        return;
    };
    let source = Arc::new(Source {
        disk: Disk::blank(),
        log: Mutex::new(Vec::new()),
    });
    assert!(m.attach_disk(8, Some(Disk::live(source, 0, false))));
    assert!(m.type_text_buffered("LOAD\"*\",8,1\n", 2_000_000));
    const HOLE: u32 = media::REV / 200 * 30; // 30 ms at 300 rpm
    let mut seen = [false; HALF_TRACKS];
    let mut full_at: Vec<(u64, usize)> = Vec::new();
    let mut partial = 0;
    for _ in 0..60_000 {
        m.run_cycles(500);
        let head = m.drive(8).unwrap().bus.mech.half_track as usize;
        if head < HALF_TRACKS && !seen[head] {
            seen[head] = true;
            let a = m.disk_angle(8).unwrap();
            let t = &whole.tracks[head];
            let flux: Vec<u32> = t
                .flux
                .iter()
                .copied()
                .filter(|&x| (x + media::REV - a) % media::REV >= HOLE)
                .collect();
            let part = FluxTrack {
                flux: Arc::new(flux),
                cells: t.cells,
            };
            assert!(m.set_live_track(8, head, part));
            partial += 1;
            full_at.push((m.cpu.cycles + 30 * 985, head));
        }
        let now = m.cpu.cycles;
        for (_, h) in full_at.iter().filter(|f| f.0 <= now) {
            assert!(m.set_live_track(8, *h, whole.tracks[*h].clone()));
        }
        full_at.retain(|f| f.0 > now);
        // Back in the editor's key loop after the load.
        if m.cpu.cycles > 8_000_000 && (0xE5CD..=0xE5D6).contains(&m.cpu.pc) && m.peek(0xC6) == 0 {
            break;
        }
    }
    assert!(partial > 2, "only {partial} tracks visited");
    assert!(m.type_text_buffered("RUN\n", 2_000_000));
    m.run_cycles(500_000);
    assert!(m.screen_contains("LIVE OK"), "{:#?}", m.screen_text());
}
