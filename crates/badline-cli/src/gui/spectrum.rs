//! Spectrum display (#40, M48 S3): the output's level in logarithmic frequency
//! bands from an FFT of the last samples. Pure.

/// Samples per FFT (≈ 43 ms at 48 kHz).
pub const N: usize = 2048;
/// Bands from `LOW` to `HIGH` Hz, spaced evenly in log frequency.
pub const BANDS: usize = 48;
const LOW: f32 = 40.0;
const HIGH: f32 = 16_000.0;
/// Shown range: `FLOOR` dB … 0 dB (full scale sine).
const FLOOR: f32 = -72.0;

/// In-place radix-2 FFT (`re`/`im` of length 2^k).
fn fft(re: &mut [f32], im: &mut [f32]) {
    let n = re.len();
    let mut j = 0;
    for i in 1..n {
        let mut bit = n >> 1;
        while j & bit != 0 {
            j ^= bit;
            bit >>= 1;
        }
        j |= bit;
        if i < j {
            re.swap(i, j);
            im.swap(i, j);
        }
    }
    let mut len = 2;
    while len <= n {
        let ang = -2.0 * std::f32::consts::PI / len as f32;
        let (wr, wi) = (ang.cos(), ang.sin());
        for start in (0..n).step_by(len) {
            let (mut cr, mut ci) = (1.0f32, 0.0f32);
            for k in 0..len / 2 {
                let (a, b) = (start + k, start + k + len / 2);
                let tr = re[b] * cr - im[b] * ci;
                let ti = re[b] * ci + im[b] * cr;
                re[b] = re[a] - tr;
                im[b] = im[a] - ti;
                re[a] += tr;
                im[a] += ti;
                (cr, ci) = (cr * wr - ci * wi, cr * wi + ci * wr);
            }
        }
        len <<= 1;
    }
}

/// Level per band, 0 (≤ `FLOOR` dB) … 1 (0 dB), of the last `N` samples (fewer:
/// zero padded) at `rate` Hz. A band is the strongest bin in its range.
pub fn bands(samples: &[f32], rate: u32) -> [f32; BANDS] {
    let mut re = vec![0.0f32; N];
    let mut im = vec![0.0f32; N];
    let tail = &samples[samples.len().saturating_sub(N)..];
    for (i, &x) in tail.iter().enumerate() {
        let w = 0.5 - 0.5 * (2.0 * std::f32::consts::PI * i as f32 / (N - 1) as f32).cos();
        re[i] = x * w;
    }
    fft(&mut re, &mut im);
    // Full-scale sine with a Hann window: amplitude N/4 in its bin.
    let norm = 4.0 / N as f32;
    let hz = rate as f32 / N as f32;
    let mut out = [0.0; BANDS];
    let ratio = (HIGH / LOW).ln();
    for (b, o) in out.iter_mut().enumerate() {
        let f0 = LOW * (ratio * b as f32 / BANDS as f32).exp();
        let f1 = LOW * (ratio * (b + 1) as f32 / BANDS as f32).exp();
        let k0 = ((f0 / hz).round() as usize).max(1);
        let k1 = ((f1 / hz).round() as usize).clamp(k0 + 1, N / 2);
        let peak = (k0..k1)
            .map(|k| (re[k] * re[k] + im[k] * im[k]).sqrt() * norm)
            .fold(0.0f32, f32::max);
        let db = 20.0 * peak.max(1e-9).log10();
        *o = ((db - FLOOR) / -FLOOR).clamp(0.0, 1.0);
    }
    out
}

/// Band of a frequency (for tests and labels).
pub fn band_of(f: f32) -> usize {
    let b = (f / LOW).ln() / (HIGH / LOW).ln() * BANDS as f32;
    (b.max(0.0) as usize).min(BANDS - 1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_sine_lights_its_band() {
        let rate = 48_000;
        for f in [100.0f32, 440.0, 3000.0, 12_000.0] {
            let s: Vec<f32> = (0..N)
                .map(|i| 0.5 * (2.0 * std::f32::consts::PI * f * i as f32 / rate as f32).sin())
                .collect();
            let b = bands(&s, rate);
            let top = (0..BANDS).max_by(|&x, &y| b[x].total_cmp(&b[y])).unwrap();
            assert!(top.abs_diff(band_of(f)) <= 1, "{f} Hz: band {top}");
            // 0.5 full scale ≈ −6 dB.
            assert!(
                (b[top] - (1.0 - 6.0 / 72.0)).abs() < 0.03,
                "{f}: {}",
                b[top]
            );
            // Far bands stay low.
            let far = if band_of(f) > BANDS / 2 { 0 } else { BANDS - 1 };
            assert!(b[far] < 0.3, "{f}: far band {}", b[far]);
        }
        assert!(bands(&[0.0; 10], rate).iter().all(|&x| x == 0.0));
    }
}
