//! Smart crop (#27, M16): zooms the picture onto the part of the frame that shows
//! something other than the border colour – the 320×200 screen plus whatever a
//! program draws into an opened border – and never past the visible area.
//!
//! Per frame the content box is the bounding box of pixels inside the visible crop
//! that differ from the border colour (the most common colour on the visible
//! crop's outer ring), joined with the screen window. The target box follows it
//! with hysteresis so demos don't make the picture pump:
//! - grow: as soon as at least [`GROW_FRAMES`] of the last [`GROW_WINDOW`] frames
//!   reach outside the target (by more than [`SLACK`] pixels);
//! - shrink: only when the union of the last [`SHRINK_FRAMES`] frames (2 s) stayed
//!   inside a smaller box for that long.
//!
//! The shown rectangle eases towards the target (fraction [`EASE`] per frame).
//! Pure and deterministic – fed with published frames, no clock.

use std::collections::VecDeque;

use badline_core::c64::vic::VicModel;

use super::geometry;
use crate::screenshot::Crop;

/// Frames that must reach outside the target within [`GROW_WINDOW`] to grow it.
pub const GROW_FRAMES: usize = 3;
pub const GROW_WINDOW: usize = 10;
/// A smaller box must hold this many frames (2 s PAL) before the target shrinks.
pub const SHRINK_FRAMES: usize = 100;
/// Content within this many pixels of the target edge does not move it.
pub const SLACK: usize = 4;
/// Margin kept around the content (pixels, clamped to the visible crop).
pub const MARGIN: usize = 8;
/// Fraction of the remaining distance the shown box moves per frame.
pub const EASE: f32 = 0.15;

/// Half-open pixel box `[x0, x1) × [y0, y1)` in published-frame coordinates.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rect {
    pub x0: usize,
    pub y0: usize,
    pub x1: usize,
    pub y1: usize,
}

impl Rect {
    fn of(c: Crop) -> Rect {
        Rect {
            x0: c.x,
            y0: c.y,
            x1: c.x + c.w,
            y1: c.y + c.h,
        }
    }

    fn union(self, o: Rect) -> Rect {
        Rect {
            x0: self.x0.min(o.x0),
            y0: self.y0.min(o.y0),
            x1: self.x1.max(o.x1),
            y1: self.y1.max(o.y1),
        }
    }

    /// `self` reaches outside `o` by more than `slack` on some side.
    fn exceeds(self, o: Rect, slack: usize) -> bool {
        self.x0 + slack < o.x0
            || self.y0 + slack < o.y0
            || self.x1 > o.x1 + slack
            || self.y1 > o.y1 + slack
    }

    fn grow(self, m: usize, bound: Rect) -> Rect {
        Rect {
            x0: self.x0.saturating_sub(m).max(bound.x0),
            y0: self.y0.saturating_sub(m).max(bound.y0),
            x1: (self.x1 + m).min(bound.x1),
            y1: (self.y1 + m).min(bound.y1),
        }
    }

    fn to_f32(self) -> [f32; 4] {
        [
            self.x0 as f32,
            self.y0 as f32,
            (self.x1 - self.x0) as f32,
            (self.y1 - self.y0) as f32,
        ]
    }

    pub fn crop(self) -> Crop {
        Crop {
            x: self.x0,
            y: self.y0,
            w: self.x1 - self.x0,
            h: self.y1 - self.y0,
        }
    }
}

/// Bounding box of the non-border pixels of `pixels` (a published frame of width
/// `width`) inside `visible`, joined with `screen`.
pub fn content_box(pixels: &[u8], width: usize, visible: Rect, screen: Rect) -> Rect {
    let px = |x: usize, y: usize| pixels[y * width + x] & 15;
    // Border colour = most common colour on the visible crop's outer ring.
    let mut count = [0u32; 16];
    for x in visible.x0..visible.x1 {
        count[px(x, visible.y0) as usize] += 1;
        count[px(x, visible.y1 - 1) as usize] += 1;
    }
    for y in visible.y0..visible.y1 {
        count[px(visible.x0, y) as usize] += 1;
        count[px(visible.x1 - 1, y) as usize] += 1;
    }
    let border = (0..16).max_by_key(|&c| count[c]).unwrap() as u8;
    let mut b = screen;
    for y in visible.y0..visible.y1 {
        let row = &pixels[y * width..][visible.x0..visible.x1];
        // Only the parts outside the current box can change it.
        let inside_rows = y >= b.y0 && y < b.y1;
        let first = row.iter().position(|&p| p & 15 != border);
        let Some(first) = first else { continue };
        let last = row.iter().rposition(|&p| p & 15 != border).unwrap();
        let (x0, x1) = (visible.x0 + first, visible.x0 + last + 1);
        if !inside_rows {
            b.y0 = b.y0.min(y);
            b.y1 = b.y1.max(y + 1);
        }
        b.x0 = b.x0.min(x0);
        b.x1 = b.x1.max(x1);
    }
    b
}

