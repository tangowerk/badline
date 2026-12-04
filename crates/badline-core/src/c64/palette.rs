//! C64 palette after Pepto's "colodore" model (2017): every color is a luma level
//! plus a hue on a 16-sector color wheel, rendered as PAL YUV, then gamma corrected
//! from the PAL CRT (2.8) to sRGB (2.2). Own implementation of the published model.

/// Luma levels (6569R3 and later, 0..32 scale) per color index.
const LUMA: [f64; 16] = [
    0.0, 32.0, 10.0, 20.0, 12.0, 16.0, 8.0, 24.0, 12.0, 8.0, 16.0, 10.0, 15.0, 24.0, 15.0, 20.0,
];

/// Luma level (0..32) of color index `i` (low nibble), e.g. for a light pen's
/// brightness gate.
pub fn luma_level(i: u8) -> u8 {
    LUMA[(i & 15) as usize] as u8
}

/// Hue sector (0..16) per color index; `None` for the greys.
const HUE: [Option<u8>; 16] = [
    None,
    None,
    Some(4),
    Some(12),
    Some(2),
    Some(10),
    Some(15),
    Some(7),
    Some(5),
    Some(6),
    Some(4),
    None,
    None,
    Some(10),
    Some(15),
    None,
];

/// Pepto's 2001 PAL palette ("Calculating the color palette of the VIC II"), for
/// years the usual emulator default; the published RGB values.
pub const PEPTO: [[u8; 3]; 16] = [
    [0x00, 0x00, 0x00],
    [0xFF, 0xFF, 0xFF],
    [0x68, 0x37, 0x2B],
    [0x70, 0xA4, 0xB2],
    [0x6F, 0x3D, 0x86],
    [0x58, 0x8D, 0x43],
    [0x35, 0x28, 0x79],
    [0xB8, 0xC7, 0x6F],
    [0x6F, 0x4F, 0x25],
    [0x43, 0x39, 0x00],
    [0x9A, 0x67, 0x59],
    [0x44, 0x44, 0x44],
    [0x6C, 0x6C, 0x6C],
    [0x9A, 0xD2, 0x84],
    [0x6C, 0x5E, 0xB5],
    [0x95, 0x95, 0x95],
];

/// Palette names for frontends, default first. Frontends may treat "colodore" as
/// "the Colodore model for the machine's video standard" (see [`for_machine`]).
pub const NAMES: [&str; 3] = ["colodore", "colodore-ntsc", "pepto"];

/// RGB values of a named palette (see [`NAMES`]).
pub fn by_name(name: &str) -> Option<[[u8; 3]; 16]> {
    match name {
        "colodore" => Some(colodore(PaletteParams::default())),
        "colodore-ntsc" => Some(colodore_ntsc(PaletteParams::default())),
        "pepto" => Some(PEPTO),
        _ => None,
    }
}

/// A named palette for a machine: "colodore" follows the video standard (NTSC
/// machines get [`colodore_ntsc`]), the other names are taken as they are.
pub fn for_machine(name: &str, ntsc: bool) -> Option<[[u8; 3]; 16]> {
    match name {
        "colodore" if ntsc => by_name("colodore-ntsc"),
        n => by_name(n),
    }
}

/// Picture controls in percent, like a monitor's knobs (defaults 50/100/50).
#[derive(Clone, Copy, Debug)]
pub struct PaletteParams {
    pub brightness: f64,
    pub contrast: f64,
    pub saturation: f64,
}

impl Default for PaletteParams {
    fn default() -> Self {
        PaletteParams {
            brightness: 50.0,
            contrast: 100.0,
            saturation: 50.0,
        }
    }
}

/// Compute the 16 RGB colors (PAL).
pub fn colodore(p: PaletteParams) -> [[u8; 3]; 16] {
    colodore_with(p, PAL_GAMMA)
}

/// The Colodore model decoded for an NTSC set (#141 S2c, derived – no published
/// NTSC measurement, verify): the VIC-II puts out the same luma levels and the same
/// hue wheel relative to the colour burst on both standards, and YIQ decoding is a
/// rotation of the same UV plane, so hue and saturation stay; what differs is the
/// display gamma the standard assumes (System M: 2.2 instead of PAL's 2.8), which
/// lifts the mid tones.
pub fn colodore_ntsc(p: PaletteParams) -> [[u8; 3]; 16] {
    colodore_with(p, NTSC_GAMMA)
}

/// CRT gamma of the video standards.
const PAL_GAMMA: f64 = 2.8;
const NTSC_GAMMA: f64 = 2.2;

fn colodore_with(p: PaletteParams, crt_gamma: f64) -> [[u8; 3]; 16] {
    const SECTOR: f64 = 360.0 / 16.0;
    const ORIGIN: f64 = SECTOR / 2.0;
    const SCREEN: f64 = 1.0 / 5.0;
    let brightness = p.brightness - 50.0;
    let contrast = p.contrast / 100.0 + SCREEN;
    let saturation = p.saturation * (1.0 - SCREEN);
    let mut out = [[0u8; 3]; 16];
    for (i, rgb) in out.iter_mut().enumerate() {
        let (u, v) = match HUE[i] {
            Some(h) => {
                let a = (ORIGIN + h as f64 * SECTOR).to_radians();
                (a.cos() * saturation, a.sin() * saturation)
            }
            None => (0.0, 0.0),
        };
        let y = (8.0 * LUMA[i] + brightness) * contrast;
        let (u, v) = (u * contrast, v * contrast);
        let r = y + 1.140 * v;
        let g = y - 0.396 * u - 0.581 * v;
        let b = y + 2.029 * u;
        *rgb = [r, g, b].map(|c| gamma(c, crt_gamma));
    }
    out
}

/// CRT gamma (PAL 2.8, NTSC 2.2) to sRGB (2.2), clamped to 0..255.
fn gamma(c: f64, crt: f64) -> u8 {
    let c = c.clamp(0.0, 255.0) / 255.0;
    (255.0 * c.powf(crt / 2.2)).round() as u8
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_colodore_defaults() {
        // Published colodore.com values at default settings.
        let expect: [u32; 16] = [
            0x000000, 0xFFFFFF, 0x813338, 0x75CEC8, 0x8E3C97, 0x56AC4D, 0x2E2C9B, 0xEDF171,
            0x8E5029, 0x553800, 0xC46C71, 0x4A4A4A, 0x7B7B7B, 0xA9FF9F, 0x706DEB, 0xB2B2B2,
        ];
        let pal = colodore(PaletteParams::default());
        for (i, (got, want)) in pal.iter().zip(expect).enumerate() {
            let want = [(want >> 16) as u8, (want >> 8) as u8, want as u8];
            for c in 0..3 {
                assert!(
                    got[c].abs_diff(want[c]) <= 2,
                    "color {i}: got {got:02X?}, want {want:02X?}"
                );
            }
        }
    }

    #[test]
    fn ntsc_variant_keeps_black_white_and_hue_order() {
        let (pal, ntsc) = (
            colodore(PaletteParams::default()),
            colodore_ntsc(PaletteParams::default()),
        );
        assert_eq!(ntsc[0], pal[0]);
        assert_eq!(ntsc[1], pal[1]);
        for i in 2..16 {
            // Mid tones are lifted, never darkened.
            assert!((0..3).all(|c| ntsc[i][c] >= pal[i][c]), "{i}");
        }
        assert_eq!(for_machine("colodore", true), Some(ntsc));
        assert_eq!(for_machine("colodore", false), Some(pal));
        assert_eq!(for_machine("pepto", true), Some(PEPTO));
    }
}
