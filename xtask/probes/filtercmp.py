#!/usr/bin/env python3
"""Compare chip and badline filter sweeps (M6c acceptance, own code).

usage: filtercmp.py <dir> [-v]

Needs sweep.wav (chip) and sweep.badline.wav from the same segment table. For every
(FC, RES, mode) the measured transfer functions are compared band by band (1/12
octave, 30 Hz - 20 kHz) where the chip's response is above the stream noise floor;
the per-setting fits (sweep.fit.txt, sweep.badline.fit.txt, made by filterfit.py) give
the cutoff and Q deviations."""
import sys
import numpy as np
from filterfit import load_segments, transfer

MODES = ('LP', 'BP', 'HP')


def fits(path):
    out = {}
    for line in open(path):
        if not line.startswith('#'):
            v = [float(x) for x in line.split()]
            out[(int(v[0]), int(v[1]))] = v[2:]
    return out


def mixed(f, chip, fo, ours, n):
    """Mixed modes (3, 5, 6, 7): band-wise comparison against the pooled reference."""
    from filterfit import bands
    keys = [k for k in chip if k[2] and k[3] not in (1, 2, 4)]
    if not keys:
        return
    fl = np.min(np.stack(list(chip.values())), 0)
    _, flb = bands(f, fl)
    _, rc = bands(f, np.mean([p for k, p in chip.items() if k[2] == 0], 0))
    _, ro = bands(fo, np.mean([p for k, p in ours.items() if k[2] == 0], 0))
    for k in sorted(keys):
        _, pc = bands(f, chip[k])
        _, po = bands(fo, ours[k])
        hc = 10 * np.log10(pc[:n] / rc[:n])
        ho = 10 * np.log10(po[:n] / ro[:n])
        sel = pc[:n] > flb[:n] * 10
        e = (ho - hc)[sel]
        name = '+'.join(m for b, m in zip((1, 2, 4), MODES) if k[3] & b)
        print(f'mixed {k[0]:5d}/{k[1]:2d} {name:9s} rms {np.sqrt((e ** 2).mean()):5.2f} max {np.abs(e).max():5.2f}'
              f'  (chip min {hc[sel].min():6.1f} dB, ours {ho[sel].min():6.1f} dB)')


def main():
    d = sys.argv[1]
    verbose = '-v' in sys.argv
    _, _, f, chip, _ = load_segments(d, 'sweep.wav')
    _, _, fo, ours, _ = load_segments(d, 'sweep.badline.wav')
    fb, tc = transfer(f, chip)
    fb2, to = transfer(fo, ours)
    n = min(len(fb), len(fb2))
    assert np.allclose(fb[:n], fb2[:n], rtol=1e-3)
    diffs, worst = [], []
    for key in sorted(tc):
        hc, wc = tc[key]
        ho, _ = to[key]
        for m in range(3):
            sel = wc[m, :n] > 0
            e = ho[m, :n][sel] - hc[m, :n][sel]
            if len(e) == 0:
                continue
            diffs.append(e)
            rms, mx = np.sqrt((e ** 2).mean()), np.abs(e).max()
            worst.append((rms, key, MODES[m], mx))
            if verbose:
                print(f'{key[0]:5d} {key[1]:2d} {MODES[m]} rms {rms:5.2f} max {mx:5.2f} mean {e.mean():+5.2f}')
    if not diffs:  # mixed-only sweep
        mixed(f, chip, fo, ours, n)
        return
    e = np.concatenate(diffs)
    print(f'bands: {len(e)}, |diff| <= 1 dB: {(np.abs(e) <= 1).mean() * 100:.1f} %, '
          f'<= 2 dB: {(np.abs(e) <= 2).mean() * 100:.1f} %, rms {np.sqrt((e ** 2).mean()):.2f} dB')
    worst.sort(reverse=True)
    print('worst settings (rms, max dB): ' + ', '.join(
        f'{k[0]}/{k[1]}/{m} {r:.1f}/{x:.1f}' for r, k, m, x in worst[:8]))
    mixed(f, chip, fo, ours, n)
    try:
        fc_chip = fits(f'{d}/sweep.fit.txt')
        fc_ours = fits(f'{d}/sweep.badline.fit.txt')
    except FileNotFoundError:
        return
    df, dq = [], []
    for k in sorted(fc_chip):
        if k in fc_ours and fc_chip[k][6] < 2 and fc_ours[k][6] < 2:
            df.append(fc_ours[k][0] / fc_chip[k][0] - 1)
            dq.append(fc_ours[k][1] / fc_chip[k][1] - 1)
    df, dq = np.array(df) * 100, np.array(dq) * 100
    print(f'cutoff: rms {np.sqrt((df ** 2).mean()):.1f} %, max {np.abs(df).max():.1f} %, '
          f'within 5 %: {(np.abs(df) <= 5).mean() * 100:.0f} %; '
          f'Q: rms {np.sqrt((dq ** 2).mean()):.1f} %, max {np.abs(dq).max():.1f} %')


main()
