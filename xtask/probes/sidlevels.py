#!/usr/bin/env python3
"""SID DC / level probe generator and analysis (M6c S2, own code).

usage: sidlevels.py gen <spec> <out.asm> [--base d420]   write the probe + <out>.segs.txt
       sidlevels.py fit <dir> [wav]             lock-in levels per segment
       sidlevels.py psd <dir> [wav]             static segments: octave bands vs ref

Each segment sets up the SID (register writes), waits 2 frames, then toggles one
register between two values every 500 cycles (a 985.248 Hz square wave, 250
periods, cycle-exact loop, screen off, interrupts off). The lock-in amplitude at the
toggle frequency, projected onto the phase of the reference segment `unit` (voice 1
pulse+test ($FFF) vs saw+test ($000) at sustain 15, volume 15), is the step
level(a) − level(b) in units of that full-scale voice step. The square wave sits far
above the AC coupling of every audio path, so DC offsets show up as steps.

Recorded with `cargo xtask u64-filter play 6581 <label> <prg> <seconds>`. Segment
grid: start marker (1 kHz sawtooth, 25 frames + 10 silent), then per segment: frame
edge, setup (less than a frame), frame edge, 250000 toggle cycles – 14 frames per
segment; 10 frames, end marker."""
import sys

PERIODS = 250
SEG_FRAMES = 14


def v(n, reg):
    """Register of voice n (1-3)."""
    return (n - 1) * 7 + reg


def voice(n, ctrl, sustain=15, attack=0):
    """Voice n gated with waveform bits `ctrl` (gate added), re-gated so the envelope
    climbs to $FF and decays to `sustain`."""
    return [(v(n, 5), attack), (v(n, 6), sustain << 4), (v(n, 4), ctrl & 0xFE),
            (v(n, 4), ctrl | 1)]


HI = 0x48   # pulse + test: output $FFF
LO = 0x28   # sawtooth + test: output $000
SILENT = [(v(n, 4), 0x08) for n in (1, 2, 3)] + [(v(n, 6), 0) for n in (1, 2, 3)]


def base():
    """All voices off (released, test held), filter off, volume 15."""
    return SILENT + [(0x15, 0), (0x16, 0), (0x17, 0), (0x18, 0x0F)]


def spec_dc():
    segs = []

    def seg(name, setup, toggle):
        segs.append((name, base() + setup, toggle))

    def unit(tag):
        seg(f'unit{tag}', voice(1, HI), (v(1, 4), HI | 1, LO | 1))

    unit('')
    # volume DAC: vol 15 vs vol x with the DC of silent voices, voice 1 at $FFF / $000
    for src, setup in (('silent', []), ('hi', voice(1, HI)), ('lo', voice(1, LO))):
        for x in range(15):
            seg(f'vol_{src}_{x}', setup, (0x18, 0x0F, x))
    # envelope DAC: the voice step at each sustain level, and its DC (vol 15 vs 0)
    for s in range(15, -1, -1):
        seg(f'env_step_{s}', voice(1, HI, s), (v(1, 4), HI | 1, LO | 1))
        seg(f'env_hi_{s}', voice(1, HI, s), (0x18, 0x0F, 0))
        seg(f'env_lo_{s}', voice(1, LO, s), (0x18, 0x0F, 0))
    # voices 2 and 3: step and zero level
    for n in (2, 3):
        seg(f'v{n}_step', voice(n, HI), (v(n, 4), HI | 1, LO | 1))
        seg(f'v{n}_lo', voice(n, LO), (0x18, 0x0F, 0))
    # voice 3 off: unrouted (muted) and routed (not muted)
    for src, w in (('hi', HI), ('lo', LO)):
        seg(f'3off_{src}', voice(3, w), (0x18, 0x0F, 0x8F))
        seg(f'3off_routed_{src}', voice(3, w) + [(0x16, 0xFF), (0x17, 0x04)],
            (0x18, 0x1F, 0x9F))
    # filter: DC through each mode setting, routing none / voice 1 at $FFF / $000
    for fc in (0, 1024, 2047):
        for mode in (0, 1, 2, 4, 3, 5, 6, 7):
            for src in ('none', 'hi', 'lo'):
                setup = [(0x15, fc & 7), (0x16, fc >> 3)]
                if src != 'none':
                    setup += voice(1, HI if src == 'hi' else LO) + [(0x17, 0x01)]
                seg(f'filt_{fc}_{mode}_{src}', setup, (0x18, mode << 4 | 15, mode << 4))
    # resonance at the knee, LP with voice 1 at $FFF / $000
    for res in (8, 15):
        for src, w in (('hi', HI), ('lo', LO)):
            seg(f'filtres_{res}_{src}', voice(1, w) + [(0x16, 0x80), (0x17, res << 4 | 1)],
                (0x18, 0x1F, 0x10))
    # routing toggle: voice 1 at $FFF direct vs through LP (DC gain of the LP path)
    for fc in (1024, 2047):
        seg(f'route_lp_{fc}', voice(1, HI) + [(0x15, fc & 7), (0x16, fc >> 3), (0x18, 0x1F)],
            (0x17, 0x00, 0x01))
    unit('_end')
    return segs