pub struct SmartCrop {
    model: Option<VicModel>,
    visible: Rect,
    screen: Rect,
    /// Content boxes of the last [`SHRINK_FRAMES`] frames, newest last.
    hist: VecDeque<Rect>,
    target: Rect,
    shown: [f32; 4],
}

impl Default for SmartCrop {
    fn default() -> Self {
        Self::new()
    }
}

impl SmartCrop {
    pub fn new() -> SmartCrop {
        let zero = Rect {
            x0: 0,
            y0: 0,
            x1: 1,
            y1: 1,
        };
        SmartCrop {
            model: None,
            visible: zero,
            screen: zero,
            hist: VecDeque::new(),
            target: zero,
            shown: [0.0, 0.0, 1.0, 1.0],
        }
    }

    fn reset(&mut self, model: VicModel) {
        self.model = Some(model);
        self.visible = Rect::of(geometry::crop("visible", model).unwrap());
        self.screen = Rect::of(geometry::crop("window", model).unwrap());
        self.hist.clear();
        // Start on the visible crop: nothing is cut before the first measurement.
        self.target = self.visible;
        self.shown = self.visible.to_f32();
    }

    /// Feed one published frame (`pixels` of `model`, rows as published).
    pub fn update(&mut self, model: VicModel, pixels: &[u8]) {
        if self.model != Some(model) {
            self.reset(model);
        }
        let width = model.timing().fb_width;
        let b = content_box(pixels, width, self.visible, self.screen).grow(MARGIN, self.visible);
        if self.hist.len() == SHRINK_FRAMES {
            self.hist.pop_front();
        }
        self.hist.push_back(b);
        let recent = self.hist.iter().rev().take(GROW_WINDOW);
        let out = recent
            .clone()
            .filter(|r| r.exceeds(self.target, SLACK))
            .count();
        if out >= GROW_FRAMES {
            let grown = recent
                .filter(|r| r.exceeds(self.target, SLACK))
                .fold(self.target, |a, &r| a.union(r));
            self.target = grown;
        } else if self.hist.len() == SHRINK_FRAMES {
            let all = self.hist.iter().fold(self.screen, |a, &r| a.union(r));
            if all != self.target && self.target.exceeds(all, SLACK) {
                // Shrink only sides that moved by more than the slack; grow none.
                self.target = Rect {
                    x0: if all.x0 > self.target.x0 + SLACK {
                        all.x0
                    } else {
                        self.target.x0
                    },
                    y0: if all.y0 > self.target.y0 + SLACK {
                        all.y0
                    } else {
                        self.target.y0
                    },
                    x1: if all.x1 + SLACK < self.target.x1 {
                        all.x1
                    } else {
                        self.target.x1
                    },
                    y1: if all.y1 + SLACK < self.target.y1 {
                        all.y1
                    } else {
                        self.target.y1
                    },
                };
            }
        }
        let t = self.target.to_f32();
        for (s, t) in self.shown.iter_mut().zip(t) {
            *s += (t - *s) * EASE;
            if (t - *s).abs() < 0.25 {
                *s = t;
            }
        }
    }

    /// Rectangle shown now `[x, y, w, h]` (fractional while easing), `None` before
    /// the first frame of a model.
    pub fn shown(&self, model: VicModel) -> Option<[f32; 4]> {
        (self.model == Some(model)).then_some(self.shown)
    }

    /// Whole-pixel crop of the shown rectangle (screenshots).
    pub fn crop(&self, model: VicModel) -> Option<Crop> {
        let [x, y, w, h] = self.shown(model)?;
        Some(Crop {
            x: x.round() as usize,
            y: y.round() as usize,
            w: w.round() as usize,
            h: h.round() as usize,
        })
    }

