//! Koala Painter pictures (#6, M16): any PNG → Koala data (160×200 multicolor
//! bitmap: per 4×8 cell the background plus three colours), and a self-starting
//! viewer PRG for Koala data, so a dropped picture shows on the C64.
//!
//! Conversion: the picture is fitted into the 320×200 screen at the PAL pixel
//! aspect (letterboxed in black), box-filtered down to 160×200 double-wide pixels,
//! and matched against the Colodore palette in OKLab. The background is the
//! colour most pixels are nearest to; each cell then takes the three colours that
//! minimise its error together with the background. A light 4×4 ordered dither
//! blends between a pixel's two nearest cell colours only where it sits close to
//! halfway between them.

use badline_core::c64::palette::{PaletteParams, colodore};

/// Koala file without load address: bitmap, screen RAM, colour RAM, background.
pub const KOALA_LEN: usize = 8000 + 1000 + 1000 + 1;
/// Load address of Koala files.
pub const KOALA_ADDR: u16 = 0x6000;
/// The 320×200 screen's pixel aspect on PAL (width / height of one hires pixel).
const PAL_ASPECT: f64 = 0.9365;

/// Koala data (with the 2-byte load address $6000, as `.koa` files store it).
pub fn png_to_koala(png: &[u8]) -> Result<Vec<u8>, String> {
    let (w, h, rgb) = decode(png)?;
    let pixels = resample(w, h, &rgb);
    let pal = palette_lab();
    let mut out = vec![0u8, 0x60];
    out.extend_from_slice(&quantise(&pixels, &pal));
    Ok(out)
}

/// A self-starting PRG (BASIC `SYS` line) that shows Koala data (`koa` with or
/// without its load address).
pub fn viewer_prg(koa: &[u8]) -> Result<Vec<u8>, String> {
    let data = match koa.len() {
        KOALA_LEN => koa,
        n if n == KOALA_LEN + 2 && koa[..2] == [0x00, 0x60] => &koa[2..],
        n => return Err(format!("not a Koala picture ({n} bytes, want {KOALA_LEN})")),
    };
    const BASE: usize = 0x0801;
    let at = |addr: usize| addr - BASE + 2;
    let mut prg = vec![0u8; at(KOALA_ADDR as usize + KOALA_LEN)];
    prg[..2].copy_from_slice(&[0x01, 0x08]);
    // 10 SYS2061
    prg[2..2 + 12].copy_from_slice(&[
        0x0B, 0x08, 0x0A, 0x00, 0x9E, b'2', b'0', b'6', b'1', 0x00, 0x00, 0x00,
    ]);
    let code = viewer_code();
    prg[at(0x080D)..at(0x080D) + code.len()].copy_from_slice(&code);
    let k = at(KOALA_ADDR as usize);
    prg[k..k + KOALA_LEN].copy_from_slice(data);
    Ok(prg)
}

/// Viewer at $080D: VIC bank 1, bitmap $6000, screen $4000 (copied from $7F40),
/// colour RAM from $8328, background from $8710, black border; then waits forever with
/// interrupts off (the KERNAL cursor would write into colour RAM).
fn viewer_code() -> Vec<u8> {
    let mut c = vec![
        0x78, // SEI
        0xA9, 0x3B, 0x8D, 0x11, 0xD0, // bitmap mode, display on
        0xA9, 0x18, 0x8D, 0x16, 0xD0, // multicolor, 40 columns
        0xA9, 0x08, 0x8D, 0x18, 0xD0, // screen +$0000, bitmap +$2000
        0xAD, 0x00, 0xDD, 0x29, 0xFC, 0x09, 0x02, 0x8D, 0x00, 0xDD, // bank $4000
        0xAD, 0x10, 0x87, 0x8D, 0x21, 0xD0, // background
        0xA9, 0x00, 0x8D, 0x20, 0xD0, // black border (matches the letterbox bars)
        0xA2, 0x00, // LDX #0
    ];
    let lp = c.len();
    for page in 0..4u8 {
        // LDA $7F40+page*256,X / STA $4000+page*256,X
        let src = 0x7F40u16 + page as u16 * 256;
        c.extend_from_slice(&[0xBD, src as u8, (src >> 8) as u8, 0x9D, 0x00, 0x40 + page]);
    }
    for page in 0..4u8 {
        let src = 0x8328u16 + page as u16 * 256;
        c.extend_from_slice(&[0xBD, src as u8, (src >> 8) as u8, 0x9D, 0x00, 0xD8 + page]);
    }
    c.push(0xE8); // INX
    let off = lp as isize - (c.len() as isize + 2);
    c.extend_from_slice(&[0xD0, off as i8 as u8]); // BNE loop
    let here = 0x080D + c.len() as u16;
    c.extend_from_slice(&[0x4C, here as u8, (here >> 8) as u8]); // JMP *
    c
}

