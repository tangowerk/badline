//! NTSC smoke tests (#141 S2c): free CSDb releases made for NTSC machines (KC-approved
//! list in SPEC "NTSC smoke list", local in `testdata/ntsc/`, never committed) run on
//! the NTSC presets and must reach the frames in `ntsc-ref.txt` (checked by eye
//! against x64sc `-ntsc` when recorded). PRGs are injected and RUN, disk images
//! autoload on the true-drive 1541 with ideal mechanics (reproducible). Needs ROMs and
//! the files, else SKIPPED per title.
//! `BADLINE_NTSC_UPDATE=1 … -- --nocapture` prints fresh reference lines and writes
//! the frames to `target/ntsc-ref/`.

use std::path::{Path, PathBuf};

use badline_cli::testprogs::current_frame;
use badline_cli::{fastloaders as fl, roms, screenshot};
use badline_core::c64::palette;
use badline_core::c64::vic::VicModel;
use badline_core::c64::{C64, Roms};
use badline_core::drive::{DosRom, MechConfig};
use badline_core::media::Disk;

const M: u64 = 1_000_000;

/// (name, file in `testdata/ntsc/`, machine, shot cycle)
const TITLES: &[(&str, &str, VicModel, u64)] = &[
    ("cybernoid", "cybernoid.prg", VicModel::Mos6567R8, 40 * M),
    ("days-gone", "daysgone.prg", VicModel::Mos6567R8, 40 * M),
    ("4kaos", "4kaos.prg", VicModel::Mos6567R8, 40 * M),
    (
        "timercompare",
        "timercompare.prg",
        VicModel::Mos6567R8,
        40 * M,
    ),
    (
        "timercompare-r56a",
        "timercompare.prg",
        VicModel::Mos6567R56A,
        40 * M,
    ),
    (
        "timercompare-8562",
        "timercompare.prg",
        VicModel::Mos8562,
        40 * M,
    ),
    ("ntsc-ii", "ntsc2.d64", VicModel::Mos6567R8, 100 * M),
    ("ntsc-4plus", "ntsc4plus.d64", VicModel::Mos6567R8, 100 * M),
    (
        "ice-cream-castle",
        "icecream-s1.d64",
        VicModel::Mos6567R8,
        100 * M,
    ),
    (
        "final-frontier",
        "finalfrontier.d64",
        VicModel::Mos6567R8,
        100 * M,
    ),
];

#[test]
fn ntsc_smoke_frames() {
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
    let root = repo.join("testdata/ntsc");
    let refs = fl::parse_refs(include_str!("ntsc-ref.txt"));
    let update = std::env::var_os("BADLINE_NTSC_UPDATE").is_some();
    let failures: Vec<String> = std::thread::scope(|s| {
        let handles: Vec<_> = TITLES
            .iter()
            .filter(|t| {
                let ok = root.join(t.1).exists();
                if !ok {
                    eprintln!("SKIPPED: {} not found", t.1);
                }
                ok
            })
            .map(|&(name, file, vic, at)| {
                let (c64, dos, root, refs, repo) = (c64.clone(), dos.clone(), &root, &refs, &repo);
                s.spawn(move || {
                    let m = match run(&root.join(file), vic, at, c64, dos) {
                        Ok(m) => m,
                        Err(e) => return Some(format!("{name}: {e}")),
                    };
                    let frame = current_frame(&m);
                    let hash = fl::hash(&frame);
                    if update {
                        println!("{name}@{at} {hash:016x}");
                        let out = repo.join("target/ntsc-ref");
                        std::fs::create_dir_all(&out).unwrap();
                        let t = m.bus.vic.timing();
                        let (w, h) = (t.visible_w, t.visible_h);
                        let crop = screenshot::Crop { x: 0, y: 0, w, h };
                        let pal = palette::for_machine("colodore", true).unwrap();
                        let png = screenshot::png_stride(&frame, w, crop, 1, pal).unwrap();
                        std::fs::write(out.join(format!("{name}.png")), png).unwrap();
                    }
                    let want = refs.iter().find(|r| r.0 == name && r.1 == at).map(|r| r.2);
                    (want != Some(hash))
                        .then(|| format!("{name}: frame {hash:016x}, expected {want:016x?}"))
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
        "NTSC frames differ:\n{}",
        failures.join("\n")
    );
}

/// Boot the preset, start the PRG (RUN) or autoload the disk, run to `at`.
fn run(path: &Path, vic: VicModel, at: u64, roms: Roms, dos: DosRom) -> Result<C64, String> {
    let data = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut m = C64::new(roms);
    m.set_vic_model(vic);
    let disk = path.extension().is_some_and(|e| e == "d64");
    if disk {
        m.set_drive(8, Some(dos));
        m.set_drive_config(8, MechConfig::ideal());
    }
    if !m.run_until_ready(10 * M) {
        return Err("C64 did not reach READY".into());
    }
    if disk {
        m.attach_disk(8, Some(Disk::from_image(&data)?));
        m.autoload(8, 100 * M)?;
    } else {
        m.load_prg(&data)?;
        if !m.type_text("RUN\n", 50 * M) {
            return Err("RUN not consumed".into());
        }
    }
    m.run_cycles(at.saturating_sub(m.cpu.cycles));
    Ok(m)
}
