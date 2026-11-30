//! HLS copy protection check (VICE `drive/hls-protection`) on more tracks than the
//! test list uses (track 17 only) and at several start phases. The drive code counts
//! bytes between syncs with a `BVC` loop and polls SYNC once per byte: the header
//! sync must be missed and the data sync caught, which pins the latency from BYTE
//! READY over SO to the V flag (one cycle, see `Cpu::tick`). Tracks ≥ 18 use a longer
//! delay and the second reference table.
//! Needs ROMs and `cargo xtask fetch`; skipped otherwise.

mod common;

use badline_core::c64::C64;
use badline_core::drive::MechConfig;
use badline_core::media::Disk;
use common::{load_dos_rom, load_roms, repo_dir};

#[test]
fn hls_protection_all_phases_and_tracks() {
    let dir = repo_dir().join("testdata/testprogs/drive/hls-protection");
    let (Some(roms), Some(dos), Ok(prg), Ok(g64)) = (
        load_roms(),
        load_dos_rom(),
        std::fs::read(dir.join("hlstest.prg")),
        std::fs::read(dir.join("hlstest.g64")),
    ) else {
        return;
    };
    let mut boot = C64::new(roms);
    boot.set_drive(8, Some(dos));
    boot.set_drive_config(8, MechConfig::ideal());
    assert!(boot.run_until_ready(5_000_000));
    // The track number sits in front of the M-E command string ("E-M" reversed).
    let trk_at = prg
        .windows(6)
        .position(|w| w[0] == 17 && w[3..] == [0x45, 0x2D, 0x4D])
        .expect("track byte");
    let mut failed = Vec::new();
    for track in [17u8, 18, 21, 24] {
        for shift in [0u64, 1237, 2474, 3711] {
            let mut prg = prg.clone();
            prg[trk_at] = track;
            let mut m = boot.clone();
            m.run_cycles(shift);
            assert!(m.attach_disk(8, Some(Disk::from_image(&g64).unwrap())));
            m.load_prg(&prg).unwrap();
            m.type_text_buffered("RUN\n", 1_000_000);
            let limit = m.cpu.cycles + 12_000_000;
            while m.bus.exit_code.is_none() && m.cpu.cycles < limit {
                m.tick();
            }
            if m.bus.exit_code != Some(0) {
                failed.push((track, shift, m.bus.exit_code));
            }
        }
    }
    assert!(failed.is_empty(), "failed (track, shift, exit): {failed:?}");
}
