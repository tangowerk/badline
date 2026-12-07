//! Light pen / light gun on the host mouse (#21, M41). The pen in control port 1
//! points at the C64 pixel under the mouse pointer – no calibration: the window
//! position is mapped back through the picture's placement, the crop and (with a
//! CRT look) the same barrel curvature the shader draws, onto the raw VIC-II
//! framebuffer position the core's pen device takes. Left button = the pen's
//! button or the gun's trigger, right button = the Inkwell's second button.
//!
//! Pure: the app feeds pointer and picture geometry, the emulation gets a
//! [`LightPen`] (or `None` when the pointer is off the picture).

use badline_core::c64::input::{LightPen, PenKind};
use badline_core::c64::vic::Timing;

/// Config names of the pen kinds offered in the GUI (`"off"` first).
pub const NAMES: [&str; 7] = ["off", "up", "left", "datel", "inkwell", "magnum", "stack"];
pub const LABELS: [&str; 7] = [
    "Off",
    "Light pen (button on up)",
    "Light pen (button on left)",
    "Datel light pen",
    "Inkwell light pen",
    "Magnum Light Phaser",
    "Stack Light Rifle",
];

pub fn kind(name: &str) -> Option<PenKind> {
    if name == "off" {
        None
    } else {
        PenKind::by_name(name)
    }
}

/// Where the picture sits: window rectangle `(x, y, w, h)` in physical pixels, the
/// crop `[x, y, w, h]` in published-frame pixels, and the CRT curvature (`None` =
/// flat, sharp path).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Placement {
    pub rect: (f32, f32, f32, f32),
    pub crop: [f32; 4],
    pub curve: Option<f32>,
}

impl Placement {
    /// Published-frame pixel under the window point `(x, y)`, or `None` outside the
    /// picture. Mirrors `crt_fs` in `shader.wgsl` (q → w).
    pub fn frame_pos(&self, x: f32, y: f32) -> Option<(f32, f32)> {
        let (px, py, pw, ph) = self.rect;
        if pw <= 0.0 || ph <= 0.0 {
            return None;
        }
        let (mut u, mut v) = ((x - px) / pw, (y - py) / ph);
        if let Some(k) = self.curve.filter(|&k| k > 0.0) {
            let a = pw / ph;
            let (cx, cy) = (u - 0.5, v - 0.5);
            let r2 = cx * a * cx * a + cy * cy;
            u = cx * (1.0 + k * r2) / (1.0 + k * 0.25 * a * a) + 0.5;
            v = cy * (1.0 + k * r2) / (1.0 + k * 0.25) + 0.5;
        }
        if !(0.0..1.0).contains(&u) || !(0.0..1.0).contains(&v) {
            return None;
        }
        let [cx, cy, cw, ch] = self.crop;
        Some((cx + u * cw, cy + v * ch))
    }
}

/// Raw framebuffer position (column, line) of a published-frame pixel: published
/// frames start at raster line [`super::geometry::rotation`].
pub fn raw_pos((fx, fy): (f32, f32), t: &Timing) -> (u16, u16) {
    let lines = t.lines as usize;
    let col = (fx.max(0.0) as usize).min(t.fb_width - 1);
    let line = (fy.max(0.0) as usize + super::geometry::rotation(t)) % lines;
    (col as u16, line as u16)
}

/// The pen for `kind` at the window point (`None` off the picture), with the mouse
/// buttons `[left, right]`.
pub fn pen(
    kind: PenKind,
    place: &Placement,
    t: &Timing,
    at: Option<(f32, f32)>,
    buttons: [bool; 2],
) -> Option<LightPen> {
    let (x, y) = at?;
    let (col, line) = raw_pos(place.frame_pos(x, y)?, t);
    let mut p = LightPen::new(col, line);
    p.kind = kind;
    p.button = buttons[0];
    p.button2 = buttons[1];
    Some(p)
}

#[cfg(test)]
mod tests {
    use super::*;
    use badline_core::c64::vic::VicModel;

    const FLAT: Placement = Placement {
        rect: (100.0, 50.0, 768.0, 544.0),
        crop: [32.0, 16.0, 384.0, 272.0],
        curve: None,
    };

    #[test]
    fn flat_picture_maps_pixel_for_pixel() {
        // 2 window pixels per C64 pixel.
        assert_eq!(FLAT.frame_pos(100.0, 50.0), Some((32.0, 16.0)));
        assert_eq!(
            FLAT.frame_pos(101.9, 51.9)
                .map(|(x, y)| (x as u32, y as u32)),
            Some((32, 16))
        );
        assert_eq!(FLAT.frame_pos(102.0, 50.0), Some((33.0, 16.0)));
        assert_eq!(FLAT.frame_pos(99.0, 60.0), None);
        assert_eq!(FLAT.frame_pos(868.0, 60.0), None);
        let pal = VicModel::Mos6569.timing();
        assert_eq!(raw_pos((40.5, 100.2), pal), (40, 100));
    }

    #[test]
    fn curvature_keeps_centre_and_edge_centres() {
        let c = Placement {
            curve: Some(0.09),
            ..FLAT
        };
        let (cx, cy) = (100.0 + 384.0, 50.0 + 272.0);
        let close =
            |a: (f32, f32), b: (f32, f32)| (a.0 - b.0).abs() < 0.01 && (a.1 - b.1).abs() < 0.01;
        assert!(close(c.frame_pos(cx, cy).unwrap(), (224.0, 152.0)));
        // Edge centres stay at the edges (the shader's normalisation).
        let left = c.frame_pos(100.0, cy).unwrap();
        assert!((left.0 - 32.0).abs() < 0.01, "{left:?}");
        // The bulge magnifies the middle: an off-centre point sees a pixel nearer the
        // centre than on the flat picture; the corners fall off the picture.
        let p = c.frame_pos(300.0, 150.0).unwrap();
        let f = FLAT.frame_pos(300.0, 150.0).unwrap();
        assert!(p.0 > f.0 && p.1 > f.1);
        assert_eq!(c.frame_pos(101.0, 51.0), None);
    }

    #[test]
    fn ntsc_rows_are_rotated_back() {
        let t = VicModel::Mos6567R8.timing();
        let rot = super::super::geometry::rotation(t);
        assert!(rot > 0);
        assert_eq!(raw_pos((10.0, 0.0), t).1 as usize, rot);
        let last = (t.lines as usize - rot) as f32;
        assert_eq!(raw_pos((10.0, last), t).1, 0);
    }

    #[test]
    fn pen_takes_kind_and_buttons() {
        let pal = VicModel::Mos6569.timing();
        let p = pen(
            PenKind::Inkwell,
            &FLAT,
            pal,
            Some((200.0, 250.0)),
            [true, true],
        )
        .unwrap();
        assert_eq!((p.x, p.y), (82, 116));
        assert!(p.button && p.button2 && p.kind == PenKind::Inkwell);
        assert!(pen(PenKind::ButtonUp, &FLAT, pal, None, [false; 2]).is_none());
        assert!(NAMES.iter().skip(1).all(|n| kind(n).is_some()));
    }
}
