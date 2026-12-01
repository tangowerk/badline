#!/usr/bin/env python3
"""Fit the global 6581 filter profile (M6c, own code) to the per-setting fits of
filterfit.py and print it as the Rust `FilterProfile` constant.

usage: filtermodel.py <dir>/sweep.fit.txt [more fit files…]

  f0(FC)  = base + span * width * softplus((FC - knee) / width)
  Q       = q[res] * (1 - dip * exp(-((FC - dip_at) / dip_width)^2))
  loss    = median fa / f0, gains = median per mode (dB -> linear)
Without the res 0/8/15 grid the other q[] entries are interpolated linearly in res."""
import sys
import numpy as np


def load(paths):
    rows = []
    for p in paths:
        for line in open(p):
            if not line.startswith('#'):
                rows.append([float(x) for x in line.split()])
    return np.array(rows)


def softplus(x):
    return np.where(x > 30, x, np.log1p(np.exp(np.minimum(x, 30))))


BITS = range(6, 10)  # bit 10 is the reference; bits 0-5 are not identifiable (flat region / grid)


def dac(e, fc):
    """FC DAC with fitted weight errors e[k] for bits 6-9 (others ideal)."""
    fc = np.asarray(fc).astype(int)
    v = (fc & 63).astype(float) + ((fc >> 10) & 1) * 1024.0
    for k, i in enumerate(BITS):
        v = v + ((fc >> i) & 1) * (1 << i) * (1 + e[k])
    return v


def cutoff(p, fc):
    base, span, knee, width, lsat = p[:5]
    sat = np.exp(lsat)
    x = dac(p[5:], fc)
    lin = span * width * softplus((x - knee) / width)
    return base + lin / (1 + lin / sat)


def lm(fun, p, n=400):
    """Levenberg-Marquardt on residual function fun(p)."""
    p = np.array(p, float)
    r = fun(p)
    lam = 1e-3
    for _ in range(n):
        J = np.zeros((len(r), len(p)))
        for i in range(len(p)):
            dp = p.copy()
            h = 1e-6 * max(1.0, abs(p[i]))
            dp[i] += h
            J[:, i] = (fun(dp) - r) / h
        A = J.T @ J
        step = -np.linalg.solve(A + lam * np.diag(np.diag(A) + 1e-12), J.T @ r)
        r2 = fun(p + step)
        if (r2 ** 2).sum() < (r ** 2).sum():
            p, r, lam = p + step, r2, lam / 3
            if np.abs(step).max() < 1e-9 * max(1, np.abs(p).max()):
                break
        else:
            lam *= 4
            if lam > 1e10:
                break
    return p, r


