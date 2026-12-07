//! Layer effects (#24, M43): the VIC-II knows where every pixel comes from (layer
//! map, #133) – border, background, foreground graphics (text, bitmap) or a
//! sprite. Each of the four groups gets its own brightness and saturation in the
//! shader (`texel` in `shader.wgsl`, so the sharp path, the CRT looks and the
//! frame blend all see it). Presets plus a custom setting; off = the plain picture
//! and no layer map (the map switches the VIC's line batching off).
//!
//! Pure: config → shader uniforms, layer codes → the groups the texture carries.

use badline_core::c64::vic::layer;

/// Groups in the order of the uniforms and the config's custom values.
pub const GROUPS: [&str; 4] = ["Border", "Background", "Text & graphics", "Sprites"];

/// Config names of the presets (`"off"` first, `"custom"` last).
pub const NAMES: [&str; 6] = [
    "off",
    "dim_border",
    "spotlight",
    "sprite_colour",
    "text_focus",
    "custom",
];
pub const LABELS: [&str; 6] = [
    "Off",
    "Dim the border",
    "Spotlight on sprites",
    "Colour only for sprites",
    "Focus on text",
    "Custom",
];

/// Brightness and saturation in percent per group ([`GROUPS`] order).
pub type Values = [[u16; 2]; 4];

pub const NEUTRAL: Values = [[100, 100]; 4];

/// Values of a preset (`None` for off; custom = `custom`).
pub fn values(name: &str, custom: &Values) -> Option<Values> {
    Some(match name {
        "dim_border" => [[35, 100], [100, 100], [100, 100], [100, 100]],
        "spotlight" => [[45, 60], [55, 60], [70, 70], [120, 130]],
        "sprite_colour" => [[85, 0], [85, 0], [95, 0], [105, 125]],
        "text_focus" => [[45, 80], [70, 85], [125, 110], [90, 90]],
        "custom" => *custom,
        _ => return None,
    })
}

/// Shader uniforms: row g = (brightness, saturation, 0, on) of group g, as
/// fractions; all zero when off.
pub fn uniforms(v: Option<Values>) -> [[f32; 4]; 4] {
    let Some(v) = v else {
        return [[0.0; 4]; 4];
    };
    v.map(|[b, s]| [b as f32 / 100.0, s as f32 / 100.0, 0.0, 1.0])
}

/// Group of a VIC layer code, + 1 (0 = no layer information), as the frame
/// texture's high byte carries it.
pub fn group(code: u8) -> u8 {
    match code {
        layer::BORDER => 1,
        layer::BACKGROUND => 2,
        layer::FOREGROUND => 3,
        c if c >= layer::SPRITE => 4,
        _ => 0,
    }
}

/// Frame texels: colour index (low byte, incl. the interlace nibble) and layer
/// group (high byte).
pub fn texels(pixels: &[u8], layers: Option<&[u8]>, out: &mut Vec<u16>) {
    out.clear();
    match layers {
        Some(l) if l.len() == pixels.len() => out.extend(
            pixels
                .iter()
                .zip(l)
                .map(|(&p, &c)| p as u16 | (group(c) as u16) << 8),
        ),
        _ => out.extend(pixels.iter().map(|&p| p as u16)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn presets_and_uniforms() {
        assert!(values("off", &NEUTRAL).is_none());
        assert!(NAMES[1..].iter().all(|n| values(n, &NEUTRAL).is_some()));
        assert_eq!(LABELS.len(), NAMES.len());
        let custom = [[10, 20], [30, 40], [50, 60], [70, 80]];
        assert_eq!(values("custom", &custom), Some(custom));
        let u = uniforms(values("custom", &custom));
        assert_eq!(u[3], [0.7, 0.8, 0.0, 1.0]);
        assert_eq!(uniforms(None), [[0.0; 4]; 4]);
    }

    #[test]
    fn texels_carry_the_group() {
        let px = [1u8, 2, 3, 0x45, 6];
        let codes = [
            layer::BORDER,
            layer::BACKGROUND,
            layer::FOREGROUND,
            layer::SPRITE + 7,
            layer::SPRITE,
        ];
        let mut out = Vec::new();
        texels(&px, Some(&codes), &mut out);
        assert_eq!(out, [0x101, 0x202, 0x303, 0x445, 0x406]);
        texels(&px, None, &mut out);
        assert_eq!(out, [1, 2, 3, 0x45, 6]);
    }
}
