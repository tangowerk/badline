//! Fast-loader smoke tests: freely distributed CSDb releases with common IRQ loaders,
//! autoloaded on a true-drive 1541 with reproducible mechanics
//! ([`MechConfig::ideal`]). Screenshots at fixed absolute cycles (counted from power-on)
//! are hashed and compared against `tests/fastloaders-ref.txt`; the reference hashes
//! were recorded by badline and checked once against x64sc frames at the same cycles
//! (`cargo xtask fastloaders-vice`: same demo part, no crash – exact pixel equality is
//! out of reach because x64sc's autostart types LOAD at a different cycle).
//!
//! The images live in `testdata/fastloaders/` (downloaded by hand from CSDb, never
//! committed).

use std::path::Path;

use badline_core::c64::{C64, Roms};
use badline_core::drive::{DosRom, MechConfig};

use crate::testprogs::{Frame, current_frame};

/// One release: image (relative to `testdata/fastloaders/`), keys typed through the
/// matrix at absolute cycles, and the cycles to take screenshots at.
pub struct Demo {
    pub name: &'static str,
    pub loader: &'static str,
    pub csdb: u32,
    pub image: &'static str,
    pub keys: &'static [(u64, &'static str)],
    pub shots: &'static [u64],
}

const M: u64 = 1_000_000;

pub const DEMOS: &[Demo] = &[
    Demo {
        name: "1m-lightyears",
        loader: "Krill",
        csdb: 17292,
        image: "krill/1000000M.D64",
        keys: &[(90 * M, "1")],
        shots: &[80 * M, 120 * M, 200 * M],
    },
    Demo {
        name: "shards-of-fancy",
        loader: "Spindle (pre-1.0)",
        csdb: 117358,
        image: "spindle/shards.d64",
        keys: &[],
        shots: &[60 * M, 120 * M, 200 * M],
    },
    Demo {
        name: "honey",
        loader: "Bitfire",
        csdb: 162542,
        image: "bitfire/honey.d64",
        keys: &[],
        shots: &[60 * M, 120 * M, 200 * M],
    },
    Demo {
        name: "omg-got-balls",
        loader: "Sparkle (pre-1.0)",
        csdb: 175653,
        image: "sparkle/omg.d64",
        keys: &[],
        shots: &[60 * M, 120 * M, 200 * M],
    },
    Demo {
        name: "hessian",
        loader: "Covert Bitops",
        csdb: 162632,
        image: "cadaver/hessian.d64",
        keys: &[],
        shots: &[60 * M, 120 * M, 200 * M],
    },
    Demo {
        name: "bunnies-in-trouble",
        loader: "Dreamload (unverified)",
        csdb: 99816,
        image: "dreamload/bunnies.d64",
        keys: &[],
        shots: &[60 * M, 120 * M, 200 * M],
    },
];

/// A screenshot taken at an absolute cycle.
pub struct Shot {
    pub cycle: u64,
    pub frame: Frame,
    pub hash: u64,
}

/// FNV-1a over the frame's colour indices (stable across Rust versions).
pub fn hash(frame: &[u8]) -> u64 {
    frame.iter().fold(0xcbf2_9ce4_8422_2325, |h, &b| {
        (h ^ b as u64).wrapping_mul(0x0100_0000_01b3)
    })
}

/// Boot, autoload the demo's image and take its screenshots.
pub fn run(root: &Path, demo: &Demo, roms: Roms, dos: DosRom) -> Result<Vec<Shot>, String> {
    let path = root.join(demo.image);
    let img = std::fs::read(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    let disk = badline_core::media::Disk::from_image(&img)?;
    let mut m = C64::new(roms);
    m.set_drive(8, Some(dos));
    m.set_drive_config(8, MechConfig::ideal());
    if !m.run_until_ready(5 * M) {
        return Err("C64 did not reach READY".into());
    }
    m.attach_disk(8, Some(disk));
    m.autoload(8, 100 * M)?;
    let mut keys = demo.keys.iter().peekable();
    let mut shots = Vec::new();
    for &at in demo.shots {
        while let Some(&&(kc, text)) = keys.peek()
            && kc <= at
        {
            m.run_cycles(kc.saturating_sub(m.cpu.cycles));
            m.type_keys(text);
            keys.next();
        }
        if m.cpu.cycles > at {
            return Err(format!("autoload ran past shot cycle {at}"));
        }
        m.run_cycles(at - m.cpu.cycles);
        let frame = current_frame(&m);
        shots.push(Shot {
            cycle: at,
            hash: hash(&frame),
            frame,
        });
    }
    Ok(shots)
}

/// Reference hashes: `<name>@<cycle> <hash hex>` per line.
pub fn parse_refs(text: &str) -> Vec<(String, u64, u64)> {
    text.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .filter_map(|l| {
            let (key, h) = l.split_once(' ')?;
            let (name, cycle) = key.split_once('@')?;
            Some((
                name.to_string(),
                cycle.parse().ok()?,
                u64::from_str_radix(h.trim(), 16).ok()?,
            ))
        })
        .collect()
}

/// Indexed PNG of a 384×272 frame (Pepto palette, like the testprogs references).
pub fn frame_png(frame: &[u8]) -> Result<Vec<u8>, String> {
    use badline_core::c64::vic::{VISIBLE_H, VISIBLE_W};
    let mut out = Vec::new();
    let mut enc = png::Encoder::new(&mut out, VISIBLE_W as u32, VISIBLE_H as u32);
    enc.set_color(png::ColorType::Indexed);
    enc.set_depth(png::BitDepth::Eight);
    enc.set_palette(crate::testprogs::PEPTO.concat());
    let mut writer = enc.write_header().map_err(|e| e.to_string())?;
    writer.write_image_data(frame).map_err(|e| e.to_string())?;
    writer.finish().map_err(|e| e.to_string())?;
    Ok(out)
}

/// File name stem of a shot: `<name>-<cycle in M>M`.
pub fn shot_name(demo: &Demo, cycle: u64) -> String {
    format!("{}-{}M", demo.name, cycle / M)
}