def main():
    # `--chip 8580` (M6d): nearly linear cutoff – start the knee at the bottom.
    args = sys.argv[1:]
    chip = '6581'
    if '--chip' in args:
        i = args.index('--chip')
        chip = args[i + 1]
        del args[i:i + 2]
    d = load(args)
    d = d[(d[:, 8] < 2.0) & (d[:, 3] < 20) & (d[:, 2] < 39000)]  # drop failed fits
    reg = 0.0
    if chip == '8580':
        # FC 0 sits below the 30 Hz band floor; the nearly flat corrections need
        # their bump/step amplitudes held small or they cancel each other wildly.
        d = d[(d[:, 0] > 0) & (d[:, 8] < 1.5)]
        reg = 0.3
    fc, res, f0, q, fa, gl, gb, gh, rms = d.T
    # cutoff: fit in log domain (relative error), all resonance settings
    p0 = ([265, 27, 1250, 92, np.log(1e5)] if chip == '6581' else [50, 6, 0, 30, np.log(1e5)]) \
        + [0.0] * len(BITS)
    if chip == '8580':
        # FC 0: LP/BP sit at the stream noise floor on the chip (f0 of a few Hz, below
        # the 30 Hz band) – anchor the cutoff curve there so it does not stay open.
        pc, r = lm(lambda p: np.concatenate([np.log(cutoff(p, fc)) - np.log(f0),
                                             [3 * (np.log(max(cutoff(p, np.array([0]))[0], 1e-3)) - np.log(4.0))]]), p0)
        r = r[:-1]
    else:
        pc, r = lm(lambda p: np.log(cutoff(p, fc)) - np.log(f0), p0)
    print(f'cutoff: base {pc[0]:.1f} span {pc[1]:.3f} knee {pc[2]:.1f} width {pc[3]:.1f} sat {np.exp(pc[4]):.0f}, '
          f'rms {np.sqrt((r ** 2).mean()) * 100:.1f} %, max {np.abs(r).max() * 100:.1f} %')
    print('  bit weight errors: ' + ' '.join(f'b{i} {x * 100:+.1f}%' for i, x in zip(BITS, pc[5:])))
    for x in sorted(set(fc)):
        sel = fc == x
        e = (np.log(cutoff(pc, x)) - np.log(f0[sel])) * 100
        print(f'  fc {int(x):4d}: measured {f0[sel].mean():8.1f}  model {cutoff(pc, x):8.1f}  '
              f'({e.mean():+5.1f} %)')
    x = dac(pc[5:], fc)
    r = res / 15
    # resonance-dependent cutoff shift (ln f0 correction)
    def regd(rv, p, ab=True):
        if not reg:
            return rv
        c, d_, e = (p[2], p[3], p[6]) if ab else (p[0], p[1], p[4])
        return np.concatenate([rv, reg * np.array([c, d_, e])])
    pf, rr = lm(lambda p: regd(np.log(cutoff(pc, fc)) + smooth(p, x, r) - np.log(f0), p), [0.0, 0.0] + SMOOTH_START)
    rr = rr[:len(fc)]
    print(f'cutoff with RES correction: rms {np.sqrt((rr ** 2).mean()) * 100:.1f} %, max {np.abs(rr).max() * 100:.1f} %')
    # Q: per measured res a base value times a smooth FC factor
    rs = sorted(set(res))
    def qres(p):
        base = dict(zip(rs, p[:len(rs)]))
        m = np.array([base[v] for v in res]) * np.exp(smooth(p[len(rs):], x, r, fixed_ab=True))
        return regd(np.log(m) - np.log(q), p[len(rs):], ab=False)
    pq, rr = lm(qres, [1.0] * len(rs) + SMOOTH_START)
    rr = rr[:len(fc)]
    qbase = pq[:len(rs)]
    qs = np.concatenate([[0, 0], pq[len(rs):]])
    print(f'Q: ' + ' '.join(f'res {int(a)} {b:.3f}' for a, b in zip(rs, qbase)) +
          f', rms {np.sqrt((rr ** 2).mean()) * 100:.1f} %, max {np.abs(rr).max() * 100:.1f} %')
    # damping 1/Q is close to linear in RES: smooth the per-res values with a quadratic
    cq = np.polyfit(rs, 1 / qbase, 2)
    qtab = 1 / np.polyval(cq, np.arange(16))
    print('  smoothed: ' + ' '.join(f'{v:.3f}' for v in qtab))
    fits = {'f0': pf, 'q': qs}
    for name, y in (('loss', fa / f0), ('gl', gl), ('gb', gb), ('gh', gh)):
        start = [np.median(y), 0.0] + SMOOTH_START
        pp, rr = lm(lambda p: regd(smooth(p, x, r) - y, p), start)
        rr = rr[:len(fc)]
        unit = '' if name == 'loss' else ' dB'
        print(f'{name}: rms {np.sqrt((rr ** 2).mean()):.3f}{unit}, max {np.abs(rr).max():.3f}{unit}')
        fits[name] = pp
    print()
    print(f'pub const FILTER_{chip}: FilterProfile = FilterProfile {{')
    print(f'    base: {pc[0]:.2f},\n    span: {pc[1]:.4f},\n    knee: {pc[2]:.2f},\n    width: {pc[3]:.2f},\n    sat: {np.exp(pc[4]):.0f}.0,')
    print('    bits: [' + ', '.join(f'{v:.4f}' for v in pc[5:]) + '],')
    print('    q: [\n        ' + ', '.join(f'{v:.3f}' for v in qtab) + ',\n    ],')
    for name in ('f0', 'q', 'loss', 'gl', 'gb', 'gh'):
        print(f'    {name}_fc: Smooth(' + rust_arr(fits[name]) + '),')
    print('};')


def rust_arr(p):
    return '[' + ', '.join(f'{v:.5}' if abs(v) < 1e4 else f'{v:.1f}' for v in p) + ']'


SMOOTH_START = [0.0, 0.0, 1000.0, 150.0, 0.0, 1600.0, 100.0]


def smooth(p, x, r, fixed_ab=False):
    """a + b r + (c + d r) G(x; mu, sigma) + e S(x; xs, ws), G gaussian, S logistic."""
    if fixed_ab:
        p = np.concatenate([[0, 0], p])
    a, b, c, d, mu, sigma, e, xs, ws = p
    g = np.exp(-((x - mu) / sigma) ** 2)
    sg = 1 / (1 + np.exp(-np.clip((x - xs) / ws, -50, 50)))
    return a + b * r + (c + d * r) * g + e * sg


if __name__ == '__main__':
    main()