    pub fn target(&self) -> Rect {
        self.target
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const M: VicModel = VicModel::Mos6569;

    /// PAL frame: border colour 14 everywhere, screen 6, optional extra rectangle of
    /// colour 1 (e.g. sprites in an opened border).
    fn frame(extra: Option<Rect>) -> Vec<u8> {
        let t = M.timing();
        let mut f = vec![14u8; t.fb_width * t.lines as usize];
        let s = Rect::of(geometry::crop("window", M).unwrap());
        for y in s.y0..s.y1 {
            f[y * t.fb_width + s.x0..y * t.fb_width + s.x1].fill(6);
        }
        if let Some(r) = extra {
            for y in r.y0..r.y1 {
                f[y * t.fb_width + r.x0..y * t.fb_width + r.x1].fill(1);
            }
        }
        f
    }

    fn settle(sc: &mut SmartCrop, f: &[u8], n: usize) {
        for _ in 0..n {
            sc.update(M, f);
        }
    }

    fn screen_with_margin() -> Rect {
        let v = Rect::of(geometry::crop("visible", M).unwrap());
        Rect::of(geometry::crop("window", M).unwrap()).grow(MARGIN, v)
    }

    #[test]
    fn plain_screen_shrinks_to_the_window_plus_margin_after_two_seconds() {
        let mut sc = SmartCrop::new();
        let f = frame(None);
        settle(&mut sc, &f, SHRINK_FRAMES - 1);
        assert_eq!(sc.target(), Rect::of(geometry::crop("visible", M).unwrap()));
        settle(&mut sc, &f, 1);
        assert_eq!(sc.target(), screen_with_margin());
        settle(&mut sc, &f, 200);
        let [x, y, w, h] = sc.shown(M).unwrap();
        let r = screen_with_margin();
        assert_eq!(
            [x, y, w, h],
            [
                r.x0 as f32,
                r.y0 as f32,
                (r.x1 - r.x0) as f32,
                (r.y1 - r.y0) as f32
            ]
        );
    }

    #[test]
    fn opened_border_grows_fast_and_a_single_glitch_does_not() {
        let mut sc = SmartCrop::new();
        settle(&mut sc, &frame(None), 300);
        let base = sc.target();
        // One glitch frame with content in the side border: no change.
        let side = Rect {
            x0: base.x1 + 6,
            y0: 100,
            x1: base.x1 + 14,
            y1: 120,
        };
        sc.update(M, &frame(Some(side)));
        settle(&mut sc, &frame(None), 5);
        assert_eq!(sc.target(), base);
        // Persistent: grows within GROW_FRAMES frames.
        settle(&mut sc, &frame(Some(side)), GROW_FRAMES);
        assert_eq!(sc.target().x1, side.x1 + MARGIN);
        assert_eq!(sc.target().x0, base.x0);
    }

    #[test]
    fn alternating_content_does_not_pump() {
        let mut sc = SmartCrop::new();
        let top = Rect {
            x0: 200,
            y0: 20,
            x1: 230,
            y1: 30,
        };
        let a = frame(Some(top));
        let b = frame(None);
        let mut targets = std::collections::BTreeSet::new();
        for i in 0..1000 {
            // Content shown 1 s, gone 1 s.
            sc.update(M, if (i / 50) % 2 == 0 { &a } else { &b });
            if i > 300 {
                targets.insert((sc.target().y0, sc.target().y1));
            }
        }
        assert_eq!(targets.len(), 1, "{targets:?}");
    }

    #[test]
    fn never_beyond_visible_and_never_inside_the_window() {
        let mut sc = SmartCrop::new();
        let all = M.timing();
        let full = vec![3u8; all.fb_width * all.lines as usize];
        settle(&mut sc, &full, 300);
        let v = Rect::of(geometry::crop("visible", M).unwrap());
        // Uniform frame = all "border": the screen window (+ margin) stays.
        assert_eq!(sc.target(), screen_with_margin());
        let mut busy = full.clone();
        for (i, p) in busy.iter_mut().enumerate() {
            *p = (i % 7) as u8;
        }
        settle(&mut sc, &busy, 20);
        assert_eq!(sc.target(), v);
    }

    #[test]
    fn model_switch_restarts_on_the_new_geometry() {
        let mut sc = SmartCrop::new();
        settle(&mut sc, &frame(None), 150);
        let n = VicModel::Mos6567R8;
        let t = n.timing();
        sc.update(n, &vec![0u8; t.fb_width * t.lines as usize]);
        assert!(sc.shown(M).is_none());
        let c = sc.crop(n).unwrap();
        let v = geometry::crop("visible", n).unwrap();
        assert_eq!((c.x, c.y, c.w, c.h), (v.x, v.y, v.w, v.h));
    }
}
