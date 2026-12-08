//! Video recording (#57): the C64 picture, integer-scaled with sharp pixels, as
//! H.264 (openh264) and the SID output as AAC-LC (chelys) in an MP4 file.
//!
//! Time comes from the emulation, not the wall clock: every recorded frame lasts
//! exactly one C64 frame (`frame_cycles` at `clock_hz`, PAL 50.125 fps), and its
//! audio is resampled to exactly the 48 kHz samples that frame spans – whatever
//! rate the host's drift control ran the SID at. Picture and sound therefore stay
//! in sync over any length. Encoding runs on its own thread; when it falls behind,
//! frames are dropped by stretching the previous one (sound is never dropped).

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, SyncSender, TrySendError, sync_channel};
use std::thread::JoinHandle;

use openh264::encoder::{
    Complexity, Encoder, EncoderConfig, FrameRate, IntraFramePeriod, RateControlMode, UsageType,
    VuiConfig,
};
use openh264::formats::YUVSlices;

/// Audio sample rate of recordings.
pub const AUDIO_RATE: u32 = 48_000;
const AUDIO_BITRATE: u32 = 160_000;
/// Frames waiting for the encoder before new ones are dropped (5 s of PAL).
const QUEUE: usize = 250;
/// Largest picture the integer scale may reach.
const MAX_W: usize = 1920;
const MAX_H: usize = 1200;

/// What gets recorded.
#[derive(Clone, Debug)]
pub struct Spec {
    /// Cropped C64 picture in C64 pixels.
    pub width: usize,
    pub height: usize,
    /// Cycles per frame and machine clock (PAL 19656 at 985248 Hz).
    pub frame_cycles: u32,
    pub clock_hz: u32,
    pub palette: [[u8; 3]; 16],
    /// The window as shown (overlays, CRT look): `width × height` is the encoded
    /// size, frames come as [`WinImage`]s of any size (scaled to fit).
    pub window: bool,
}

/// A picture of the window as presented (GUI recording "as in the window").
#[derive(Clone, Debug)]
pub struct WinImage {
    pub w: usize,
    pub h: usize,
    /// Byte order B, G, R, A (else R, G, B, A); sRGB-encoded either way.
    pub bgra: bool,
    /// `w × h` pixels, 4 bytes each, rows packed.
    pub data: Vec<u8>,
}

impl Spec {
    /// Recording of `crop` of a machine with timing `t`.
    pub fn for_timing(
        t: &badline_core::c64::vic::Timing,
        crop: crate::screenshot::Crop,
        palette: [[u8; 3]; 16],
    ) -> Spec {
        Spec {
            width: crop.w,
            height: crop.h,
            frame_cycles: t.cycles as u32 * t.lines as u32,
            clock_hz: t.clock_hz,
            palette,
            window: false,
        }
    }

    /// Recording of the window (`w × h` physical pixels) as shown: scaled down to
    /// fit the size limit, aspect kept.
    pub fn for_window((w, h): (usize, usize), t: &badline_core::c64::vic::Timing) -> Spec {
        let f = (MAX_W as f64 / w.max(1) as f64)
            .min(MAX_H as f64 / h.max(1) as f64)
            .min(1.0);
        let even = |v: f64| ((v.round() as usize).max(2) + 1) & !1;
        Spec {
            width: even(w as f64 * f),
            height: even(h as f64 * f),
            frame_cycles: t.cycles as u32 * t.lines as u32,
            clock_hz: t.clock_hz,
            palette: [[0; 3]; 16],
            window: true,
        }
    }

    /// Integer scale for a picture of about 1080 lines (YouTube & co. keep the pixels
    /// sharp at that size; smaller videos get blurred by the players).
    pub fn scale(&self) -> usize {
        if self.window {
            return 1;
        }
        (1..=6)
            .rev()
            .find(|s| self.width * s <= MAX_W && self.height * s <= MAX_H)
            .unwrap_or(1)
    }

