//! Instant replay (#56): the last seconds of play are kept as compressed frames with
//! their sound, so "that was great / that was a bug" can be saved as a video
//! afterwards. Frames are the raw framebuffer (palette indices, lz4-compressed –
//! about 10-25 KB each), so the picture area and palette are chosen when saving;
//! sound is the SID output tapped like the video recording (before volume and
//! pitch keeping). Saving re-uses the recorder ([`crate::record`]) on a thread of
//! its own and never drops frames.

use std::collections::VecDeque;
use std::path::Path;
use std::sync::Arc;

use badline_core::c64::vic::VicModel;

/// Default buffer length in seconds.
pub const DEFAULT_SECONDS: u32 = 30;

/// One finished frame.
pub struct Frame {
    model: VicModel,
    /// lz4 block of the framebuffer (size prepended).
    packed: Vec<u8>,
    audio: Vec<f32>,
}

impl Frame {
    pub fn model(&self) -> VicModel {
        self.model
    }

    /// The framebuffer.
    pub fn pixels(&self) -> Vec<u8> {
        lz4_flex::block::decompress_size_prepended(&self.packed).unwrap_or_default()
    }

    pub fn audio(&self) -> &[f32] {
        &self.audio
    }

    fn bytes(&self) -> usize {
        self.packed.len() + self.audio.len() * 4
    }
}

/// Ring of the last frames.
pub struct Replay {
    ring: VecDeque<Arc<Frame>>,
    cap: usize,
    bytes: usize,
}

impl Replay {
    /// A ring for `seconds` of play at `fps` frames per second (0 s = off).
    pub fn new(seconds: u32, fps: f64) -> Replay {
        let mut r = Replay {
            ring: VecDeque::new(),
            cap: 0,
            bytes: 0,
        };
        r.set_seconds(seconds, fps);
        r
    }

    pub fn set_seconds(&mut self, seconds: u32, fps: f64) {
        self.cap = (seconds as f64 * fps).round() as usize;
        self.trim();
    }

    pub fn enabled(&self) -> bool {
        self.cap > 0
    }

    /// Keep a finished frame (`fb` = the whole framebuffer of a `model` machine,
    /// `audio` = the samples produced during it). A model change starts over – a
    /// video has one picture size.
    pub fn push(&mut self, model: VicModel, fb: &[u8], audio: Vec<f32>) {
        if self.cap == 0 {
            return;
        }
        if self.ring.back().is_some_and(|f| f.model != model) {
            self.clear();
        }
        let f = Frame {
            model,
            packed: lz4_flex::block::compress_prepend_size(fb),
            audio,
        };
        self.bytes += f.bytes();
        self.ring.push_back(Arc::new(f));
        self.trim();
    }

    fn trim(&mut self) {
        while self.ring.len() > self.cap {
            if let Some(f) = self.ring.pop_front() {
                self.bytes -= f.bytes();
            }
        }
    }

    pub fn clear(&mut self) {
        self.ring.clear();
        self.bytes = 0;
    }

    pub fn len(&self) -> usize {
        self.ring.len()
    }

    pub fn is_empty(&self) -> bool {
        self.ring.is_empty()
    }

    /// Memory held by the frames.
    pub fn bytes(&self) -> usize {
        self.bytes
    }

    /// The frames held now, oldest first (shared – the ring keeps running).
    pub fn snapshot(&self) -> Vec<Arc<Frame>> {
        self.ring.iter().cloned().collect()
    }
}

/// Write `frames` as an MP4 video of `crop` ("visible", "full" or "window") with
/// `palette`. Blocks until the file is complete.
pub fn save(
    frames: &[Arc<Frame>],
    path: &Path,
    crop: &str,
    palette: &str,
) -> Result<crate::record::Summary, String> {
    let model = frames.last().ok_or("nothing recorded yet")?.model;
    let t = model.timing();
    let crop = crate::screenshot::Crop::for_timing(crop, t)?;
    let palette = badline_core::c64::palette::for_machine(palette, model.is_ntsc())
        .or_else(|| badline_core::c64::palette::for_machine("colodore", model.is_ntsc()))
        .ok_or("no palette")?;
    let spec = crate::record::Spec::for_timing(t, crop, palette);
    let mut r = crate::record::Recorder::start(path, spec)?;
    for f in frames.iter().filter(|f| f.model == model) {
        let fb = f.pixels();
        if fb.len() != t.fb_width * t.lines as usize {
            continue;
        }
        let px = crate::record::crop_pixels(&fb, t.fb_width, crop);
        if !r.frame_wait(px, f.audio.clone()) {
            break;
        }
    }
    r.finish()
}

/// What a saved GIF holds.
pub struct GifSummary {
    pub frames: usize,
    pub seconds: f64,
    pub bytes: u64,
}

