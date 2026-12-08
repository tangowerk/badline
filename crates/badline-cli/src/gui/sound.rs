//! Audio output (cpal): a queue of stereo frames drained by the device callback
//! (mono = both channels the same).

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{FromSample, SizedSample};

/// Preferred device rate.
pub const PREFERRED_RATE: u32 = 48_000;

struct Queue {
    buf: Mutex<VecDeque<[f32; 2]>>,
    /// Device callbacks that found too few samples.
    underruns: AtomicU64,
}

/// An open output stream (or a silent stand-in when there is no device).
pub struct Audio {
    pub rate: u32,
    queue: Arc<Queue>,
    /// Kept alive for the stream's lifetime; `None` = no device (silent).
    stream: Option<cpal::Stream>,
}

impl Audio {
    /// Open the default output device; on failure a silent stand-in (reported once).
    pub fn open(latency_samples: usize) -> Audio {
        let queue = Arc::new(Queue {
            buf: Mutex::new(VecDeque::with_capacity(latency_samples * 8)),
            underruns: AtomicU64::new(0),
        });
        match open_stream(&queue, latency_samples) {
            Ok((stream, rate)) => Audio {
                rate,
                queue,
                stream: Some(stream),
            },
            Err(e) => {
                eprintln!("audio: {e} – running without sound");
                Audio {
                    rate: PREFERRED_RATE,
                    queue,
                    stream: None,
                }
            }
        }
    }

    pub fn has_device(&self) -> bool {
        self.stream.is_some()
    }

    /// Queue mono samples (dropped without a device).
    pub fn push(&self, samples: &[f32]) {
        if self.stream.is_some() {
            self.queue
                .buf
                .lock()
                .unwrap()
                .extend(samples.iter().map(|&s| [s, s]));
        }
    }

    /// Queue stereo frames from sum and side signal: left = sum + side, right =
    /// sum − side (voice panorama, #40).
    pub fn push_stereo(&self, sum: &[f32], side: &[f32]) {
        if self.stream.is_some() {
            self.queue
                .buf
                .lock()
                .unwrap()
                .extend(sum.iter().zip(side).map(|(&m, &s)| [m + s, m - s]));
        }
    }

    /// Samples waiting in the queue.
    pub fn fill(&self) -> usize {
        self.queue.buf.lock().unwrap().len()
    }

    /// Drop everything queued and put `n` samples of `level` in front (refill after
    /// warp/loads without a gap or click: `level` = the last sample played).
    pub fn refill(&self, n: usize, level: f32) {
        let mut b = self.queue.buf.lock().unwrap();
        b.clear();
        b.extend(std::iter::repeat_n([level, level], n));
    }

    /// Drop the oldest samples beyond `keep` (the device started late or stalled:
    /// the drift controller would take many seconds to drain that much).
    pub fn trim(&self, keep: usize) {
        let mut b = self.queue.buf.lock().unwrap();
        let n = b.len().saturating_sub(keep);
        b.drain(..n);
    }

    pub fn underruns(&self) -> u64 {
        self.queue.underruns.load(Ordering::Relaxed)
    }
}

fn open_stream(queue: &Arc<Queue>, latency: usize) -> Result<(cpal::Stream, u32), String> {
    let host = cpal::default_host();
    let device = host.default_output_device().ok_or("no output device")?;
    let default = device.default_output_config().map_err(|e| e.to_string())?;
    // 48 kHz with the default format if the device offers it, else its default rate.
    let supported = device
        .supported_output_configs()
        .ok()
        .and_then(|mut it| {
            it.find(|c| {
                c.sample_format() == default.sample_format()
                    && c.channels() == default.channels()
                    && c.min_sample_rate() <= PREFERRED_RATE
                    && PREFERRED_RATE <= c.max_sample_rate()
            })
        })
        .map(|c| c.with_sample_rate(PREFERRED_RATE))
        .unwrap_or(default);
    let mut config = supported.config();
    // A device period of a quarter of the target latency (clamped to what it offers).
    let want = (latency as u32 / 4).max(64);
    config.buffer_size = match supported.buffer_size() {
        cpal::SupportedBufferSize::Range { min, max } => {
            cpal::BufferSize::Fixed(want.clamp(*min, *max))
        }
        cpal::SupportedBufferSize::Unknown => cpal::BufferSize::Default,
    };
    let rate = config.sample_rate;
    let format = supported.sample_format();
    let stream = build_any(format, &device, &config, queue).or_else(|e| {
        // Some backends reject a fixed period: retry with the default one.
        if matches!(config.buffer_size, cpal::BufferSize::Default) {
            return Err(e);
        }
        config.buffer_size = cpal::BufferSize::Default;
        build_any(format, &device, &config, queue)
    })?;
    stream.play().map_err(|e| e.to_string())?;
    Ok((stream, rate))
}

fn build_any(
    format: cpal::SampleFormat,
    device: &cpal::Device,
    config: &cpal::StreamConfig,
    queue: &Arc<Queue>,
) -> Result<cpal::Stream, String> {
    match format {
        cpal::SampleFormat::F32 => build::<f32>(device, config, queue),
        cpal::SampleFormat::I16 => build::<i16>(device, config, queue),
        cpal::SampleFormat::U16 => build::<u16>(device, config, queue),
        cpal::SampleFormat::I32 => build::<i32>(device, config, queue),
        f => Err(format!("unsupported sample format {f:?}")),
    }
}

fn build<T>(
    device: &cpal::Device,
    config: &cpal::StreamConfig,
    queue: &Arc<Queue>,
) -> Result<cpal::Stream, String>
where
    T: SizedSample + FromSample<f32>,
{
    let channels = config.channels as usize;
    let q = Arc::clone(queue);
    let mut last = [0.0f32; 2];
    device
        .build_output_stream(
            *config,
            move |out: &mut [T], _| {
                let mut buf = q.buf.lock().unwrap();
                let frames = out.len() / channels;
                if buf.len() < frames {
                    q.underruns.fetch_add(1, Ordering::Relaxed);
                }
                for frame in out.chunks_mut(channels) {
                    // Underrun: hold the last level (no click), the queue refills.
                    if let Some(s) = buf.pop_front() {
                        last = s;
                    }
                    match frame {
                        [mono] => *mono = T::from_sample((last[0] + last[1]) / 2.0),
                        [l, r, rest @ ..] => {
                            *l = T::from_sample(last[0]);
                            *r = T::from_sample(last[1]);
                            // Centre/LFE/surround: the sum.
                            rest.fill(T::from_sample((last[0] + last[1]) / 2.0));
                        }
                        [] => {}
                    }
                }
            },
            |e| eprintln!("audio: {e}"),
            None,
        )
        .map_err(|e| e.to_string())
}