def freeze3(x):
    """Voice 3 sawtooth stopped at output x (multiple of 4): test resets the
    accumulator, F = x/4 runs for 16384 cycles (`dl16k`), then freq 0. OSC3 is kept in
    $C000 + segment for a check."""
    f = x // 4
    return [(v(3, 0), 0), (v(3, 1), 0), (v(3, 4), 0x29), (v(3, 0), f & 255),
            (v(3, 1), f >> 8),
            '        lda #$21', '        sta $d412', '        jsr dl16k', '        lda #0',
            '        sta $d40f', '        sta $d40e']


def spec_dac():
    segs = []

    def seg(name, setup, toggle):
        segs.append((name, base() + setup, toggle))

    def unit(tag):
        seg(f'unit{tag}', voice(1, HI), (v(1, 4), HI | 1, LO | 1))

    unit('')
    # waveform DAC: voice 3 sawtooth frozen at x vs pulse (PW $FFF: output 0)
    xs = sorted(set(list(range(0, 4096, 64)) + [4092, 2044, 2052, 1020, 1028, 508, 516,
                                                  252, 260, 124, 132, 60, 68, 28, 36]))
    for x in xs:
        seg(f'wave_{x}', [(v(3, 2), 0xFF), (v(3, 3), 0x0F)] + voice(3, 0x28) + freeze3(x) +
            [f'        lda $d41b', f'        sta $c000+{len(segs)}'],
            (v(3, 4), 0x21, 0x41))
    # volume DAC at several DC levels (vol 15 vs x)
    hi = voice(1, HI)
    sources = (
        ('lphi', hi + [(0x16, 0xFF), (0x17, 0x01)], 0x10),
        ('m7lo', voice(1, LO) + [(0x16, 0xFF), (0x17, 0x01)], 0x70),
        ('silent', [], 0),
        ('hi1', hi, 0),
        ('hi2', hi + voice(2, HI), 0),
        ('hi3', hi + voice(2, HI) + voice(3, HI), 0),
    )
    for src, setup, m in sources:
        for x in range(15):
            seg(f'vol_{src}_{x}', setup, (0x18, m | 15, m | x))
    # signal gain per volume: the unit step at volume x, low and high mixer DC
    for tag, extra in (('lo', []), ('hi', voice(2, HI) + voice(3, HI))):
        for x in range(1, 16):
            seg(f'gain_{tag}_{x}', voice(1, HI) + extra + [(0x18, x)],
                (v(1, 4), HI | 1, LO | 1))
    unit('_end')
    return segs


