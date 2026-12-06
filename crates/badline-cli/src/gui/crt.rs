//! CRT looks (#22, presets #4): parameters of the CRT path in `shader.wgsl`.
//! Own model: a horizontal filter in the signal (gamma) domain with separate
//! luma and chroma bandwidth, one Gaussian beam per line whose width grows with
//! brightness, a phosphor mask in output pixels, a little glow, curvature with
//! rounded corners and a vignette.

/// One CRT look. Widths are standard deviations in source pixels (horizontal)
/// or lines (vertical).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Look {
    /// How much of the beam profile shows (0 = flat lines, 1 = full scanlines).
    pub scan: f32,
    /// Beam width of a dark and of a full bright line.
    pub beam_min: f32,
    pub beam_max: f32,
    /// Light spilled into the surroundings.
    pub glow: f32,
    /// Horizontal bandwidth: luma and chroma blur.
    pub luma: f32,
    pub chroma: f32,
    pub mask: Mask,
    /// 0..1: how dark the gaps between phosphors get.
    pub mask_strength: f32,
    /// Barrel curvature (0 = flat).
    pub curve: f32,
    /// Darkening towards the corners.
    pub vignette: f32,
    /// Corner radius as a share of the picture height.
    pub corner: f32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mask {
    None,
    /// Vertical RGB stripes (Trinitron-style, studio monitors).
    Aperture,
    /// Stripes broken into staggered slots (in-line tubes like the 1084S).
    Slot,
    /// Dot triads (shadow mask, many TVs).
    Dots,
}

/// Presets in hotkey order: (config name, label, look; `None` = sharp pixels).
pub const PRESETS: [(&str, &str, Option<Look>); 5] = [
    ("off", "Sharp", None),
    (
        "1084s",
        "Commodore 1084S",
        Some(Look {
            scan: 0.75,
            beam_min: 0.24,
            beam_max: 0.42,
            glow: 0.06,
            luma: 0.42,
            chroma: 0.9,
            mask: Mask::Slot,
            mask_strength: 0.3,
            curve: 0.05,
            vignette: 0.12,
            corner: 0.03,
        }),
    ),
    (
        "tv",
        "CRT television",
        Some(Look {
            scan: 0.6,
            beam_min: 0.3,
            beam_max: 0.5,
            glow: 0.12,
            luma: 0.65,
            chroma: 1.7,
            mask: Mask::Dots,
            mask_strength: 0.3,
            curve: 0.09,
            vignette: 0.22,
            corner: 0.05,
        }),
    ),
    (
        "pvm",
        "Studio monitor (PVM)",
        Some(Look {
            scan: 1.0,
            beam_min: 0.18,
            beam_max: 0.32,
            glow: 0.03,
            luma: 0.3,
            chroma: 0.45,
            mask: Mask::Aperture,
            mask_strength: 0.25,
            curve: 0.03,
            vignette: 0.06,
            corner: 0.02,
        }),
    ),
    (
        "soft",
        "Soft",
        Some(Look {
            scan: 0.35,
            beam_min: 0.32,
            beam_max: 0.48,
            glow: 0.04,
            luma: 0.5,
            chroma: 0.8,
            mask: Mask::None,
            mask_strength: 0.0,
            curve: 0.04,
            vignette: 0.1,
            corner: 0.03,
        }),
    ),
];

/// The look for a config name (unknown names = sharp).
pub fn look(name: &str) -> Option<Look> {
    PRESETS.iter().find(|p| p.0 == name).and_then(|p| p.2)
}

/// Label for a config name.
pub fn label(name: &str) -> &'static str {
    PRESETS
        .iter()
        .find(|p| p.0 == name)
        .map_or(PRESETS[0].1, |p| p.1)
}

/// The preset after `name` (wraps; unknown names start at the first).
pub fn next(name: &str) -> &'static str {
    let i = PRESETS.iter().position(|p| p.0 == name);
    PRESETS[i.map_or(0, |i| (i + 1) % PRESETS.len())].0
}

/// Shader uniforms `crt`, `crt2`, `crt3` (layout in `shader.wgsl`); all zero = off.
pub fn uniforms(look: Option<Look>) -> [[f32; 4]; 3] {
    let Some(l) = look else {
        return [[0.0; 4]; 3];
    };
    let mask = match l.mask {
        Mask::None => 0.0,
        Mask::Aperture => 1.0,
        Mask::Slot => 2.0,
        Mask::Dots => 3.0,
    };
    [
        [l.scan, l.beam_min, l.beam_max, l.glow],
        [l.luma, l.chroma, mask, l.mask_strength],
        [l.curve, l.vignette, l.corner, 1.0],
    ]
}

