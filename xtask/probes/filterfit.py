#!/usr/bin/env python3
"""Analyse a `cargo xtask u64-filter sweep` recording (M6c, own code).

usage: filterfit.py <dir> [wav]   (wav defaults to sweep.wav; sweep.badline.wav for ours)

Finds the two 1 kHz sawtooth markers, cuts the noise segments on the frame grid,
estimates each segment's PSD (Welch, Hann) and divides it by the unfiltered reference
of the same FC (cancels the noise spectrum and the U64 audio path). Per (FC, RES) the
LP/BP/HP magnitudes are fitted jointly with a 2-pole state-variable response
  |LP| = gL / D, |BP| = gB s / D, |HP| = gH s^2 / D, D = |1 - s^2 + j s/Q|, s = f/f0
(f0, Q shared, one gain per mode). Writes <wav-stem>.fit.txt:
  fc res f0 Q gL_dB gB_dB gH_dB rms_dB
and <wav-stem>.h.npz with the measured transfer functions."""
import sys, wave
import numpy as np

CLOCK = 985248.0
FRAME_CYCLES = 19656
NFFT = 2048


def load(path):
    w = wave.open(path)
    n, width = w.getnchannels(), w.getsampwidth()
    raw = w.readframes(w.getnframes())
    if width == 2:
        a = np.frombuffer(raw, dtype='<i2').astype(float) / 32768
    else:
        a = np.frombuffer(raw, dtype='<f4').astype(float)
    return a.reshape(-1, n).mean(1), w.getframerate()


def segments(d):
    head, segs = {}, []
    for line in open(d + '/segments.txt'):
        if line.startswith('# frames'):
            t = line.split()
            head = dict(zip(t[1::2], t[2::2]))
        elif not line.startswith('#'):
            segs.append(tuple(int(x) for x in line.split()))
    return int(head['frames']), segs


def tone_ratio(x, rate, hop):
    """Per hop: energy share of the 1 kHz fundamental (sawtooth marker detector)."""
    n = len(x) // hop
    k = np.arange(hop)
    c = np.exp(-2j * np.pi * 1000.0 / rate * k)
    blocks = x[:n * hop].reshape(n, hop)
    blocks = blocks - blocks.mean(1, keepdims=True)
    tone = np.abs(blocks @ c) ** 2 / hop
    total = (blocks ** 2).sum(1) + 1e-12
    return tone / total, (blocks ** 2).mean(1)


def markers(x, rate):
    hop = 480
    r, e = tone_ratio(x, rate, hop)
    on = (r > 0.15) & (e > 1e-5)
    runs, i = [], 0
    while i < len(on):
        if on[i]:
            j = i
            while j < len(on) and on[j]:
                j += 1
            if (j - i) * hop / rate > 0.3:
                runs.append(i)
            i = j
        else:
            i += 1
    if len(runs) < 2:
        raise SystemExit(f'markers not found ({len(runs)})')
    out = []
    for b in (runs[0], runs[-1]):
        # refine: first sample after the preceding quiet stretch that leaves its level
        a0 = max(0, (b - 4) * hop)
        seg = x[a0:(b + 2) * hop]
        quiet = seg[:hop * 2]
        thr = np.abs(quiet - quiet.mean()).max() * 3 + 1e-4
        idx = np.argmax(np.abs(seg - quiet.mean()) > thr)
        out.append(a0 + idx)
    return out