def spec_bleed():
    """Static noise segments (the toggle writes the same value twice): what leaks
    through closed paths, relative to `ref` (voice 1 noise direct, volume 15)."""
    segs = []
    noise = [(v(1, 0), 0xFF), (v(1, 1), 0xFF)] + voice(1, 0x80, 15)
    noise3 = [(v(3, 0), 0xFF), (v(3, 1), 0xFF)] + voice(3, 0x80, 15)

    def seg(name, setup, vol=0x0F):
        segs.append((name, base() + setup + [(0x18, vol)], (0x18, vol, vol)))

    seg('unit', voice(1, HI))   # level reference only (static: no toggle)
    seg('ref', noise)
    seg('silence', [])
    seg('vol0', noise, 0x00)
    seg('routed_mode0', noise + [(0x16, 0xFF), (0x17, 0x01)])
    seg('routed_mode0_fc0', noise + [(0x17, 0x01)])
    seg('lp_fc0', noise + [(0x17, 0x01)], 0x1F)
    seg('hp_fc2047', noise + [(0x16, 0xFF), (0x17, 0x01)], 0x4F)
    seg('bp_fc0', noise + [(0x17, 0x01)], 0x2F)
    seg('3off', noise3, 0x8F)
    seg('3off_vol0', noise3, 0x80)
    seg('ref3', noise3)
    seg('unrouted_lp_fc0', noise, 0x1F)
    seg('unrouted_mode7', noise + [(0x16, 0x80)], 0x7F)
    seg('ref_end', noise)
    return segs


def spec_digi():
    """$D418 digis with silent voices routed into the filter (M6c S2d, Turbo Outrun:
    voices 1/2 test held, voice 3 noise released, all routed, FC 1408, LP+BP, RES 0).
    Volume toggles (vol 15 vs x) measure the DC at the mixer per routing/mode/FC;
    routing toggles measure the DC each routed silent voice adds through a mode."""
    segs = []

    def seg(name, setup, toggle):
        segs.append((name, base() + setup, toggle))

    def unit(tag):
        seg(f'unit{tag}', voice(1, HI), (v(1, 4), HI | 1, LO | 1))

    def fc(f, res=0, route=0):
        return [(0x15, f & 7), (0x16, f >> 3), (0x17, res << 4 | route)]

    unit('')
    seg('idle', [], (0x18, 0x0F, 0x00))
    # volume 15 vs 0 per FC × mode × routed silent voices (test held, envelope 0)
    for f in (0, 512, 1024, 1408, 2047):
        for m in (0, 1, 2, 3, 4):
            for r in (0, 1, 3, 7):
                seg(f'vol_{f}_{m}_{r}', fc(f, 0, r), (0x18, m << 4 | 15, m << 4))
    # routing toggles at vol 15: none vs 1/2/3 routed voices
    for f in (1024, 1408, 2047):
        for m in (1, 2, 3):
            for r in (1, 3, 7, 2, 4):
                seg(f'route_{f}_{m}_{r}', fc(f, 0, 0) + [(0x18, m << 4 | 15)], (0x17, 0, r))
    # voice state of the routed voices: waveform 0 without test, noise released
    for name, st in (('w0', [(v(n, 4), 0x00) for n in (1, 2, 3)]),
                     ('noise3', [(v(3, 4), 0x80)])):
        for m in (1, 3):
            seg(f'state_{name}_{m}', fc(1408, 0, 7), (0x18, m << 4 | 15, m << 4))
    # resonance
    for res in (8, 15):
        for m in (1, 3):
            seg(f'res_{res}_{m}', fc(1408, res, 7), (0x18, m << 4 | 15, m << 4))
    # volume steps in the Turbo Outrun state (vol 15 vs x)
    to = fc(1408, 0, 7) + [(v(1, 0), 0x18), (v(1, 1), 0x02), (v(2, 0), 0x18), (v(2, 1), 0x02),
                           (v(3, 0), 0xE6), (v(3, 1), 0xD4), (v(3, 4), 0x80)]
    for m in (3, 1, 0):
        for x in range(15):
            seg(f'to_{m}_{x}', to, (0x18, m << 4 | 15, m << 4 | x))
    unit('_end')
    return segs


SPECS = {'dc': spec_dc, 'dac': spec_dac, 'bleed': spec_bleed, 'digi': spec_digi}


def delay(n):
    """Code that burns exactly n cycles (n >= 2), no page-crossing branches inside a
    64-byte aligned block."""
    out = []
    if n >= 12:
        k = (n - 2 - 1) // 5          # ldy #k + k-1 taken + 1 untaken = 5k + 1
        while (n - (5 * k + 1)) in (1,) or n - (5 * k + 1) < 0:
            k -= 1
        out += [f'        ldy #{k}', '-       dey', '        bne -']
        n -= 5 * k + 1
    while n > 0:
        if n == 3 or n == 5:
            out.append('        bit $02')
            n -= 3
        else:
            out.append('        nop')
            n -= 2
    assert n == 0
    return out