/// Length of the power-on animation (#29): line, then the picture opens up.
pub const POWER_ON_SECS: f32 = 0.9;
/// Length of the degauss wobble (#29).
pub const DEGAUSS_SECS: f32 = 1.8;

/// Shader values of the CRT effects: x = power-on progress (0 = just switched on,
/// 1 = done), y = degauss strength (1 → 0), z = seconds since the degauss started
/// (wobble phase). `power`/`degauss` = seconds since each started.
pub fn effects(power: Option<f32>, degauss: Option<f32>) -> [f32; 4] {
    let p = power.map_or(1.0, |t| (t / POWER_ON_SECS).clamp(0.0, 1.0));
    let (d, t) = match degauss {
        Some(t) if t < DEGAUSS_SECS => {
            let x = t / DEGAUSS_SECS;
            // Strong at once, dying away like the coil's current.
            ((1.0 - x) * (1.0 - x), t)
        }
        _ => (0.0, 0.0),
    };
    [p, d, t, 0.0]
}

/// Whether the effects are still running (the picture needs redraws).
pub fn effects_running(power: Option<f32>, degauss: Option<f32>) -> bool {
    power.is_some_and(|t| t < POWER_ON_SECS) || degauss.is_some_and(|t| t < DEGAUSS_SECS)
}

/// The degauss sound: a thump, then the coil's hum dying away (mono, `rate` Hz).
pub fn degauss_sound(rate: u32) -> Vec<f32> {
    let rate = rate.max(8000) as f32;
    let n = (DEGAUSS_SECS * rate) as usize;
    let tau = std::f32::consts::TAU;
    (0..n)
        .map(|i| {
            let t = i as f32 / rate;
            let attack = (t / 0.004).min(1.0);
            let thump = (tau * 55.0 * t).sin() * (-t / 0.06).exp() * 0.5;
            let hum = ((tau * 100.0 * t).sin() * 0.6
                + (tau * 200.0 * t).sin() * 0.25
                + (tau * 300.0 * t).sin() * 0.15)
                * (-t / 0.45).exp();
            let fade = ((DEGAUSS_SECS - t) / 0.05).min(1.0);
            (thump + hum * 0.6) * attack * fade * 0.18
        })
        .collect()
}

#[cfg(test)]
mod tests {
    #[test]
    fn effects_run_and_end() {
        use super::*;
        assert_eq!(effects(None, None), [1.0, 0.0, 0.0, 0.0]);
        let e = effects(Some(0.0), Some(0.0));
        assert_eq!((e[0], e[1]), (0.0, 1.0));
        let e = effects(Some(POWER_ON_SECS / 2.0), Some(DEGAUSS_SECS / 2.0));
        assert!((e[0] - 0.5).abs() < 1e-6 && (e[1] - 0.25).abs() < 1e-6);
        assert_eq!(effects(Some(5.0), Some(5.0)), [1.0, 0.0, 0.0, 0.0]);
        assert!(effects_running(Some(0.1), None) && !effects_running(Some(5.0), Some(5.0)));
        let s = degauss_sound(48_000);
        assert_eq!(s.len(), (DEGAUSS_SECS * 48_000.0) as usize);
        assert!(s.iter().all(|v| v.abs() < 0.3));
        assert!(s.last().unwrap().abs() < 1e-3);
    }

    use super::*;

    #[test]
    fn presets_cycle_and_resolve() {
        let mut name = "off";
        let mut seen = Vec::new();
        for _ in 0..PRESETS.len() {
            seen.push(name);
            name = next(name);
        }
        assert_eq!(name, "off");
        assert_eq!(seen.len(), 5);
        assert_eq!(next("bogus"), "off");
        assert!(look("off").is_none() && look("bogus").is_none());
        assert_eq!(label("1084s"), "Commodore 1084S");
        assert_eq!(uniforms(None), [[0.0; 4]; 3]);
    }

    #[test]
    fn looks_are_sane() {
        for (name, _, l) in PRESETS {
            let Some(l) = l else { continue };
            assert!(
                l.beam_min > 0.1 && l.beam_min < l.beam_max && l.beam_max <= 0.6,
                "{name}"
            );
            assert!((0.0..=1.0).contains(&l.scan), "{name}");
            assert!(
                l.luma > 0.2 && l.chroma >= l.luma,
                "{name}: chroma is never sharper"
            );
            assert!((0.0..=0.5).contains(&l.mask_strength), "{name}");
            // KC 2026-12-05: every CRT look is slightly curved.
            assert!(l.curve > 0.0 && l.curve <= 0.12, "{name}");
            assert_eq!(uniforms(Some(l))[2][3], 1.0);
        }
    }
}
