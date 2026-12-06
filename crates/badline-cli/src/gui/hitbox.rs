//! Sprite hitboxes (#94): rectangles around the visible pixels of each sprite, from
//! the VIC-II layer map (#133). A sprite number reused further down the screen
//! (multiplexing) gets one box per vertical run; gaps up to [`GAP`] lines (a sprite
//! behind striped foreground) stay one box.

use badline_core::c64::vic::layer;

/// One sprite's visible area in frame coordinates (pixels of the published frame).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SpriteBox {
    pub n: u8,
    pub x: u16,
    pub y: u16,
    pub w: u16,
    pub h: u16,
}

/// Lines without a visible pixel that still belong to the same box.
pub const GAP: usize = 8;

/// Boxes of all sprites in a layer map `width` pixels wide.
pub fn boxes(layers: &[u8], width: usize) -> Vec<SpriteBox> {
    // Per sprite: the box being grown and the last row it had pixels in.
    let mut open: [Option<(usize, usize, usize, usize)>; 8] = [None; 8];
    let mut out = Vec::new();
    let close = |n: usize, b: (usize, usize, usize, usize), out: &mut Vec<SpriteBox>| {
        let (x0, x1, y0, y1) = b;
        out.push(SpriteBox {
            n: n as u8,
            x: x0 as u16,
            y: y0 as u16,
            w: (x1 - x0 + 1) as u16,
            h: (y1 - y0 + 1) as u16,
        });
    };
    for (y, row) in layers.chunks(width).enumerate() {
        let mut seen = [None::<(usize, usize)>; 8];
        for (x, &l) in row.iter().enumerate() {
            if l >= layer::SPRITE {
                let n = (l - layer::SPRITE) as usize & 7;
                seen[n] = Some(match seen[n] {
                    Some((a, _)) => (a, x),
                    None => (x, x),
                });
            }
        }
        for n in 0..8 {
            // A box whose last line is too far back is finished.
            if let Some(bx) = open[n]
                && y - bx.3 > GAP
            {
                close(n, bx, &mut out);
                open[n] = None;
            }
            if let Some((a, b)) = seen[n] {
                open[n] = Some(match open[n] {
                    Some((x0, x1, y0, _)) => (x0.min(a), x1.max(b), y0, y),
                    None => (a, b, y, y),
                });
            }
        }
    }
    for (n, b) in open.iter().enumerate() {
        if let Some(b) = b {
            close(n, *b, &mut out);
        }
    }
    out.sort_by_key(|b| (b.y, b.n));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_box_per_sprite_run() {
        let w = 10;
        let mut l = vec![layer::BACKGROUND; w * 30];
        // Sprite 2 in rows 1-2 and 10 (gap of 7 lines: one box), columns 3-5;
        // again in rows 20-21 (gap of 9: a second box).
        for (y, x) in [(1, 3), (1, 5), (2, 4), (10, 4), (20, 0), (21, 1)] {
            l[y * w + x] = layer::SPRITE + 2;
        }
        // Sprite 0 in the last row.
        l[29 * w + 9] = layer::SPRITE;
        let b = boxes(&l, w);
        assert_eq!(
            b,
            vec![
                SpriteBox {
                    n: 2,
                    x: 3,
                    y: 1,
                    w: 3,
                    h: 10
                },
                SpriteBox {
                    n: 2,
                    x: 0,
                    y: 20,
                    w: 2,
                    h: 2
                },
                SpriteBox {
                    n: 0,
                    x: 9,
                    y: 29,
                    w: 1,
                    h: 1
                },
            ]
        );
        assert!(boxes(&vec![layer::BORDER; w * 3], w).is_empty());
    }
}