/// Write `frames` as an animated GIF (no sound) of `crop` at twice the C64 size
/// with `palette`. Only the changed rectangle of each frame is stored, unchanged
/// frames lengthen the previous one; frames that would last under 2/100 s (which
/// browsers stretch to 1/10 s) are merged into the next.
pub fn save_gif(
    frames: &[Arc<Frame>],
    path: &Path,
    crop: &str,
    palette: &str,
) -> Result<GifSummary, String> {
    const SCALE: usize = 2;
    let model = frames.last().ok_or("nothing recorded yet")?.model;
    let t = model.timing();
    let crop = crate::screenshot::Crop::for_timing(crop, t)?;
    let pal = badline_core::c64::palette::for_machine(palette, model.is_ntsc())
        .or_else(|| badline_core::c64::palette::for_machine("colodore", model.is_ntsc()))
        .ok_or("no palette")?;
    let (w, h) = (crop.w, crop.h);
    let (gw, gh) = (u16::try_from(w * SCALE), u16::try_from(h * SCALE));
    let (Ok(gw), Ok(gh)) = (gw, gh) else {
        return Err("picture too large".into());
    };
    if let Some(d) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
        std::fs::create_dir_all(d).map_err(|e| format!("{}: {e}", d.display()))?;
    }
    let file = std::fs::File::create(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let flat: Vec<u8> = pal.iter().flatten().copied().collect();
    let mut enc = gif::Encoder::new(std::io::BufWriter::new(file), gw, gh, &flat)
        .map_err(|e| e.to_string())?;
    enc.set_repeat(gif::Repeat::Infinite)
        .map_err(|e| e.to_string())?;
    let frame_cs = |n: usize| {
        (n as f64 * (t.cycles as f64 * t.lines as f64) / t.clock_hz as f64 * 100.0).round() as u64
    };
    // The frame waiting for its duration: rectangle (x, y, w, h) in C64 pixels and
    // the time it was first shown.
    let mut pending: Option<((usize, usize, usize, usize), u64)> = None;
    let mut prev: Option<Vec<u8>> = None;
    let mut written = 0;
    let write = |enc: &mut gif::Encoder<_>, img: &[u8], r: (usize, usize, usize, usize), delay| {
        let (x, y, rw, rh) = r;
        let mut buf = Vec::with_capacity(rw * rh * SCALE * SCALE);
        for row in y..y + rh {
            let line: Vec<u8> = img[row * w + x..][..rw]
                .iter()
                .flat_map(|&p| [p & 15; SCALE])
                .collect();
            for _ in 0..SCALE {
                buf.extend_from_slice(&line);
            }
        }
        let mut f =
            gif::Frame::from_indexed_pixels((rw * SCALE) as u16, (rh * SCALE) as u16, buf, None);
        f.left = (x * SCALE) as u16;
        f.top = (y * SCALE) as u16;
        f.delay = delay;
        f.dispose = gif::DisposalMethod::Keep;
        enc.write_frame(&f).map_err(|e| e.to_string())
    };
    let mut shown = Vec::new();
    let mut n = 0;
    for f in frames.iter().filter(|f| f.model == model) {
        let fb = f.pixels();
        if fb.len() != t.fb_width * t.lines as usize {
            continue;
        }
        let cur = crate::record::crop_pixels(&fb, t.fb_width, crop);
        let now = frame_cs(n);
        n += 1;
        let rect = match &prev {
            None => Some((0, 0, w, h)),
            Some(p) => changed_rect(p, &cur, w),
        };
        prev = Some(cur.clone());
        let Some(rect) = rect else {
            continue;
        };
        pending = Some(match pending {
            Some((r, start)) if now - start >= 2 => {
                write(&mut enc, &shown, r, (now - start) as u16)?;
                written += 1;
                (rect, now)
            }
            // Too short to show on its own: the next picture takes its place.
            Some((r, start)) => (union(r, rect), start),
            None => (rect, now),
        });
        shown.clone_from(&cur);
    }
    if let Some((r, start)) = pending {
        let end = frame_cs(n).max(start + 2);
        write(&mut enc, &shown, r, (end - start) as u16)?;
        written += 1;
    }
    drop(enc);
    let bytes = std::fs::metadata(path).map_or(0, |m| m.len());
    Ok(GifSummary {
        frames: written,
        seconds: frame_cs(n) as f64 / 100.0,
        bytes,
    })
}

/// Bounding box of the pixels that differ (`None` = identical).
fn changed_rect(a: &[u8], b: &[u8], w: usize) -> Option<(usize, usize, usize, usize)> {
    let (mut x0, mut y0, mut x1, mut y1) = (usize::MAX, usize::MAX, 0, 0);
    for (y, (ra, rb)) in a.chunks(w).zip(b.chunks(w)).enumerate() {
        if ra == rb {
            continue;
        }
        let first = ra.iter().zip(rb).position(|(p, q)| (p ^ q) & 15 != 0);
        let Some(first) = first else {
            continue;
        };
        let last = ra
            .iter()
            .zip(rb)
            .rposition(|(p, q)| (p ^ q) & 15 != 0)
            .unwrap();
        (x0, x1) = (x0.min(first), x1.max(last));
        (y0, y1) = (y0.min(y), y);
    }
    (x0 != usize::MAX).then(|| (x0, y0, x1 - x0 + 1, y1 - y0 + 1))
}