/// PNG → (width, height, RGB8).
fn decode(png_data: &[u8]) -> Result<(usize, usize, Vec<[u8; 3]>), String> {
    let mut dec = png::Decoder::new(std::io::Cursor::new(png_data));
    dec.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = dec.read_info().map_err(|e| format!("PNG: {e}"))?;
    let mut buf = vec![0; reader.output_buffer_size().ok_or("PNG too large")?];
    let info = reader
        .next_frame(&mut buf)
        .map_err(|e| format!("PNG: {e}"))?;
    let (w, h) = (info.width as usize, info.height as usize);
    let ch = match info.color_type {
        png::ColorType::Grayscale => 1,
        png::ColorType::GrayscaleAlpha => 2,
        png::ColorType::Rgb => 3,
        png::ColorType::Rgba => 4,
        png::ColorType::Indexed => return Err("PNG: palette not expanded".into()),
    };
    let mut rgb = Vec::with_capacity(w * h);
    for y in 0..h {
        let row = &buf[y * info.line_size..][..w * ch];
        for x in 0..w {
            let p = &row[x * ch..][..ch];
            let (c, a) = match ch {
                1 => ([p[0]; 3], 255),
                2 => ([p[0]; 3], p[1]),
                3 => ([p[0], p[1], p[2]], 255),
                _ => ([p[0], p[1], p[2]], p[3]),
            };
            // Transparency over black.
            let k = a as u32;
            rgb.push(c.map(|v| (v as u32 * k / 255) as u8));
        }
    }
    if w == 0 || h == 0 {
        return Err("PNG: empty picture".into());
    }
    Ok((w, h, rgb))
}

/// Fit the picture into the 320×200 screen (PAL aspect, black bars) and average it
/// down to 160×200 double-wide pixels; linear-light RGB 0..1.
fn resample(w: usize, h: usize, rgb: &[[u8; 3]]) -> Vec<[f64; 3]> {
    // Screen in square display units.
    let (sw, sh) = (320.0 * PAL_ASPECT, 200.0);
    let k = (sw / w as f64).min(sh / h as f64);
    let (dw, dh) = (w as f64 * k, h as f64 * k);
    let (ox, oy) = ((sw - dw) / 2.0, (sh - dh) / 2.0);
    let mut out = vec![[0.0; 3]; 160 * 200];
    for py in 0..200 {
        for px in 0..160 {
            // Target pixel in display units → source rectangle.
            let x0 = (px as f64 * 2.0 * PAL_ASPECT - ox) / k;
            let x1 = ((px + 1) as f64 * 2.0 * PAL_ASPECT - ox) / k;
            let y0 = (py as f64 - oy) / k;
            let y1 = ((py + 1) as f64 - oy) / k;
            let (sx0, sx1) = (
                x0.floor().max(0.0) as usize,
                (x1.ceil().max(0.0) as usize).min(w),
            );
            let (sy0, sy1) = (
                y0.floor().max(0.0) as usize,
                (y1.ceil().max(0.0) as usize).min(h),
            );
            let mut sum = [0.0; 3];
            let mut n = 0.0;
            for sy in sy0..sy1 {
                for sx in sx0..sx1 {
                    let c = rgb[sy * w + sx];
                    for i in 0..3 {
                        sum[i] += lin(c[i]);
                    }
                    n += 1.0;
                }
            }
            // Inside the picture only (bars stay black); a pixel centre test keeps
            // the edge sharp.
            let cx = (x0 + x1) / 2.0;
            let cy = (y0 + y1) / 2.0;
            if n > 0.0 && cx >= 0.0 && cy >= 0.0 && cx < w as f64 && cy < h as f64 {
                out[py * 160 + px] = sum.map(|s| s / n);
            }
        }
    }
    out
}