    /// Size of the encoded picture (even, as 4:2:0 needs).
    pub fn out_size(&self) -> (usize, usize) {
        let s = self.scale();
        ((self.width * s + 1) & !1, (self.height * s + 1) & !1)
    }

    /// 48 kHz samples from the start up to the end of frame `n` (exact, no drift).
    fn audio_end(&self, n: u64) -> u64 {
        (n as u128 * self.frame_cycles as u128 * AUDIO_RATE as u128 / self.clock_hz as u128) as u64
    }
}

enum Msg {
    /// One frame: cropped palette indices (`width × height`) and its sound.
    Frame(Vec<u8>, Vec<f32>),
    /// One frame of a window recording.
    Window(Arc<WinImage>, Vec<f32>),
    /// A frame the encoder had no time for: only its sound.
    Skipped(Vec<f32>),
}

/// What a finished recording holds.
#[derive(Clone, Debug)]
pub struct Summary {
    pub path: PathBuf,
    pub frames: u64,
    pub dropped: u64,
    pub seconds: f64,
    pub bytes: u64,
}

/// A running recording.
pub struct Recorder {
    path: PathBuf,
    spec: Spec,
    tx: Option<SyncSender<Msg>>,
    thread: Option<JoinHandle<Result<(u64, u64), String>>>,
    frames: u64,
    dropped: u64,
}

