//! BAD-COPY (M55): a whole-disk copy from drive 8 to drive 9 on the emulated
//! machine, judged by the sectors on the target disk.

use std::path::PathBuf;

use badline_core::c64::{C64, Roms};
use badline_core::drive::{DosRom, MechConfig};
use badline_core::machine::Machine;
use badline_core::media::{Disk, FluxTrack, d64, gcr};

const PRG: &[u8] = include_bytes!("../assets/badcopy/badcopy.prg");
/// Result byte the copier leaves for tests: 1 done, 2 done with errors, 3
/// stopped, $80+ could not start.
const RESULT: u16 = 0x02f0;
const PAL_HZ: u64 = 985_248;

fn roms() -> Option<(Roms, DosRom)> {
    let dir = std::env::var_os("BADLINE_ROMS")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../roms"));
    let read = |n: &str| std::fs::read(dir.join(n)).ok();
    match (
        read("basic.901226-01.bin"),
        read("kernal.901227-03.bin"),
        read("characters.901225-01.bin"),
        read("1541-II.251968-03.bin"),
    ) {
        (Some(b), Some(k), Some(c), Some(d)) => {
            Some((Roms::new(&b, &k, &c).unwrap(), DosRom::new(&d).unwrap()))
        }
        _ => {
            eprintln!("SKIPPED: ROMs not found in {}", dir.display());
            None
        }
    }
}

/// A D64 with every sector full of seeded noise and the given disk ID in the
/// BAM sector (the headers carry it).
fn noise_d64(seed: u64, id: &[u8; 2]) -> Vec<u8> {
    let mut img = vec![0u8; 174_848];
    let mut x = seed;
    for b in img.iter_mut() {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        *b = x as u8;
    }
    let bam = d64::offset(18, 0);
    img[bam + 0xa2..bam + 0xa4].copy_from_slice(id);
    img
}

/// Run the copy (RUN, then RETURN = GO with the default settings 8 -> 9);
/// returns the result byte and the emulated seconds from GO.
fn copy(c: &mut C64, max_secs: u64) -> (u8, f64) {
    assert!(c.run_until_ready(PAL_HZ * 5));
    c.load_prg(PRG).unwrap();
    assert!(c.type_text("RUN\r", PAL_HZ * 2));
    c.run_cycles(PAL_HZ);
    assert!(c.type_text("\r", PAL_HZ));
    let start = c.cpu.cycles;
    while c.peek(RESULT) == 0 && c.cpu.cycles - start < max_secs * PAL_HZ {
        c.run_cycles(PAL_HZ / 10);
    }
    (
        c.peek(RESULT),
        (c.cpu.cycles - start) as f64 / PAL_HZ as f64,
    )
}

/// Sector number and ID (id1, id2) of every header on a track.
fn headers(ft: &FluxTrack) -> Vec<(u8, [u8; 2])> {
    let bits = ft.to_bits(0, false);
    let n = bits.bits;
    let mut out = Vec::new();
    let mut ones = 0;
    // start behind the first zero so that no sync is cut at the index
    let first = (0..n).find(|&i| !bits.bit(i)).unwrap_or(0);
    for i in (first + 1..=first + n).map(|i| i % n) {
        if bits.bit(i) {
            ones += 1;
            continue;
        }
        if ones >= 10 {
            let raw: Vec<u8> = (0..10)
                .map(|k| (0..8).fold(0u8, |b, j| b << 1 | bits.bit((i + k * 8 + j) % n) as u8))
                .collect();
            if let Some(h) = gcr::decode(&raw).filter(|h| h[0] == 0x08) {
                out.push((h[2], [h[5], h[4]]));
            }
        }
        ones = 0;
    }
    out
}

/// Copy `src` onto `target` and check every sector and header ID.
fn check_copy(src: &[u8], id: [u8; 2], target: Disk) {
    let Some((roms, dos)) = roms() else { return };
    let mut c = C64::new(roms);
    for dev in [8, 9] {
        c.set_drive(dev, Some(dos.clone()));
        c.set_drive_config(dev, MechConfig::ideal());
    }
    c.attach_disk(8, Some(Disk::from_image(src).unwrap()));
    c.attach_disk(9, Some(target));
    let (result, secs) = copy(&mut c, 120);
    eprintln!("result {result:#04x} after {secs:.1} s");
    let disk = c.disk_mut(9).unwrap().clone();
    let mut bad = Vec::new();
    for t in 1..=35u8 {
        let ft = &disk.tracks[(t as usize - 1) * 2];
        let got = d64::read_sectors(ft, t);
        for (s, g) in got.iter().enumerate() {
            let o = d64::offset(t, s as u8);
            if g.as_deref() != Some(&src[o..o + 256]) {
                bad.push((t, s));
            }
        }
        let hs = headers(ft);
        assert_eq!(hs.len(), d64::sectors(t) as usize, "headers on track {t}");
        assert!(hs.iter().all(|h| h.1 == id), "header IDs on track {t}");
    }
    assert!(
        bad.is_empty(),
        "{} bad sectors, first {:?}",
        bad.len(),
        &bad[..bad.len().min(20)]
    );
    assert_eq!(result, 1, "result");
    // ~61 s on the stock layout; a slip means the pipeline stalls somewhere
    assert!(secs < 70.0, "copy took {secs:.1} s");
}

#[test]
fn copies_a_whole_disk_to_a_blank_one() {
    let src = noise_d64(0x1541, b"BC");
    check_copy(&src, *b"BC", Disk::blank());
}

#[test]
fn copies_over_a_formatted_disk_with_another_id() {
    let src = noise_d64(0x1541, b"BC");
    let old = Disk::from_image(&noise_d64(0x64, b"XY")).unwrap();
    check_copy(&src, *b"BC", old);
}