fn union(
    a: (usize, usize, usize, usize),
    b: (usize, usize, usize, usize),
) -> (usize, usize, usize, usize) {
    let (x0, y0) = (a.0.min(b.0), a.1.min(b.1));
    let (x1, y1) = ((a.0 + a.2).max(b.0 + b.2), (a.1 + a.3).max(b.1 + b.3));
    (x0, y0, x1 - x0, y1 - y0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fb(model: VicModel, v: u8) -> Vec<u8> {
        let t = model.timing();
        vec![v; t.fb_width * t.lines as usize]
    }

    #[test]
    fn ring_keeps_the_last_seconds() {
        let mut r = Replay::new(2, 50.0);
        for i in 0..150u8 {
            r.push(
                VicModel::Mos6569,
                &fb(VicModel::Mos6569, i & 15),
                vec![0.0; 960],
            );
        }
        assert_eq!(r.len(), 100);
        assert_eq!(r.snapshot()[0].pixels()[0], 50 & 15);
        let total: usize = r.snapshot().iter().map(|f| f.bytes()).sum();
        assert_eq!(r.bytes(), total);
        r.set_seconds(1, 50.0);
        assert_eq!(r.len(), 50);
        r.set_seconds(0, 50.0);
        assert!(r.is_empty() && !r.enabled());
        assert_eq!(r.bytes(), 0);
    }

    #[test]
    fn model_change_starts_over() {
        let mut r = Replay::new(10, 50.0);
        r.push(VicModel::Mos6569, &fb(VicModel::Mos6569, 1), vec![]);
        r.push(VicModel::Mos6567R8, &fb(VicModel::Mos6567R8, 2), vec![]);
        assert_eq!(r.len(), 1);
        assert_eq!(r.snapshot()[0].model(), VicModel::Mos6567R8);
    }

    #[test]
    fn saved_clip_has_all_frames() {
        let mut r = Replay::new(5, 50.0);
        let m = VicModel::Mos6569;
        for i in 0..100u32 {
            let mut px = fb(m, 6);
            let n = px.len();
            px[(i as usize * 37) % n] = 1;
            let audio = (0..983)
                .map(|k| ((k + i) as f32 * 0.05).sin() * 0.3)
                .collect();
            r.push(m, &px, audio);
        }
        let dir = std::env::temp_dir().join(format!("badline-replay-{}", std::process::id()));
        let path = dir.join("clip.mp4");
        let s = save(&r.snapshot(), &path, "visible", "colodore").unwrap();
        assert_eq!(s.frames, 100);
        assert_eq!(s.dropped, 0);
        assert!((s.seconds - 100.0 / 50.125).abs() < 0.01, "{}", s.seconds);
        assert!(s.bytes > 1000);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn gif_stores_changes_and_keeps_time() {
        let mut r = Replay::new(5, 50.0);
        let m = VicModel::Mos6569;
        for i in 0..100usize {
            let mut px = fb(m, 6);
            // A dot that moves every 5th frame.
            let t = m.timing();
            px[(100 + i / 5) * t.fb_width + 200] = 1;
            r.push(m, &px, vec![]);
        }
        let dir = std::env::temp_dir().join(format!("badline-gif-{}", std::process::id()));
        let path = dir.join("clip.gif");
        let s = save_gif(&r.snapshot(), &path, "visible", "colodore").unwrap();
        assert_eq!(s.frames, 20);
        assert!((s.seconds - 2.0).abs() < 0.02, "{}", s.seconds);
        // Decode: every frame lasts 1/10 s, the whole clip 2 s.
        let mut opts = gif::DecodeOptions::new();
        opts.set_color_output(gif::ColorOutput::Indexed);
        let mut d = opts.read_info(std::fs::File::open(&path).unwrap()).unwrap();
        assert_eq!((d.width(), d.height()), (768, 544));
        let mut total = 0;
        let mut n = 0;
        while let Some(f) = d.read_next_frame().unwrap() {
            total += f.delay as u32;
            n += 1;
            if n > 1 {
                assert_eq!((f.width, f.height), (2, 4), "only the dot's rows change");
            }
        }
        assert_eq!(n, 20);
        assert_eq!(total, 200);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn changed_rect_bounds_the_difference() {
        let a = vec![0u8; 12];
        let mut b = a.clone();
        assert_eq!(changed_rect(&a, &b, 4), None);
        b[5] = 3;
        b[10] = 1;
        assert_eq!(changed_rect(&a, &b, 4), Some((1, 1, 2, 2)));
        b[0] = 0x10; // upper nibble does not count
        assert_eq!(changed_rect(&a, &b, 4), Some((1, 1, 2, 2)));
    }
}
