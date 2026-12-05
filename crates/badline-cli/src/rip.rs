//! Asset ripper output (#92): writes what `badline_core::c64::rip` found into a
//! directory – PNG previews (Colodore palette of the machine's video standard) next to
//! the C64 data files.

use std::path::{Path, PathBuf};

use badline_core::c64::C64;
use badline_core::c64::palette::{PaletteParams, colodore, colodore_ntsc};
use badline_core::c64::rip::{self, Image, Rip, RipOptions};

/// Indexed PNG of a ripped image, scaled by `scale`.
pub fn png(img: &Image, palette: [[u8; 3]; 16], scale: usize) -> Result<Vec<u8>, String> {
    let scale = scale.clamp(1, 8);
    let (w, h) = (img.width * scale, img.height * scale);
    let mut data = Vec::with_capacity(w * h);
    for y in 0..img.height {
        let row: Vec<u8> = img.pixels[y * img.width..][..img.width]
            .iter()
            .flat_map(|&p| std::iter::repeat_n(p & 15, scale))
            .collect();
        for _ in 0..scale {
            data.extend_from_slice(&row);
        }
    }
    let mut out = Vec::new();
    let mut enc = png::Encoder::new(&mut out, w as u32, h as u32);
    enc.set_color(png::ColorType::Indexed);
    enc.set_depth(png::BitDepth::Eight);
    enc.set_palette(palette.concat());
    let mut writer = enc.write_header().map_err(|e| e.to_string())?;
    writer.write_image_data(&data).map_err(|e| e.to_string())?;
    writer.finish().map_err(|e| e.to_string())?;
    Ok(out)
}

/// Palette of `c64`'s video standard.
pub fn palette_of(c64: &C64) -> [[u8; 3]; 16] {
    if c64.bus.vic.timing().mains_hz == 60 {
        colodore_ntsc(PaletteParams::default())
    } else {
        colodore(PaletteParams::default())
    }
}

/// Rip `c64` (on clones) and write the result into `dir` (created if needed).
/// Returns the summary and the written files.
pub fn rip_to_dir(c64: &C64, opts: &RipOptions, dir: &Path) -> Result<(Rip, Vec<PathBuf>), String> {
    let r = rip::rip(c64, opts);
    let files = write(&r, dir, palette_of(c64))?;
    Ok((r, files))
}

/// Write the files of a rip: `summary.txt`, per charset `charset-XXXX.png/.prg`, per
/// bitmap `bitmap-XXXX.png` + `.koa` (multicolor) or `.hires.prg`, `sprites.png` +
/// `sprites.bin` (64-byte blocks), `music.sid`. Character ROM sets are only listed.
pub fn write(r: &Rip, dir: &Path, palette: [[u8; 3]; 16]) -> Result<Vec<PathBuf>, String> {
    std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let mut files = Vec::new();
    let mut put = |name: String, data: &[u8]| -> Result<(), String> {
        let p = dir.join(name);
        std::fs::write(&p, data).map_err(|e| format!("{}: {e}", p.display()))?;
        files.push(p);
        Ok(())
    };
    put("summary.txt".into(), r.summary().as_bytes())?;
    for c in r.charsets.iter().filter(|c| !c.rom) {
        let tag = format!(
            "charset-{:04x}{}{}",
            c.addr,
            if c.multicolor { "-mc" } else { "" },
            if c.ecm { "-ecm" } else { "" }
        );
        put(format!("{tag}.png"), &png(&c.sheet(), palette, 2)?)?;
        put(format!("{tag}.prg"), &c.prg())?;
    }
    for b in &r.bitmaps {
        let tag = format!("bitmap-{:04x}", b.bitmap_addr);
        put(format!("{tag}.png"), &png(&b.image(), palette, 1)?)?;
        put(format!("{tag}.{}", b.extension()), &b.file())?;
    }
    if !r.sprites.is_empty() {
        put(
            "sprites.png".into(),
            &png(
                &rip::sprite_sheet(&r.sprites, rip::sheet_background(&r.sprites)),
                palette,
                2,
            )?,
        )?;
        put("sprites.bin".into(), &rip::sprite_blocks(&r.sprites))?;
    }
    if let Some(s) = &r.sid {
        put("music.sid".into(), &s.psid)?;
    }
    Ok(files)
}

/// A fresh numbered directory `<base>/rip-<name>-NNNN`.
pub fn next_dir(base: &Path, name: &str) -> PathBuf {
    let clean: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' {
                c.to_ascii_lowercase()
            } else {
                '_'
            }
        })
        .collect();
    let clean = if clean.is_empty() {
        "c64".into()
    } else {
        clean
    };
    (1..10000)
        .map(|n| base.join(format!("rip-{clean}-{n:04}")))
        .find(|p| !p.exists())
        .unwrap_or_else(|| base.join(format!("rip-{clean}")))
}