def gen(spec, path, base=0xD400):
    segs = SPECS[spec]()
    lines = HEAD.splitlines()
    for i, (name, setup, (reg, a, b)) in enumerate(segs):
        # frame edge, setup (< 1 frame), next frame edge, toggle: 14 frames per segment
        lines += [f'; segment {i}: {name}', '        lda #1', '        jsr frames']
        for item in setup:
            if isinstance(item, str):
                lines.append(item)
            else:
                r, val = item
                lines += [f'        lda #${val:02x}', f'        sta $d4{r:02x}']
        lines += ['        lda #1', '        jsr frames', '        jmp +', '        !align 63, 0',
                  f'+       ldx #{PERIODS}', f't{i}:     lda #${a:02x}', f'        sta $d4{reg:02x}']
        # write A → write B: delay + lda (2) + sta (4) = 500
        lines += delay(494)
        lines += [f'        lda #${b:02x}', f'        sta $d4{reg:02x}']
        # write B → next write A: delay + dex (2) + bne (3) + lda (2) + sta (4) = 500
        lines += delay(489)
        lines += ['        dex', f'        bne t{i}']
    lines += TAIL.splitlines()
    text = '\n'.join(lines) + '\n'
    if base != 0xD400:
        # second SID socket (`--base d420`, M6d 8580): move every SID register access
        import re
        text = re.sub(r'\$d4([0-9a-f]{2})\b', lambda m: f'${base + int(m.group(1), 16):04x}', text)
    open(path, 'w').write(text)
    with open(path.rsplit('.asm', 1)[0] + '.segs.txt', 'w') as f:
        f.write(f'# seg_frames {SEG_FRAMES} periods {PERIODS}\n')
        for i, (name, _, (reg, a, b)) in enumerate(segs):
            f.write(f'{i} {name} {reg:02x} {a:02x} {b:02x}\n')
    frames = 1250 + 35 + 2 + SEG_FRAMES * len(segs) + 10 + 35
    print(f'{len(segs)} segments, {frames * 19656 / 985248 + 1:.0f} s')


HEAD = r'''; SID level probe (generated by xtask/probes/sidlevels.py, own code).
cnt = $fd
* = $0801
!byte $0b,$08,$0a,$00,$9e,$32,$30,$36,$31,$00,$00,$00
* = $080d
        sei
        lda #$7f
        sta $dc0d
        sta $dd0d
        lda $dc0d
        lda $dd0d
        lda #0
        sta $d011
        sta $d015
        ldx #$18
clr:    sta $d400,x
        dex
        bpl clr
        lda #$0f
        sta $d418
        ldx #5             ; settle 5 × 250 frames: the U64 stream starts up to ~18 s late, and a
-       lda #250           ; retried run_prg restarts the probe
        jsr frames
        dex
        bne -
        jsr marker'''

TAIL = r'''        ldx #$18
        lda #0
clr2:   sta $d400,x
        dex
        bpl clr2
        lda #$0f
        sta $d418
        lda #10
        jsr frames
        jsr marker
        lda #$a5
        sta $02
        jmp *

; 1 kHz sawtooth on voice 2, filter off, 25 frames, then 10 frames of silence.
marker: lda #0
        sta $d40c
        lda #$84
        sta $d407
        lda #$42
        sta $d408
        lda #$f0
        sta $d40d
        lda #$21
        sta $d40b
        lda #25
        jsr frames
        lda #$20
        sta $d40b
        lda #10
        jmp frames

; 16366 cycles: with jsr/rts, lda #0 and sta it is 16384 cycles from the write before
; the jsr to the write after it.
        !align 255, 0
dl16k:  ldx #12
dlo:    ldy #0
-       dey
        bne -
        dex
        bne dlo
        ldy #186
-       dey
        bne -
        nop
        rts

; wait A frames (raster line 256 edge)
frames: sta cnt
fw1:    bit $d011
        bpl fw1
fw2:    bit $d011
        bmi fw2
        dec cnt
        bne fw1
        rts'''


