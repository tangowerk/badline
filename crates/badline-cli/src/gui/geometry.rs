//! Frame geometry per VIC-II model for the GUI (#141 S2c): frames are published
//! with their rows rotated so that no crop wraps past the last raster line (the NTSC
//! visible crop runs from line 28 into the next frame's first lines), the texture
//! holds the largest frame, and each model has its pixel aspect.

use badline_core::c64::vic::{Timing, VicModel};

use crate::screenshot::Crop;

/// Texture size: the widest (6567R8: 65 cycles × 8) and tallest (PAL: 312) frame.
pub const MAX_W: usize = 520;
pub const MAX_H: usize = 312;

/// PAL pixel aspect ratio (width / height of one C64 pixel: 7.88 MHz dot clock
/// against the 14.75 MHz square-pixel rate, lines not interlaced).
pub const PAL_ASPECT: f64 = 0.9365;
/// NTSC pixel aspect ratio (8.18 MHz dot clock against 12.27 MHz square pixels).
pub const NTSC_ASPECT: f64 = 0.75;

pub fn aspect(model: VicModel) -> f64 {
    if model.is_ntsc() {
        NTSC_ASPECT
    } else {
        PAL_ASPECT
    }
}

/// Raster line shown in the published frame's first row.
pub fn rotation(t: &Timing) -> usize {
    (t.visible_y + t.visible_h).saturating_sub(t.lines as usize)
}

/// Crop by name in the published (rotated) frame of `model`.
/// `smart` (#27) gives the visible crop – its bounds; the renderer narrows it.
pub fn crop(name: &str, model: VicModel) -> Result<Crop, String> {
    let t = model.timing();
    let name = if name == "smart" { "visible" } else { name };
    let mut c = Crop::for_timing(name, t)?;
    if name != "full" {
        let lines = t.lines as usize;
        c.y = (c.y + lines - rotation(t)) % lines;
    }
    Ok(c)
}

/// The published copy of a finished frame (`fb`: raw framebuffer of `t`).
pub fn frame_pixels(fb: &[u8], t: &Timing) -> Box<[u8]> {
    let split = rotation(t) * t.fb_width;
    let mut out = Vec::with_capacity(fb.len());
    out.extend_from_slice(&fb[split..]);
    out.extend_from_slice(&fb[..split]);
    out.into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crops_fit_the_rotated_frame_of_every_model() {
        for model in VicModel::ALL {
            let t = model.timing();
            assert!(t.fb_width <= MAX_W && t.lines as usize <= MAX_H);
            for name in ["visible", "full", "window", "smart"] {
                let c = crop(name, model).unwrap();
                assert!(c.x + c.w <= t.fb_width, "{model:?} {name}");
                assert!(c.y + c.h <= t.lines as usize, "{model:?} {name}");
            }
        }
        // PAL frames are published as they are.
        assert_eq!(rotation(VicModel::Mos6569.timing()), 0);
    }

    #[test]
    fn rotated_frame_keeps_the_visible_picture() {
        let model = VicModel::Mos6567R8;
        let t = model.timing();
        let fb: Vec<u8> = (0..t.fb_width * t.lines as usize)
            .map(|i| (i / t.fb_width) as u8)
            .collect();
        let rot = frame_pixels(&fb, t);
        let c = crop("visible", model).unwrap();
        let wrapped = Crop::for_timing("visible", t).unwrap();
        for y in 0..c.h {
            let line = (wrapped.y + y) % t.lines as usize;
            assert_eq!(rot[(c.y + y) * t.fb_width + c.x], line as u8);
        }
    }
}
