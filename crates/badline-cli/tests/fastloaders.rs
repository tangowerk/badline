//! Fast-loader smoke tests (see `badline_cli::fastloaders`): CSDb releases with
//! common IRQ loaders autoload on the true-drive 1541 and reach the same frames as
//! recorded in `fastloaders-ref.txt`. Needs ROMs and the local images in
//! `testdata/fastloaders/` (not committed), else SKIPPED per demo.

use std::path::PathBuf;

use badline_cli::{fastloaders as fl, roms};

#[test]
fn fastloader_demos() {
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
    let root = repo.join("testdata/fastloaders");
    let refs = fl::parse_refs(include_str!("fastloaders-ref.txt"));
    let demos: Vec<&fl::Demo> = fl::DEMOS
        .iter()
        .filter(|d| {
            let ok = root.join(d.image).exists();
            if !ok {
                eprintln!("SKIPPED: {} ({}) not found", d.name, d.image);
            }
            ok
        })
        .collect();
    let failures: Vec<String> = std::thread::scope(|s| {
        let handles: Vec<_> = demos
            .iter()
            .map(|d| {
                let (c64, dos, root, refs) = (c64.clone(), dos.clone(), &root, &refs);
                s.spawn(move || {
                    let shots = match fl::run(root, d, c64, dos) {
                        Ok(s) => s,
                        Err(e) => return vec![format!("{}: {e}", d.name)],
                    };
                    shots
                        .iter()
                        .filter_map(|s| {
                            let want = refs
                                .iter()
                                .find(|r| r.0 == d.name && r.1 == s.cycle)
                                .map(|r| r.2);
                            (want != Some(s.hash)).then(|| {
                                format!(
                                    "{} ({}): frame {:016x}, expected {want:016x?}",
                                    fl::shot_name(d, s.cycle),
                                    d.loader,
                                    s.hash
                                )
                            })
                        })
                        .collect()
                })
            })
            .collect();
        handles
            .into_iter()
            .flat_map(|h| h.join().unwrap())
            .collect()
    });
    assert!(
        failures.is_empty(),
        "fast-loader frames differ (check target/fastloaders after `badline fastloaders`):\n{}",
        failures.join("\n")
    );
}
