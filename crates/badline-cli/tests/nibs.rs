//! Copy-protected NIB/NBZ smoke tests: C64 Preservation Project dumps (KC-approved
//! list in SPEC "Decisions (remaining P1 work)", local in `testdata/nib/`, never
//! committed) autoload on the true-drive 1541 and must reach
//! the frames in `nibs-ref.txt` (title screens or intros, checked by eye when
//! recorded). The drive runs the default mechanics (seeded wobble and read noise –
//! deterministic): Cyan 2 needs the read noise of unformatted areas, like a real
//! drive. Needs ROMs and the images, else SKIPPED per title.
//! `BADLINE_NIBS_UPDATE=1 … -- --nocapture` prints fresh reference lines and writes
//! the frames to `target/nibs-ref/`.

use std::path::PathBuf;

use badline_cli::testprogs::current_frame;
use badline_cli::{fastloaders as fl, roms, screenshot};
use badline_core::c64::vic::{FB_WIDTH, VISIBLE_H, VISIBLE_W};
use badline_core::c64::{C64, Roms};
use badline_core::drive::{DosRom, MechConfig};
use badline_core::media::Disk;

const M: u64 = 1_000_000;

/// (name, image in `testdata/nib/`, protection, shot cycle)
const NIBS: &[(&str, &str, &str, u64)] = &[
    (
        "defender-of-the-crown",
        "defender_of_the_crown_s1cinemaware_1987vmax2.nbz",
        "V-Max 2",
        150 * M,
    ),
    (
        "bubble-bobble-taito",
        "bubble_bobbletaito_1988vmax3.nbz",
        "V-Max 3",
        250 * M,
    ),
    (
        "krakout",
        "krakoutgremlin_1987palcyan1.nbz",
        "Cyan 1",
        150 * M,
    ),
    (
        "golden-axe",
        "golden_axe_s1probe_1989cyan2pal.nbz",
        "Cyan 2",
        150 * M,
    ),
    (
        "turrican-ii",
        "turrican_ii_s1rainbow_arts_1991.nbz",
        "Radwar",
        150 * M,
    ),
    (
        "bubble-bobble-firebird",
        "bubble_bobblefirebird_1987pal.nbz",
        "Securispeed",
        150 * M,
    ),
    (
        "last-ninja-iii",
        "last_ninja_iii_s1system_3_1991pal.nbz",
        "weak bits",
        150 * M,
    ),
    ("archon-ii", "archon_iiea_1985pal.nbz", "fat track", 400 * M),
    (
        "denaris",
        "denaris_s1rainbow_arts_1988pal.nbz",
        "Rainbow Arts",
        150 * M,
    ),
    (
        "color-me",
        "color_memindscape_1985.nbz",
        "sync lengths",
        150 * M,
    ),
];

#[test]
fn nib_smoke_frames() {
    let repo = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    let rom_dir = std::env::var_os("BADLINE_ROMS")
        .map(PathBuf::from)
        .unwrap_or_else(|| repo.join("roms"));
    let (Ok(c64), Ok(dos)) = (
        roms::load(&rom_dir),
        roms::load_dos(&rom_dir, roms::DriveModel::Ii),
    ) else {
        eprintln!("SKIPPED: ROMs not found in {}", rom_dir.display());
        return;
    };
    let root = repo.join("testdata/nib");
    let refs = fl::parse_refs(include_str!("nibs-ref.txt"));
    let update = std::env::var_os("BADLINE_NIBS_UPDATE").is_some();
    let failures: Vec<String> = std::thread::scope(|s| {
        let handles: Vec<_> = NIBS
            .iter()
            .filter(|n| {
                let ok = root.join(n.1).exists();
                if !ok {
                    eprintln!("SKIPPED: {} not found", n.1);
                }
                ok
            })
            .map(|&(name, image, prot, at)| {
                let (c64, dos, root, refs, repo) = (c64.clone(), dos.clone(), &root, &refs, &repo);
                s.spawn(move || {
                    let shot = match run(&root.join(image), at, c64, dos) {
                        Ok(s) => s,
                        Err(e) => return Some(format!("{name}: {e}")),
                    };
                    if update {
                        println!("{name}@{at} {:016x}", shot.1);
                        let out = repo.join("target/nibs-ref");
                        std::fs::create_dir_all(&out).unwrap();
                        // The frame is the visible crop: put it into a framebuffer-sized
                        // buffer for the PNG encoder.
                        let (w, h) = (VISIBLE_W, VISIBLE_H);
                        let mut fb = vec![0u8; FB_WIDTH * h];
                        for y in 0..h {
                            fb[y * FB_WIDTH..][..w].copy_from_slice(&shot.0[y * w..][..w]);
                        }
                        let crop = screenshot::Crop { x: 0, y: 0, w, h };
                        let png = screenshot::png(&fb, crop, 1).unwrap();
                        std::fs::write(out.join(format!("{name}.png")), png).unwrap();
                    }
                    let want = refs.iter().find(|r| r.0 == name && r.1 == at).map(|r| r.2);
                    (want != Some(shot.1)).then(|| {
                        format!(
                            "{name} ({prot}): frame {:016x}, expected {want:016x?}",
                            shot.1
                        )
                    })
                })
            })
            .collect();
        handles
            .into_iter()
            .filter_map(|h| h.join().unwrap())
            .collect()
    });
    assert!(
        update || failures.is_empty(),
        "NIB frames differ:\n{}",
        failures.join("\n")
    );
}

/// Boot, attach the image, autoload and run to `at`: (frame, hash).
fn run(path: &std::path::Path, at: u64, roms: Roms, dos: DosRom) -> Result<(Vec<u8>, u64), String> {
    let img = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let disk = Disk::from_image(&img)?;
    let mut m = C64::new(roms);
    m.set_drive(8, Some(dos));
    m.set_drive_config(8, MechConfig::default());
    if !m.run_until_ready(5 * M) {
        return Err("C64 did not reach READY".into());
    }
    m.attach_disk(8, Some(disk));
    m.autoload(8, 100 * M)?;
    m.run_cycles(at.saturating_sub(m.cpu.cycles));
    let frame = current_frame(&m);
    let h = fl::hash(&frame);
    Ok((frame, h))
}