/// Linear RGB → OKLab.
fn oklab(c: [f64; 3]) -> [f64; 3] {
    let [r, g, b] = c;
    let l = 0.4122214708 * r + 0.5363325363 * g + 0.0514459929 * b;
    let m = 0.2119034982 * r + 0.6806995451 * g + 0.1073969566 * b;
    let s = 0.0883024619 * r + 0.2817188376 * g + 0.6299787005 * b;
    let (l, m, s) = (l.cbrt(), m.cbrt(), s.cbrt());
    [
        0.2104542553 * l + 0.7936177850 * m - 0.0040720468 * s,
        1.9779984951 * l - 2.4285922050 * m + 0.4505937099 * s,
        0.0259040371 * l + 0.7827717662 * m - 0.8086757660 * s,
    ]
}

fn palette_lab() -> [[f64; 3]; 16] {
    palette_linear().map(oklab)
}

/// Chroma weight in colour distances: the C64 palette is desaturated, plain OKLab
/// distances let a mid grey beat the matching hue.
const CHROMA: f64 = 2.0;

/// Squared OKLab distance with weighted chroma.
fn dist(a: [f64; 3], b: [f64; 3]) -> f64 {
    let d = [a[0] - b[0], (a[1] - b[1]) * CHROMA, (a[2] - b[2]) * CHROMA];
    d.iter().map(|v| v * v).sum()
}

/// Linear-light palette (dither mixing happens in light, not in OKLab).
fn palette_linear() -> [[f64; 3]; 16] {
    colodore(PaletteParams::default()).map(|c| c.map(lin))
}