def welch(x, nfft):
    """Welch PSD (Hann, 50 % overlap); blocks with stream drop-outs (zero runs) skipped."""
    w = np.hanning(nfft)
    step = nfft // 2
    acc, n = np.zeros(nfft // 2 + 1), 0
    for i in range((len(x) - nfft) // step + 1):
        b = x[i * step:i * step + nfft]
        z = np.convolve(b == 0, np.ones(64), 'valid')
        if z.max() >= 64:
            continue
        b = (b - b.mean()) * w
        acc += np.abs(np.fft.rfft(b)) ** 2
        n += 1
    return acc / max(n, 1)


def bands(f, p, lo=30.0, hi=20000.0, per_oct=12, min_bins=6):
    """Average PSD bins into bands of 1/per_oct octave, but at least min_bins wide;
    returns centres and powers."""
    df = f[1] - f[0]
    edges = [lo]
    while edges[-1] < hi:
        edges.append(max(edges[-1] * 2 ** (1 / per_oct), edges[-1] + min_bins * df))
    cs, ps = [], []
    for a, b in zip(edges[:-1], edges[1:]):
        sel = (f >= a) & (f < b)
        if sel.any():
            cs.append(np.sqrt(a * b))
            ps.append(p[..., sel].mean(-1))
    return np.array(cs), np.stack(ps, -1)


def model(f, f0, q, fa, h=0.0):
    """LP/BP/HP magnitudes (dB) of a 2-integrator loop with lossy integrators
    w/(s + a). Parametrized by the resulting pole pair (f0, Q) and the loss fa (Hz):
    LP = f0^2/D, BP = f0 (s + fa)/D, HP = (s + fa)^2/D, D = s^2 + s f0/Q + f0^2.
    h (`--leak`, M6d 8580): part of the HP node in the BP output, BP += h s^2/D."""
    s = 1j * f
    d = s * s + s * f0 / q + f0 * f0
    return np.stack([20 * np.log10(np.abs(f0 * f0 / d)),
                     20 * np.log10(np.abs((f0 * (s + fa) + h * s * s) / d)),
                     20 * np.log10(np.abs((s + fa) ** 2 / d))])


def residual(f, hdb, wts, p):
    m = model(f, *np.exp(p[:3]), *p[3:])
    r = hdb - m
    g = (r * wts).sum(1) / (wts.sum(1) + 1e-12)
    return ((r - g[:, None]) * np.sqrt(wts)).ravel(), g


def fit(f, hdb, wts, lossy=True, leak=False):
    """Coarse grid over (f0, Q) with fa = 0, then Levenberg-Marquardt on log params."""
    best = None
    for f0 in np.exp(np.linspace(np.log(30), np.log(40000), 90)):
        for q in np.exp(np.linspace(np.log(0.2), np.log(20), 40)):
            p = np.log([f0, q, 1e-3])
            e = (residual(f, hdb, wts, p)[0] ** 2).sum()
            if best is None or e < best[0]:
                best = (e, p)
    p = best[1].copy()
    if lossy:
        p[2] = np.log(f0 * 0.01 if (f0 := np.exp(p[0])) else 1.0)
    free = [0, 1, 2] if lossy else [0, 1]
    if leak:
        best_l = None
        for h in (-0.6, -0.3, -0.1, 0.0, 0.1, 0.3, 0.6):
            q = np.append(p[:3], h)
            e = (residual(f, hdb, wts, q)[0] ** 2).sum()
            if best_l is None or e < best_l[0]:
                best_l = (e, q)
        p = best_l[1]
        free = free + [3]
    lam = 1e-2
    r, _ = residual(f, hdb, wts, p)
    for _ in range(200):
        J = np.zeros((len(r), len(free)))
        for k, i in enumerate(free):
            dp = p.copy()
            dp[i] += 1e-5
            J[:, k] = (residual(f, hdb, wts, dp)[0] - r) / 1e-5
        A = J.T @ J
        gstep = J.T @ r
        step = -np.linalg.solve(A + lam * np.diag(np.diag(A) + 1e-9), gstep)
        q = p.copy()
        q[free] += step
        q[0] = min(q[0], np.log(40000))
        q[1] = np.clip(q[1], np.log(0.1), np.log(100))
        q[2] = np.clip(q[2], np.log(0.1), q[0] + 1)
        r2, _ = residual(f, hdb, wts, q)
        if (r2 ** 2).sum() < (r ** 2).sum():
            p, r, lam = q, r2, lam / 3
            if np.abs(step).max() < 1e-6:
                break
        else:
            lam *= 4
            if lam > 1e8:
                break
    r, g = residual(f, hdb, wts, p)
    rms = np.sqrt((r ** 2).sum() / wts.sum())
    return np.append(np.exp(p[:3]), p[3:]), g, rms


def load_segments(d, name, nfft=4096):
    x, rate = load(d + '/' + name)
    nfft *= max(1, round(rate / 47983))  # same resolution for 4x-rate badline recordings
    frames, segs = segments(d)
    m0, m1 = markers(x, rate)
    # m1 - m0 = 35 + n*frames + 10 frames (+ the same small write offset in both)
    spf = (m1 - m0) / (35 + len(segs) * frames + 10)
    f = np.fft.rfftfreq(nfft, 1 / rate)
    psd = {}
    for idx, fc, res, filt, mode in segs:
        a = m0 + (35 + idx * frames + 4) * spf
        b = m0 + (35 + (idx + 1) * frames - 1) * spf
        psd[(fc, res, filt, mode)] = welch(x[int(a):int(b)], nfft)
    return rate, spf, f, psd, segs


def transfer(f, psd, hi=20000.0):
    """Per (fc, res): band centres, H in dB [LP, BP, HP] and fit weights (bins at least
    10 dB above the stream's noise floor, estimated as the minimum over all segments)."""
    fb, _ = bands(f, np.zeros_like(f), hi=hi)
    floor = np.min(np.stack([p for p in psd.values()]), 0)
    _, floor_b = bands(f, floor, hi=hi)
    # The unfiltered reference does not depend on FC: pool all of them.
    _, ref_b = bands(f, np.mean([p for k, p in psd.items() if k[2] == 0], 0), hi=hi)
    out = {}
    for (fc, res, filt, mode) in psd:
        if filt == 0 or mode != 1:  # filt = routing mask (1 voice: 1, 3 voices: 7)
            continue
        if not all((fc, res, filt, m) in psd for m in (1, 2, 4)):
            continue
        ref = ref_b
        rows, wts = [], []
        for m in (1, 2, 4):
            _, p = bands(f, psd[(fc, res, filt, m)], hi=hi)
            rows.append(10 * np.log10(p / ref))
            wts.append((p > floor_b * 10).astype(float))
        out[(fc, res)] = (np.stack(rows), np.stack(wts))
    return fb, out


def main():
    args = [a for a in sys.argv[1:] if a != '--leak']
    leak = '--leak' in sys.argv
    d = args[0]
    name = args[1] if len(args) > 1 else 'sweep.wav'
    rate, spf, f, psd, segs = load_segments(d, name)
    print(f'{spf:.3f} samples/frame (nominal {rate * FRAME_CYCLES / CLOCK:.3f})')
    fb, tf = transfer(f, psd, hi=min(20000, rate * 0.45))
    lines, store = [], {}
    for (fc, res), (hdb, wts) in sorted(tf.items()):
        store[f'{fc}_{res}'] = hdb
        pr, g, rms = fit(fb, hdb, wts, leak=leak)
        f0, q, fa = pr[:3]
        h = f' {pr[3]:.4f}' if leak else ''
        lines.append(f'{fc} {res} {f0:.1f} {q:.3f} {fa:.1f} {g[0]:.2f} {g[1]:.2f} {g[2]:.2f} {rms:.2f}{h}')
        print(lines[-1], flush=True)
    stem = name.rsplit('.wav', 1)[0] + ('.leak' if leak else '')
    head = '# fc res f0 Q fa gL gB gH rms' + (' h' if leak else '')
    open(f'{d}/{stem}.fit.txt', 'w').write(head + '\n' + '\n'.join(lines) + '\n')
    np.savez(f'{d}/{stem}.h.npz', f=fb, **store)


if __name__ == '__main__':
    main()
