//! PNG screenshots of the VIC-II framebuffer (palette applied here, not in the core).

use badline_core::c64::palette::{PaletteParams, colodore, colodore_ntsc};
use badline_core::c64::vic::{PAL, Timing};

/// Region of the raw framebuffer (PAL 504×312, NTSC 520×263); rows past the last line
/// wrap to the top (the NTSC visible crop spans the frame start).
#[derive(Clone, Copy, Debug)]
pub struct Crop {
    pub x: usize,
    pub y: usize,
    pub w: usize,
    pub h: usize,
}

impl Crop {
    /// Crop of the PAL framebuffer.
    pub fn by_name(name: &str) -> Result<Crop, String> {
        Self::for_timing(name, &PAL)
    }

    /// Crop by name for a VIC geometry.
    pub fn for_timing(name: &str, t: &Timing) -> Result<Crop, String> {
        Ok(match name {
            "visible" => Crop {
                x: t.column_of_x(t.visible_x),
                y: t.visible_y,
                w: t.visible_w,
                h: t.visible_h,
            },
            "full" => Crop {
                x: 0,
                y: 0,
                w: t.fb_width,
                h: t.lines as usize,
            },
            // The 320×200 display window (40 columns, 25 rows).
            "window" => Crop {
                x: t.column_of_x(24),
                y: 0x33,
                w: 320,
                h: 200,
            },
            n => return Err(format!("unknown crop: {n} (visible, full or window)")),
        })
    }
}

/// Encode a cropped, integer-scaled indexed PNG (Colodore palette) of a PAL frame.
pub fn png(fb: &[u8], crop: Crop, scale: usize) -> Result<Vec<u8>, String> {
    png_with(fb, crop, scale, colodore(PaletteParams::default()))
}

/// [`png`] of a frame of the machine with timing `t`: its frame width and the
/// Colodore palette of its video standard (NTSC machines: `colodore-ntsc`, like the
/// GUI's default palette).
pub fn png_of(fb: &[u8], t: &Timing, crop: Crop, scale: usize) -> Result<Vec<u8>, String> {
    let palette = if t.mains_hz == 60 {
        colodore_ntsc(PaletteParams::default())
    } else {
        colodore(PaletteParams::default())
    };
    png_stride(fb, t.fb_width, crop, scale, palette)
}

/// [`png`] with another palette.
pub fn png_with(
    fb: &[u8],
    crop: Crop,
    scale: usize,
    palette: [[u8; 3]; 16],
) -> Result<Vec<u8>, String> {
    png_stride(fb, PAL.fb_width, crop, scale, palette)
}

/// [`png_with`] for a frame of `width` columns.
/// Colours of the layer map PNG (#133): background dark, foreground white, border
/// grey, sprites 0-7 in distinct colours.
pub const LAYER_PALETTE: [[u8; 3]; 16] = [
    [24, 28, 48],
    [240, 240, 240],
    [96, 96, 96],
    [0, 0, 0],
    [0, 0, 0],
    [0, 0, 0],
    [0, 0, 0],
    [0, 0, 0],
    [230, 50, 50],
    [50, 200, 60],
    [60, 110, 240],
    [240, 200, 40],
    [200, 60, 220],
    [40, 210, 210],
    [250, 130, 30],
    [150, 230, 120],
];

/// PNG of a layer map ([`badline_core::c64::vic::Vic::last_layers`]).
pub fn layers_png(layers: &[u8], t: &Timing, crop: Crop, scale: usize) -> Result<Vec<u8>, String> {
    png_stride(layers, t.fb_width, crop, scale, LAYER_PALETTE)
}

pub fn png_stride(
    fb: &[u8],
    width: usize,
    crop: Crop,
    scale: usize,
    palette: [[u8; 3]; 16],
) -> Result<Vec<u8>, String> {
    let lines = fb.len() / width;
    let scale = scale.clamp(1, 8);
    let (w, h) = (crop.w * scale, crop.h * scale);
    let mut data = Vec::with_capacity(w * h);
    for y in 0..crop.h {
        let row = &fb[(crop.y + y) % lines * width + crop.x..][..crop.w];
        let line: Vec<u8> = row
            .iter()
            .flat_map(|&p| std::iter::repeat_n(p & 0x0F, scale))
            .collect();
        for _ in 0..scale {
            data.extend_from_slice(&line);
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