impl Recorder {
    /// Create the file and start the encoder thread.
    pub fn start(path: &Path, spec: Spec) -> Result<Recorder, String> {
        if spec.width == 0 || spec.height == 0 || spec.frame_cycles == 0 || spec.clock_hz == 0 {
            return Err("empty picture".into());
        }
        if let Some(d) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
            std::fs::create_dir_all(d).map_err(|e| format!("{}: {e}", d.display()))?;
        }
        let file = std::fs::File::create(path).map_err(|e| format!("{}: {e}", path.display()))?;
        let (tx, rx) = sync_channel(QUEUE);
        let s = spec.clone();
        let thread = std::thread::Builder::new()
            .name("recorder".into())
            .spawn(move || encode(file, &s, rx))
            .map_err(|e| e.to_string())?;
        Ok(Recorder {
            path: path.to_path_buf(),
            spec,
            tx: Some(tx),
            thread: Some(thread),
            frames: 0,
            dropped: 0,
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn spec(&self) -> &Spec {
        &self.spec
    }

    /// Recorded length so far.
    pub fn seconds(&self) -> f64 {
        self.frames as f64 * self.spec.frame_cycles as f64 / self.spec.clock_hz as f64
    }

    /// Frames dropped so far because the encoder was too slow.
    pub fn dropped(&self) -> u64 {
        self.dropped
    }

    /// Add one frame: `pixels` = cropped palette indices (`width × height`, upper
    /// nibble ignored), `audio` = the SID samples produced during it (any rate).
    /// Returns false when the encoder stopped (error – see [`Recorder::finish`]).
    pub fn frame(&mut self, pixels: Vec<u8>, audio: Vec<f32>) -> bool {
        debug_assert_eq!(pixels.len(), self.spec.width * self.spec.height);
        let Some(tx) = &self.tx else {
            return false;
        };
        self.frames += 1;
        match tx.try_send(Msg::Frame(pixels, audio)) {
            Ok(()) => true,
            Err(TrySendError::Full(Msg::Frame(_, a))) => {
                self.dropped += 1;
                // Sound is small and must not be lost: wait for room.
                tx.send(Msg::Skipped(a)).is_ok()
            }
            Err(_) => {
                self.tx = None;
                false
            }
        }
    }

    /// Add one frame of a window recording (`None`: no picture yet – the previous
    /// one is held, the sound is kept).
    pub fn frame_window(&mut self, img: Option<Arc<WinImage>>, audio: Vec<f32>) -> bool {
        let Some(tx) = &self.tx else {
            return false;
        };
        self.frames += 1;
        let msg = match img {
            Some(i) => Msg::Window(i, audio),
            None => Msg::Skipped(audio),
        };
        match tx.try_send(msg) {
            Ok(()) => true,
            Err(TrySendError::Full(Msg::Window(_, a) | Msg::Skipped(a))) => {
                self.dropped += 1;
                tx.send(Msg::Skipped(a)).is_ok()
            }
            Err(_) => {
                self.tx = None;
                false
            }
        }
    }

    /// Add one frame like [`Recorder::frame`], but wait for the encoder instead of
    /// dropping it (saving an instant replay).
    pub fn frame_wait(&mut self, pixels: Vec<u8>, audio: Vec<f32>) -> bool {
        debug_assert_eq!(pixels.len(), self.spec.width * self.spec.height);
        let Some(tx) = &self.tx else {
            return false;
        };
        self.frames += 1;
        if tx.send(Msg::Frame(pixels, audio)).is_err() {
            self.tx = None;
            return false;
        }
        true
    }

    /// Encode what is queued, write the index and close the file.
    pub fn finish(mut self) -> Result<Summary, String> {
        self.tx = None;
        let res = self
            .thread
            .take()
            .map(|t| t.join().unwrap_or_else(|_| Err("encoder crashed".into())))
            .unwrap_or(Err("not running".into()));
        let (frames, dropped) = res?;
        let bytes = std::fs::metadata(&self.path).map_or(0, |m| m.len());
        Ok(Summary {
            path: self.path.clone(),
            frames,
            dropped: dropped.max(self.dropped),
            seconds: self.seconds(),
            bytes,
        })
    }
}

impl Drop for Recorder {
    fn drop(&mut self) {
        // Close the file properly even when the caller forgot finish().
        self.tx = None;
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// The `crop` of a framebuffer `width` columns wide (rows past the end wrap, as in
/// the NTSC visible crop), as palette indices.
pub fn crop_pixels(fb: &[u8], width: usize, crop: crate::screenshot::Crop) -> Vec<u8> {
    let lines = fb.len() / width;
    let mut out = Vec::with_capacity(crop.w * crop.h);
    for y in 0..crop.h {
        out.extend_from_slice(&fb[(crop.y + y) % lines * width + crop.x..][..crop.w]);
    }
    out
}

/// YUV (BT.709, limited range) of each palette entry.
fn yuv_palette(p: &[[u8; 3]; 16]) -> [[u8; 3]; 16] {
    p.map(|[r, g, b]| {
        let (r, g, b) = (r as f32 / 255.0, g as f32 / 255.0, b as f32 / 255.0);
        let y = 0.2126 * r + 0.7152 * g + 0.0722 * b;
        let q = |v: f32| v.round().clamp(0.0, 255.0) as u8;
        [
            q(16.0 + 219.0 * y),
            q(128.0 + 224.0 * (b - y) / 1.8556),
            q(128.0 + 224.0 * (r - y) / 1.5748),
        ]
    })
}

/// Scaled planes of one frame.
struct Planes {
    w: usize,
    h: usize,
    y: Vec<u8>,
    u: Vec<u8>,
    v: Vec<u8>,
}

impl Planes {
    fn new((w, h): (usize, usize)) -> Planes {
        Planes {
            w,
            h,
            y: vec![16; w * h],
            u: vec![128; w * h / 4],
            v: vec![128; w * h / 4],
        }
    }

    /// Nearest-neighbour scale of `idx` (`sw × sh`) by `s` into the planes.
    fn fill(&mut self, idx: &[u8], sw: usize, s: usize, lut: &[[u8; 3]; 16]) {
        let sh = idx.len() / sw;
        for y in 0..(sh * s).min(self.h) {
            let src = &idx[(y / s) * sw..][..sw];
            let row = &mut self.y[y * self.w..][..sw * s];
            for (x, p) in row.iter_mut().enumerate() {
                *p = lut[(src[x / s] & 15) as usize][0];
            }
        }
        let cw = self.w / 2;
        for y in 0..(sh * s / 2).min(self.h / 2) {
            let src = &idx[(y * 2 / s) * sw..][..sw];
            for x in 0..(sw * s / 2).min(cw) {
                let c = lut[(src[x * 2 / s] & 15) as usize];
                self.u[y * cw + x] = c[1];
                self.v[y * cw + x] = c[2];
            }
        }
    }
}

impl Planes {
    /// Nearest-neighbour scale of a window picture to the planes (BT.709 limited).
    fn fill_window(&mut self, img: &WinImage) {
        let (r, b) = if img.bgra { (2, 0) } else { (0, 2) };
        let px = |x: usize, y: usize| {
            let sx = x * img.w / self.w;
            let sy = y * img.h / self.h;
            let p = &img.data[(sy * img.w + sx) * 4..][..4];
            (
                p[r] as f32 / 255.0,
                p[1] as f32 / 255.0,
                p[b] as f32 / 255.0,
            )
        };
        if img.w == 0 || img.h == 0 || img.data.len() < img.w * img.h * 4 {
            return;
        }
        let q = |v: f32| v.round().clamp(0.0, 255.0) as u8;
        for y in 0..self.h {
            for x in 0..self.w {
                let (r, g, b) = px(x, y);
                self.y[y * self.w + x] = q(16.0 + 219.0 * (0.2126 * r + 0.7152 * g + 0.0722 * b));
            }
        }
        let cw = self.w / 2;
        for y in 0..self.h / 2 {
            for x in 0..cw {
                let (r, g, b) = px(x * 2, y * 2);
                let l = 0.2126 * r + 0.7152 * g + 0.0722 * b;
                self.u[y * cw + x] = q(128.0 + 224.0 * (b - l) / 1.8556);
                self.v[y * cw + x] = q(128.0 + 224.0 * (r - l) / 1.5748);
            }
        }
    }
}

/// Linear resampler that turns each frame's block into an exact sample count;
/// keeps the last input sample so blocks join without steps.
#[derive(Default)]
struct Fit {
    last: f32,
}

impl Fit {
    fn block(&mut self, input: &[f32], count: usize, out: &mut Vec<f32>) {
        if input.is_empty() {
            // No sound (warp, pause in the sound path): hold, then silence.
            out.extend(std::iter::repeat_n(0.0, count));
            self.last = 0.0;
            return;
        }
        let m = input.len() as f64;
        for k in 0..count {
            // Position in [prev last, input...]: 0 = previous block's last sample.
            let pos = (k + 1) as f64 * m / count as f64;
            let i = pos.floor() as usize;
            let f = (pos - i as f64) as f32;
            let a = if i == 0 { self.last } else { input[i - 1] };
            let b = input.get(i).copied().unwrap_or(input[input.len() - 1]);
            out.push(a + (b - a) * f);
        }
        self.last = input[input.len() - 1];
    }
}

/// Strip an Annex B start code.
fn nal_body(n: &[u8]) -> &[u8] {
    if n.starts_with(&[0, 0, 0, 1]) {
        &n[4..]
    } else if n.starts_with(&[0, 0, 1]) {
        &n[3..]
    } else {
        n
    }
}

/// One encoded video frame waiting for its duration.
struct Pending {
    data: Vec<u8>,
    sync: bool,
    start: u64,
    frames: u32,
}

fn encode(file: std::fs::File, spec: &Spec, rx: Receiver<Msg>) -> Result<(u64, u64), String> {
    let (ow, oh) = spec.out_size();
    let scale = spec.scale();
    let fps = spec.clock_hz as f32 / spec.frame_cycles as f32;
    let cfg = EncoderConfig::new()
        .usage_type(UsageType::CameraVideoRealTime)
        // No rate control: constant quality, small files for C64 pictures, and no
        // frame skipping (openh264 warns about bitrate modes without it).
        .rate_control_mode(RateControlMode::Off)
        .max_frame_rate(FrameRate::from_hz(fps))
        .skip_frames(false)
        .complexity(Complexity::Low)
        .intra_frame_period(IntraFramePeriod::from_num_frames(fps.round() as u32 * 2))
        .vui(VuiConfig::bt709());
    let mut enc = Encoder::with_api_config(openh264::OpenH264API::from_source(), cfg)
        .map_err(|e| format!("H.264 encoder: {e}"))?;
    let acfg = chelys_aac::Config::new(
        AUDIO_RATE,
        1,
        chelys_aac::Rate::Constant {
            bits_per_second: AUDIO_BITRATE,
        },
    )
    .framing(chelys_aac::Framing::Raw);
    let mut aenc = chelys_aac::Encoder::new(acfg).map_err(|e| format!("AAC encoder: {e:?}"))?;

    let lut = yuv_palette(&spec.palette);
    let mut planes = Planes::new((ow, oh));
    let mut fit = Fit::default();
    let mut pcm: Vec<f32> = Vec::new();
    // The AAC decoder delays by `DELAY` samples (priming): drop as many from the
    // start so the sound lines up with the picture.
    let mut skip_audio = chelys_aac::DELAY;
    let mut aac: Vec<Vec<u8>> = Vec::new();
    let mut video: Vec<Pending> = Vec::new();
    let (mut sps, mut pps) = (Vec::new(), Vec::new());
    let (mut n, mut dropped) = (0u64, 0u64);

    let audio_for = |n: u64, a: &[f32], fit: &mut Fit, pcm: &mut Vec<f32>| {
        let count = (spec.audio_end(n + 1) - spec.audio_end(n)) as usize;
        fit.block(a, count, pcm);
    };
    // Encoded video is kept in memory until the end: the MP4 index needs SPS/PPS
    // before the first sample, and a C64 picture compresses to a few MB per minute.
    for msg in rx {
        match msg {
            Msg::Frame(_, ref a) | Msg::Window(_, ref a) => {
                audio_for(n, a, &mut fit, &mut pcm);
                match &msg {
                    Msg::Frame(idx, _) => planes.fill(idx, spec.width, scale, &lut),
                    Msg::Window(img, _) => planes.fill_window(img),
                    Msg::Skipped(_) => unreachable!(),
                }
                let src = YUVSlices::new(
                    (&planes.y, &planes.u, &planes.v),
                    (ow, oh),
                    (ow, ow / 2, ow / 2),
                );
                let bs = enc.encode(&src).map_err(|e| format!("H.264: {e}"))?;
                let mut data = Vec::new();
                let mut sync = false;
                for l in 0..bs.num_layers() {
                    let layer = bs.layer(l).unwrap();
                    for i in 0..layer.nal_count() {
                        let nal = nal_body(layer.nal_unit(i).unwrap());
                        match nal.first().map(|b| b & 0x1F) {
                            Some(7) => sps = nal.to_vec(),
                            Some(8) => pps = nal.to_vec(),
                            Some(t) => {
                                sync |= t == 5;
                                data.extend_from_slice(&(nal.len() as u32).to_be_bytes());
                                data.extend_from_slice(nal);
                            }
                            None => {}
                        }
                    }
                }
                if !data.is_empty() {
                    video.push(Pending {
                        data,
                        sync,
                        start: n,
                        frames: 1,
                    });
                } else if let Some(p) = video.last_mut() {
                    p.frames += 1;
                }
            }
            Msg::Skipped(a) => {
                audio_for(n, &a, &mut fit, &mut pcm);
                dropped += 1;
                if let Some(p) = video.last_mut() {
                    p.frames += 1;
                }
            }
        }
        n += 1;
        // Encode whole AAC frames as they fill up.
        let take = pcm.len() / 1024 * 1024;
        if take > 0 {
            let mut chunk: Vec<f32> = pcm.drain(..take).collect();
            let cut = skip_audio.min(chunk.len());
            chunk.drain(..cut);
            skip_audio -= cut;
            let mut sink = |f: &[u8]| aac.push(f.to_vec());
            aenc.encode_interleaved(&chunk, &mut sink)
                .map_err(|e| format!("AAC: {e:?}"))?;
        }
    }
    {
        let cut = skip_audio.min(pcm.len());
        pcm.drain(..cut);
        let mut sink = |f: &[u8]| aac.push(f.to_vec());
        aenc.encode_interleaved(&pcm, &mut sink)
            .map_err(|e| format!("AAC: {e:?}"))?;
        aenc.finish(&mut sink);
    }
    write_mp4(file, spec, (ow, oh), (&sps, &pps), &video, &aac)?;
    Ok((n, dropped))
}

fn write_mp4(
    file: std::fs::File,
    spec: &Spec,
    (ow, oh): (usize, usize),
    (sps, pps): (&[u8], &[u8]),
    video: &[Pending],
    aac: &[Vec<u8>],
) -> Result<(), String> {
    use mp4::{
        AacConfig, AudioObjectType, AvcConfig, ChannelConfig, MediaConfig, Mp4Config, Mp4Sample,
        Mp4Writer, SampleFreqIndex, TrackConfig, TrackType,
    };
    let e = |e: mp4::Error| format!("MP4: {e}");
    let brand = |s: &str| s.parse().unwrap();
    let mut w = Mp4Writer::write_start(
        std::io::BufWriter::new(file),
        &Mp4Config {
            major_brand: brand("isom"),
            minor_version: 512,
            compatible_brands: vec![brand("isom"), brand("iso2"), brand("avc1"), brand("mp41")],
            timescale: 1000,
        },
    )
    .map_err(e)?;
    let mut track = 0;
    if !video.is_empty() {
        track += 1;
        w.add_track(&TrackConfig {
            track_type: TrackType::Video,
            // One tick per C64 cycle: every frame lasts exactly `frame_cycles`.
            timescale: spec.clock_hz,
            language: "und".into(),
            media_conf: MediaConfig::AvcConfig(AvcConfig {
                width: ow as u16,
                height: oh as u16,
                seq_param_set: sps.to_vec(),
                pic_param_set: pps.to_vec(),
            }),
        })
        .map_err(e)?;
        for p in video {
            w.write_sample(
                track,
                &Mp4Sample {
                    start_time: p.start * spec.frame_cycles as u64,
                    duration: p.frames * spec.frame_cycles,
                    rendering_offset: 0,
                    is_sync: p.sync,
                    bytes: bytes::Bytes::copy_from_slice(&p.data),
                },
            )
            .map_err(e)?;
        }
    }
    if !aac.is_empty() {
        track += 1;
        w.add_track(&TrackConfig {
            track_type: TrackType::Audio,
            timescale: AUDIO_RATE,
            language: "und".into(),
            media_conf: MediaConfig::AacConfig(AacConfig {
                bitrate: AUDIO_BITRATE,
                profile: AudioObjectType::AacLowComplexity,
                freq_index: SampleFreqIndex::Freq48000,
                chan_conf: ChannelConfig::Mono,
            }),
        })
        .map_err(e)?;
        for (i, f) in aac.iter().enumerate() {
            w.write_sample(
                track,
                &Mp4Sample {
                    start_time: i as u64 * 1024,
                    duration: 1024,
                    rendering_offset: 0,
                    is_sync: true,
                    bytes: bytes::Bytes::copy_from_slice(f),
                },
            )
            .map_err(e)?;
        }
    }
    w.write_end().map_err(e)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec() -> Spec {
        Spec {
            width: 384,
            height: 272,
            frame_cycles: 19_656,
            clock_hz: 985_248,
            palette: badline_core::c64::palette::colodore(Default::default()),
            window: false,
        }
    }

    #[test]
    fn pal_visible_scales_to_about_1080_lines() {
        assert_eq!(spec().scale(), 4);
        assert_eq!(spec().out_size(), (1536, 1088));
    }

    #[test]
    fn audio_samples_per_frame_add_up_exactly() {
        let s = spec();
        // 50.125 fps: 957.6 samples per frame on average, no drift over an hour.
        let n = 180_450; // one hour of PAL frames
        let exact = n as f64 * 19_656.0 * 48_000.0 / 985_248.0;
        assert!((s.audio_end(n) as f64 - exact).abs() < 1.0);
    }

    #[test]
    fn fit_keeps_length_and_level() {
        let mut f = Fit::default();
        let mut out = Vec::new();
        for _ in 0..10 {
            f.block(&[0.5; 1003], 958, &mut out);
        }
        assert_eq!(out.len(), 9580);
        assert!(out[10..].iter().all(|&v| (v - 0.5).abs() < 1e-6));
    }

    #[test]
    fn recording_has_both_tracks_with_matching_length() {
        let dir = std::env::temp_dir().join(format!("bl-rec-{}", std::process::id()));
        let path = dir.join("t.mp4");
        let s = spec();
        let mut r = Recorder::start(&path, s.clone()).unwrap();
        for i in 0..100u32 {
            let px: Vec<u8> = (0..s.width * s.height)
                .map(|p| ((p / 8 + i as usize) % 16) as u8)
                .collect();
            let audio: Vec<f32> = (0..882)
                .map(|k| ((i * 882 + k) as f32 * 0.05).sin() * 0.3)
                .collect();
            assert!(r.frame(px, audio));
        }
        let sum = r.finish().unwrap();
        assert_eq!(sum.frames, 100);
        let f = std::fs::File::open(&path).unwrap();
        let size = f.metadata().unwrap().len();
        let m = mp4::Mp4Reader::read_header(std::io::BufReader::new(f), size).unwrap();
        let mut tracks: Vec<_> = m.tracks().values().collect();
        tracks.sort_by_key(|t| t.track_id());
        assert_eq!(tracks.len(), 2);
        let v = tracks[0];
        assert_eq!((v.width(), v.height()), (1536, 1088));
        assert_eq!(v.sample_count(), 100);
        let vd = v.duration().as_secs_f64();
        let ad = tracks[1].duration().as_secs_f64();
        assert!((vd - 100.0 / 50.124_57).abs() < 0.001, "video {vd}");
        // Audio: whole AAC frames, minus the priming cut – within one AAC frame.
        assert!((ad - vd).abs() < 0.05, "audio {ad} vs video {vd}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn window_recording_scales_to_the_limit_and_holds_missing_pictures() {
        let t = &badline_core::c64::vic::PAL;
        let s = Spec::for_window((3440, 1440), t);
        assert_eq!((s.width, s.height), (1920, 804));
        assert_eq!(s.out_size(), (1920, 804));
        let small = Spec::for_window((875, 601), t);
        assert_eq!((small.width, small.height), (876, 602));

        let dir = std::env::temp_dir().join(format!("bl-recw-{}", std::process::id()));
        let path = dir.join("w.mp4");
        let s = Spec::for_window((640, 360), t);
        let mut r = Recorder::start(&path, s).unwrap();
        // The first frames come before the window was read back once.
        assert!(r.frame_window(None, vec![0.0; 882]));
        for i in 0..20usize {
            let data: Vec<u8> = (0..320 * 180)
                .flat_map(|p| [(p + i) as u8, 128, 255 - p as u8, 255])
                .collect();
            let img = Arc::new(WinImage {
                w: 320,
                h: 180,
                bgra: i % 2 == 0,
                data,
            });
            assert!(r.frame_window(Some(img), vec![0.1; 882]));
        }
        let sum = r.finish().unwrap();
        assert_eq!(sum.frames, 21);
        let f = std::fs::File::open(&path).unwrap();
        let size = f.metadata().unwrap().len();
        let m = mp4::Mp4Reader::read_header(std::io::BufReader::new(f), size).unwrap();
        let v = m.tracks().values().find(|t| t.width() > 0).unwrap();
        assert_eq!((v.width(), v.height()), (640, 360));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn window_pictures_convert_to_bt709() {
        let mut p = Planes::new((4, 2));
        let white = WinImage {
            w: 2,
            h: 1,
            bgra: true,
            data: vec![255, 255, 255, 255, 0, 0, 255, 255],
        };
        p.fill_window(&white);
        assert_eq!(p.y[0], 235);
        // Pixel 1 of the source is red (B=0, G=0, R=255 in BGRA order).
        assert_eq!(p.y[2], 63);
        assert_eq!(p.v[1], 240);
    }
}