fn lin(v: u8) -> f64 {
    let c = v as f64 / 255.0;
    if c <= 0.04045 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

/// 4×4 Bayer thresholds 0..1.
const BAYER: [[u8; 4]; 4] = [[0, 8, 2, 10], [12, 4, 14, 6], [3, 11, 1, 9], [15, 7, 13, 5]];

/// 160×200 linear RGB → Koala data (bitmap, screen, colour, background).
fn quantise(pixels: &[[f64; 3]], pal: &[[f64; 3]; 16]) -> Vec<u8> {
    let lin_pal = palette_linear();
    let lab: Vec<[f64; 3]> = pixels.iter().map(|&p| oklab(p)).collect();
    let d: Vec<[f64; 16]> = lab
        .iter()
        .map(|&p| std::array::from_fn(|c| dist(p, pal[c])))
        .collect();
    // Background: the colour most pixels are nearest to.
    let mut votes = [0usize; 16];
    for dd in &d {
        let best = (0..16).min_by(|&a, &b| dd[a].total_cmp(&dd[b])).unwrap();
        votes[best] += 1;
    }
    let bg = (0..16).max_by_key(|&c| (votes[c], 16 - c)).unwrap();
    let mut bitmap = vec![0u8; 8000];
    let mut screen = vec![0u8; 1000];
    let mut color = vec![0u8; 1000];
    for cell in 0..1000 {
        let (cx, cy) = (cell % 40, cell / 40);
        let idx = |i: usize| (cy * 8 + i / 4) * 160 + cx * 4 + i % 4;
        // Best three colours besides the background (ties → lower colour numbers).
        let others: Vec<usize> = (0..16).filter(|&c| c != bg).collect();
        let mut best = (f64::INFINITY, [bg; 3]);
        for a in 0..others.len() {
            for b in a + 1..others.len() {
                for c in b + 1..others.len() {
                    let set = [others[a], others[b], others[c]];
                    let err: f64 = (0..32)
                        .map(|i| {
                            let dd = &d[idx(i)];
                            dd[bg].min(dd[set[0]]).min(dd[set[1]]).min(dd[set[2]])
                        })
                        .sum();
                    if err < best.0 - 1e-12 {
                        best = (err, set);
                    }
                }
            }
        }
        let cols = [bg, best.1[0], best.1[1], best.1[2]];
        screen[cell] = ((cols[1] as u8) << 4) | cols[2] as u8;
        color[cell] = cols[3] as u8;
        for row in 0..8 {
            let mut byte = 0u8;
            for col in 0..4 {
                let i = row * 4 + col;
                let p = idx(i);
                let dd = &d[p];
                let mut order = [0usize, 1, 2, 3];
                order.sort_by(|&a, &b| dd[cols[a]].total_cmp(&dd[cols[b]]));
                let (n1, n2) = (order[0], order[1]);
                // Position of the pixel between its two nearest colours (0 = at
                // the nearest): projection onto the segment in linear light, where
                // a dither pattern mixes.
                let (p1, p2) = (lin_pal[cols[n1]], lin_pal[cols[n2]]);
                let seg = [p2[0] - p1[0], p2[1] - p1[1], p2[2] - p1[2]];
                let len: f64 = seg.iter().map(|v| v * v).sum();
                let t = if len > 0.0 {
                    let v = pixels[p];
                    ((v[0] - p1[0]) * seg[0] + (v[1] - p1[1]) * seg[1] + (v[2] - p1[2]) * seg[2])
                        / len
                } else {
                    0.0
                };
                let th = 0.25
                    + 0.25 * (BAYER[(cy * 8 + row) % 4][(cx * 4 + col) % 4] as f64 + 0.5) / 16.0;
                let pick = if t > th { n2 } else { n1 };
                byte |= (pick as u8) << (6 - 2 * col);
            }
            bitmap[cell * 8 + row] = byte;
        }
    }
    let mut out = bitmap;
    out.extend_from_slice(&screen);
    out.extend_from_slice(&color);
    out.push(bg as u8);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn png_of(w: u32, h: u32, f: impl Fn(u32, u32) -> [u8; 3]) -> Vec<u8> {
        let mut out = Vec::new();
        {
            let mut e = png::Encoder::new(&mut out, w, h);
            e.set_color(png::ColorType::Rgb);
            e.set_depth(png::BitDepth::Eight);
            let mut wr = e.write_header().unwrap();
            let mut data = Vec::new();
            for y in 0..h {
                for x in 0..w {
                    data.extend_from_slice(&f(x, y));
                }
            }
            wr.write_image_data(&data).unwrap();
        }
        out
    }

    #[test]
    fn palette_picture_converts_exactly() {
        // A 320×200 picture made of palette colours in vertical stripes 8 px wide
        // (4 Koala pixels, one cell wide): every cell is one colour.
        let pal = colodore(PaletteParams::default());
        // Square-pixel source with the PAL aspect: 300×200 maps 1:1 onto the
        // screen width.
        let png = png_of(300, 200, |x, _| {
            let cell = (x as f64 / (300.0 / 40.0)) as usize;
            pal[cell % 16]
        });
        let koa = png_to_koala(&png).unwrap();
        assert_eq!(koa.len(), KOALA_LEN + 2);
        let k = &koa[2..];
        let bg = k[10000] as usize;
        // Check the cell centres: the pixel's colour is the stripe's.
        for cx in 1..39 {
            let want = cx % 16;
            let byte = k[cx * 8 + 3]; // cell row 0, raster 3
            let bits = (byte >> 2) & 3; // pixel 2 of 4
            let scr = k[8000 + cx];
            let got = match bits {
                0 => bg,
                1 => (scr >> 4) as usize,
                2 => (scr & 15) as usize,
                _ => k[9000 + cx] as usize,
            };
            assert_eq!(got, want, "cell {cx}");
        }
    }

    #[test]
    fn viewer_prg_layout() {
        let mut koa = vec![0u8, 0x60];
        koa.extend((0..KOALA_LEN).map(|i| i as u8));
        let prg = viewer_prg(&koa).unwrap();
        assert_eq!(&prg[..2], &[0x01, 0x08]);
        assert_eq!(prg.len(), 2 + 0x6000 + KOALA_LEN - 0x0801);
        let at = |a: usize| prg[a - 0x0801 + 2];
        assert_eq!(at(0x6000), 0);
        assert_eq!(at(0x8710), (KOALA_LEN - 1) as u8);
        // Code fits below the bank that gets overwritten.
        assert!(0x080D + viewer_code().len() < 0x4000);
        assert!(viewer_prg(&[0; 100]).is_err());
    }
}
