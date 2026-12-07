//! Themes (#144, M42): the colours of the menu, the OSD, the status line and the
//! other overlays. One theme is current (process-wide, switched from the SYSTEM tab
//! without a restart); everything that draws reads its colours through the
//! functions here. "c64" is the original look (M24: the C64's own blue screen).

use std::sync::atomic::{AtomicUsize, Ordering};

use egui::Color32;

#[derive(Clone, Copy, Debug)]
pub struct Theme {
    /// Config name.
    pub name: &'static str,
    /// Shown in the menu.
    pub label: &'static str,
    /// Light background (egui's light base visuals).
    pub light: bool,
    /// Menu and card background.
    pub screen: Color32,
    /// Frame around menu and cards.
    pub border: Color32,
    pub text: Color32,
    /// Row labels, focus bar, selection.
    pub accent: Color32,
    /// Headings.
    pub section: Color32,
    /// Separators, empty slider cells, unfocused buttons.
    pub line: Color32,
    pub warn: Color32,
    pub bad: Color32,
    /// Text fields and lists (darker than `screen` on dark themes).
    pub deep: Color32,
    /// Striped rows.
    pub faint: Color32,
    /// Status line background (unmultiplied RGBA, translucent) and text.
    pub status_bg: [u8; 4],
    pub status_text: Color32,
}

const fn rgb(r: u8, g: u8, b: u8) -> Color32 {
    Color32::from_rgb(r, g, b)
}

pub const THEMES: [Theme; 4] = [
    Theme {
        name: "c64",
        label: "C64",
        light: false,
        screen: rgb(53, 40, 121),
        border: rgb(120, 106, 196),
        text: rgb(240, 240, 240),
        accent: rgb(120, 106, 196),
        section: rgb(150, 140, 200),
        line: rgb(88, 76, 160),
        warn: rgb(205, 214, 128),
        bad: rgb(0xD0, 0x7C, 0x70),
        deep: rgb(40, 30, 96),
        faint: rgb(62, 48, 136),
        status_bg: [10, 10, 18, 170],
        status_text: rgb(200, 200, 216),
    },
    Theme {
        name: "cyberpunk",
        label: "Cyberpunk",
        light: false,
        screen: rgb(12, 10, 24),
        border: rgb(255, 46, 151),
        text: rgb(230, 247, 255),
        accent: rgb(0, 224, 240),
        section: rgb(255, 46, 151),
        line: rgb(44, 38, 78),
        warn: rgb(245, 230, 99),
        bad: rgb(255, 83, 112),
        deep: rgb(6, 5, 14),
        faint: rgb(24, 20, 44),
        status_bg: [5, 4, 10, 190],
        status_text: rgb(0, 224, 240),
    },
    Theme {
        name: "pinup",
        label: "Pin-up",
        light: true,
        screen: rgb(243, 230, 204),
        border: rgb(200, 16, 46),
        text: rgb(43, 27, 23),
        accent: rgb(200, 16, 46),
        section: rgb(22, 102, 110),
        line: rgb(214, 194, 156),
        warn: rgb(150, 72, 10),
        bad: rgb(158, 27, 50),
        deep: rgb(250, 242, 226),
        faint: rgb(234, 219, 189),
        status_bg: [209, 198, 175, 215],
        status_text: rgb(43, 27, 23),
    },
    Theme {
        name: "matteblack",
        label: "Matte Black",
        light: false,
        screen: rgb(22, 22, 22),
        border: rgb(70, 70, 70),
        text: rgb(232, 232, 232),
        accent: rgb(255, 138, 61),
        section: rgb(160, 160, 160),
        line: rgb(48, 48, 48),
        warn: rgb(255, 200, 87),
        bad: rgb(255, 107, 91),
        deep: rgb(12, 12, 12),
        faint: rgb(32, 32, 32),
        status_bg: [10, 10, 10, 200],
        status_text: rgb(200, 200, 200),
    },
];

static CURRENT: AtomicUsize = AtomicUsize::new(0);

/// Index of a theme by config name (unknown names: the C64 theme).
pub fn index(name: &str) -> usize {
    THEMES.iter().position(|t| t.name == name).unwrap_or(0)
}

/// Make `name` current; true when it changed (then the egui visuals need
/// [`super::ui::apply_visuals`]).
pub fn set(name: &str) -> bool {
    CURRENT.swap(index(name), Ordering::Relaxed) != index(name)
}

pub fn t() -> &'static Theme {
    &THEMES[CURRENT.load(Ordering::Relaxed)]
}

pub fn screen() -> Color32 {
    t().screen
}
pub fn border() -> Color32 {
    t().border
}
pub fn text() -> Color32 {
    t().text
}
pub fn label() -> Color32 {
    t().accent
}
pub fn section() -> Color32 {
    t().section
}
pub fn line() -> Color32 {
    t().line
}
pub fn warn() -> Color32 {
    t().warn
}
pub fn bad() -> Color32 {
    t().bad
}
pub fn deep() -> Color32 {
    t().deep
}
pub fn faint() -> Color32 {
    t().faint
}
pub fn status_bg() -> Color32 {
    let [r, g, b, a] = t().status_bg;
    Color32::from_rgba_unmultiplied(r, g, b, a)
}
pub fn status_text() -> Color32 {
    t().status_text
}

/// `c` with its alpha scaled by `a` (0..1) – fading overlays.
pub fn fade(c: Color32, a: f32) -> Color32 {
    c.gamma_multiply(a.clamp(0.0, 1.0))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// WCAG relative luminance of an sRGB colour.
    fn lum(c: Color32) -> f64 {
        let f = |v: u8| {
            let v = v as f64 / 255.0;
            if v <= 0.03928 {
                v / 12.92
            } else {
                ((v + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * f(c.r()) + 0.7152 * f(c.g()) + 0.0722 * f(c.b())
    }

    fn contrast(a: Color32, b: Color32) -> f64 {
        let (x, y) = (lum(a), lum(b));
        (x.max(y) + 0.05) / (x.min(y) + 0.05)
    }

    /// Readability: every text colour on the backgrounds it is drawn on, and the
    /// focused row (background text on the accent bar).
    #[test]
    fn every_theme_is_readable() {
        for th in THEMES {
            for (what, fg, bg, min) in [
                ("text", th.text, th.screen, 7.0),
                // Label and focus bar: 2.5 – the C64 theme is light blue on blue (2.7), like
                // the machine itself.
                ("label", th.accent, th.screen, 2.5),
                ("section", th.section, th.screen, 3.0),
                ("warn", th.warn, th.screen, 3.0),
                ("bad", th.bad, th.screen, 3.0),
                ("focus", th.screen, th.accent, 2.5),
                ("field", th.text, th.deep, 7.0),
                ("button", th.text, th.line, 4.5),
                (
                    "status",
                    th.status_text,
                    rgb(th.status_bg[0], th.status_bg[1], th.status_bg[2]),
                    4.5,
                ),
            ] {
                let c = contrast(fg, bg);
                assert!(c >= min, "{} {what}: contrast {c:.2} < {min}", th.name);
            }
        }
        assert_eq!(index("nope"), 0);
        assert!(THEMES.iter().enumerate().all(|(i, th)| index(th.name) == i));
    }
}