def fit(d, name):
    import numpy as np
    sys.path.insert(0, __file__.rsplit('/', 1)[0])
    from filterfit import load, markers
    x, rate = load(f'{d}/{name}')
    segs = []
    for line in open(f'{d}/probe.segs.txt'):
        if not line.startswith('#'):
            t = line.split()
            segs.append((int(t[0]), t[1]))
    m0, m1 = markers(x, rate)
    spf = (m1 - m0) / (35 + SEG_FRAMES * len(segs) + 10)
    per = 1000 * spf / 19656          # samples per toggle period
    amps = {}
    for i, nm in segs:
        t0 = m0 + (37 + SEG_FRAMES * i) * spf
        a, b = int(t0 + 0.3 * spf), int(t0 + 12.5 * spf)
        n = np.arange(a, b)
        seg = x[a:b] - x[a:b].mean()
        ref = np.exp(-2j * np.pi * (n - t0) / per)
        amps[nm] = 2 * (seg * ref).sum() / len(n)
    # Marker positions are only good to a few samples; a small spf error turns into a
    # phase drift over the segments. Unit and unit_end are the same positive step:
    # remove the linear phase drift between them.
    idx = {nm: i for i, nm in segs}
    drift = np.angle(amps['unit_end'] / amps['unit']) / idx['unit_end']
    amps = {nm: z * np.exp(-1j * drift * idx[nm]) for nm, z in amps.items()}
    u = amps['unit']
    out = {nm: (z * np.conj(u)).real / abs(u) ** 2 for nm, z in amps.items()}
    quad = {nm: (z * np.conj(u)).imag / abs(u) ** 2 for nm, z in amps.items()}
    stem = name.rsplit('.wav', 1)[0]
    with open(f'{d}/{stem}.levels.txt', 'w') as f:
        f.write(f'# {spf:.3f} samples/frame, unit |A| = {abs(u):.6f}\n# name level quad\n')
        for i, nm in segs:
            f.write(f'{nm} {out[nm]:.5f} {quad[nm]:.5f}\n')
    print(f'{spf:.3f} samples/frame; drift {np.degrees(drift) * len(segs):.1f}°; '
          f'unit_end/unit = {out["unit_end"]:.4f}; '
          f'max |quad|  = {max(abs(q) for q in quad.values()):.4f} → {d}/{stem}.levels.txt')


def psd(d, name):
    """Static segments: band levels (dB) relative to `ref` (bleed spec)."""
    import numpy as np
    sys.path.insert(0, __file__.rsplit('/', 1)[0])
    from filterfit import load, markers, welch, bands
    x, rate = load(f'{d}/{name}')
    segs = [(int(l.split()[0]), l.split()[1]) for l in open(f'{d}/probe.segs.txt')
            if not l.startswith('#')]
    m0, m1 = markers(x, rate)
    spf = (m1 - m0) / (35 + SEG_FRAMES * len(segs) + 10)
    nfft = 4096 * max(1, round(rate / 47983))
    f = np.fft.rfftfreq(nfft, 1 / rate)
    out = {}
    for i, nm in segs:
        t0 = m0 + (37 + SEG_FRAMES * i) * spf
        out[nm] = welch(x[int(t0 + 0.3 * spf):int(t0 + 12.5 * spf)], nfft)
    fb, ref = bands(f, out['ref'], per_oct=1, lo=40)
    print('band Hz   ' + ' '.join(f'{c:7.0f}' for c in fb))
    for i, nm in segs:
        _, p = bands(f, out[nm], per_oct=1, lo=40)
        print(f'{nm:16s} ' + ' '.join(f'{10 * np.log10(a / b + 1e-12):7.1f}' for a, b in zip(p, ref)))


if __name__ == '__main__':
    if sys.argv[1] == 'gen':
        b = 0xD400
        if '--base' in sys.argv:
            b = int(sys.argv[sys.argv.index('--base') + 1], 16)
        gen(sys.argv[2], sys.argv[3], b)
    elif sys.argv[1] == 'psd':
        psd(sys.argv[2], sys.argv[3] if len(sys.argv) > 3 else 'sweep.wav')
    elif sys.argv[1] == 'fit':
        fit(sys.argv[2], sys.argv[3] if len(sys.argv) > 3 else 'sweep.wav')
    else:
        raise SystemExit(__doc__)
