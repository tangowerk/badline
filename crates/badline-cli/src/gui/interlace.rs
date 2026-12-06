//! Interlace blender (#26): pictures that alternate between two frames (IFLI, MCI,
//! NUFLI, flicker multiplexers, colour mixing by flicker) look calm on a CRT's slow
//! phosphor and eye, but jumpy on modern displays. Per pixel: a pixel whose colour
//! went A → B → A over the last three frames is flickering, and the shader shows
//! the mix of A and B (in linear light, as the eye averages it). Everything that
//! stands still or moves stays sharp.
//!
//! The mix is marked in the frame's bytes: low nibble = colour, high nibble = the
//! colour to mix with (equal to the low nibble when there is nothing to mix). All
//! other readers of the frame already mask the low nibble.

#[derive(Default)]
pub struct Interlace {
    /// The last two frames as the VIC drew them (newest first), colours only.
    prev: [Vec<u8>; 2],
}

impl Interlace {
    /// Mark the flickering pixels of the next frame (in place).
    pub fn apply(&mut self, px: &mut [u8]) {
        let [p1, p2] = &self.prev;
        let known = p1.len() == px.len() && p2.len() == px.len();
        let cur: Vec<u8> = px.iter().map(|&v| v & 15).collect();
        for (i, v) in px.iter_mut().enumerate() {
            let c = cur[i];
            let other = if known && p2[i] == c && p1[i] != c {
                p1[i]
            } else {
                c
            };
            *v = c | (other << 4);
        }
        self.prev.swap(0, 1);
        self.prev[0] = cur;
    }

    /// Forget the history (switched off, other machine).
    pub fn reset(&mut self) {
        self.prev = Default::default();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(il: &mut Interlace, frame: &[u8]) -> Vec<u8> {
        let mut f = frame.to_vec();
        il.apply(&mut f);
        f
    }

    #[test]
    fn alternating_pixels_mix_others_stay() {
        let mut il = Interlace::default();
        // Pixel 0 alternates 1/2, pixel 1 stands at 5, pixel 2 moves 3 → 4 → 6.
        assert_eq!(run(&mut il, &[1, 5, 3]), vec![0x11, 0x55, 0x33]);
        assert_eq!(run(&mut il, &[2, 5, 4]), vec![0x22, 0x55, 0x44]);
        assert_eq!(run(&mut il, &[1, 5, 6]), vec![0x21, 0x55, 0x66]);
        assert_eq!(run(&mut il, &[2, 5, 6]), vec![0x12, 0x55, 0x66]);
        // The flicker stops: sharp again two frames later.
        assert_eq!(run(&mut il, &[2, 5, 6]), vec![0x22, 0x55, 0x66]);
    }

    #[test]
    fn upper_bits_of_the_input_are_ignored() {
        let mut il = Interlace::default();
        run(&mut il, &[0x31]);
        run(&mut il, &[0x02]);
        assert_eq!(run(&mut il, &[0xF1]), vec![0x21]);
    }

    #[test]
    fn size_change_starts_over() {
        let mut il = Interlace::default();
        run(&mut il, &[1, 1]);
        run(&mut il, &[2, 2]);
        assert_eq!(run(&mut il, &[1, 1, 1]), vec![0x11; 3]);
    }
}
