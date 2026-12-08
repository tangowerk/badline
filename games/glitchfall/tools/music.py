#!/usr/bin/env python3
"""GLITCHFALL music and sound effects → gen/music.asm.

Original tunes for this game (tangowerk, MIT). Notation: a voice is a list of
bars; a bar is a string of events separated by spaces:
  A4:4      note A4 for 4 sixteenths (C4 = middle C)
  -:2       rest (gate off)
  =:2       tie (hold the note, no new attack)
  @lead     switch instrument
Durations are sixteenths; TEMPO frames per sixteenth.

Byte code of a pattern (read by src/sound.asm):
  $00-$5e  note (C0 = 0)          plays for the current duration
  $60      rest                   $61 tie
  $80-$bf  duration = (b & $3f) + 1 frames
  $c0-$df  instrument b & $1f
  $ff      end of pattern
Order list per voice: pattern numbers, $fe n = jump to entry n, $ff = stop.

Instrument (8 bytes): AD, SR, wave table start, pulse width hi (start),
pulse speed (signed, added to the 12-bit width each frame, bounces between
$200 and $e00), vibrato depth (0 = none), vibrato delay (frames),
release (the gate drops this many frames before the note ends).
Wave table rows (ctrl, note): ctrl = waveform bits without gate (the player
adds the gate); note $00-$7f relative (signed 7 bit) to the played note,
$80 + n absolute note n. Row ctrl $ff jumps to row `note`.
"""
import os

HERE = os.path.dirname(os.path.abspath(__file__))
OUT = os.path.join(HERE, "..", "gen", "music.asm")
PAL = 985248
NAMES = {"C": 0, "C#": 1, "D": 2, "D#": 3, "E": 4, "F": 5, "F#": 6, "G": 7, "G#": 8, "A": 9, "A#": 10, "B": 11}
TRI, SAW, PUL, NOI = 0x10, 0x20, 0x40, 0x80


def note(s):
    if s[1] == "#":
        return NAMES[s[:2]] + 12 * int(s[2:])
    return NAMES[s[0]] + 12 * int(s[1:])


def freq_table():
    out = []
    for n in range(95):
        f = 440.0 * 2 ** ((n - 57) / 12)
        out.append(min(0xFFFF, round(f * 16777216 / PAL)))
    return out


def rel(n):
    return n & 0x7F


def ab(name):
    return 0x80 | note(name)


# ------------------------------------------------------------- instruments
# wave tables: name → rows (ctrl, note)
WAVES = {}
INSTR = {}


def wave(name, rows, loop=None):
    WAVES[name] = (rows, loop)


def instr(name, ad, sr, wv, pw=8, pws=0, vib=0, vdel=0, rel_=2):
    INSTR[name] = (ad, sr, wv, pw, pws, vib, vdel, rel_)


wave("bass", [(NOI, ab("C6")), (PUL, rel(0))], loop=1)
wave("lead", [(PUL, rel(0))], loop=0)
wave("arpm", [(PUL, rel(0)), (PUL, rel(3)), (PUL, rel(7)), (PUL, rel(12))], loop=0)
wave("arpM", [(PUL, rel(0)), (PUL, rel(4)), (PUL, rel(7)), (PUL, rel(12))], loop=0)
wave("kick", [(PUL, ab("C4")), (PUL, ab("E3")), (TRI, ab("A2")), (TRI, ab("E2")), (TRI, ab("C2")), (TRI, ab("A1"))], loop=5)
wave("snare", [(NOI, ab("A6")), (PUL, ab("D4")), (NOI, ab("G6")), (NOI, ab("F6")), (NOI, ab("D6"))], loop=4)
wave("hat", [(NOI, ab("A#7")), (NOI, ab("A7"))], loop=1)
wave("pad", [(SAW, rel(0)), (SAW, rel(0)), (SAW, rel(12)), (SAW, rel(0))], loop=0)
# sound effects
wave("shot", [(PUL, ab(n)) for n in ("C7", "G6", "D6", "A5", "F5", "C5", "A4", "F4")], loop=7)
wave("eshot", [(TRI, ab(n)) for n in ("C6", "A5", "F5", "D5")], loop=3)
wave("hit", [(NOI, ab("C7")), (PUL, ab("C5")), (NOI, ab("G6")), (NOI, ab("E6"))], loop=3)
wave("boom", [(NOI, ab(n)) for n in ("C6", "A5", "F5", "D5", "C5", "A4", "G4", "E4", "C4", "A3")], loop=9)
wave("die", [(NOI, ab("G5")), (SAW, ab("C5"))] + [(NOI, ab(n)) for n in ("F5", "D5", "B4", "G4", "E4", "C4", "A3", "F3", "D3", "C3")], loop=11)
wave("dive", [(TRI, ab(n)) for n in ("C7", "B6", "A#6", "A6", "G#6", "G6", "F#6", "F6", "E6", "D#6", "D6", "C#6", "C6", "B5", "A#5", "A5", "G#5", "G5", "F#5", "F5", "E5", "D#5", "D5")], loop=22)
wave("chip", [(PUL, rel(0)), (PUL, rel(4)), (PUL, rel(7)), (PUL, rel(12)), (PUL, rel(16)), (PUL, rel(19)), (PUL, rel(24))], loop=6)
wave("zap", [(NOI, ab("A#7")), (PUL, ab("C7")), (NOI, ab("G7")), (SAW, ab("C6")), (NOI, ab("F7")), (PUL, ab("C5"))], loop=5)
wave("blip", [(PUL, rel(0)), (PUL, rel(12))], loop=0)

instr("bass", 0x08, 0x00, "bass", pw=4, pws=0x10, rel_=1)
instr("bassg", 0x0A, 0x40, "bass", pw=6, pws=0x08, rel_=1)  # in-game bass, softer tail
instr("lead", 0x0A, 0xA9, "lead", pw=5, pws=0x18, vib=3, vdel=14, rel_=2)
instr("leads", 0x08, 0x88, "lead", pw=8, pws=0x10, vib=2, vdel=10, rel_=1)
instr("arpm", 0x05, 0x50, "arpm", pw=3, pws=0x30, rel_=1)
instr("arpM", 0x05, 0x50, "arpM", pw=3, pws=0x30, rel_=1)
instr("kick", 0x08, 0x00, "kick", pw=8, rel_=0)
instr("snare", 0x08, 0x00, "snare", pw=8, rel_=0)
instr("hat", 0x03, 0x00, "hat", rel_=0)
instr("pad", 0x8A, 0xA8, "pad", rel_=4)
instr("shot", 0x06, 0x00, "shot", pw=8, rel_=0)
instr("eshot", 0x04, 0x00, "eshot", rel_=0)
instr("hit", 0x07, 0x00, "hit", pw=8, rel_=0)
instr("boom", 0x0A, 0x00, "boom", rel_=0)
instr("die", 0x0C, 0x00, "die", rel_=0)
instr("dive", 0x0A, 0x00, "dive", rel_=0)
instr("chip", 0x06, 0x00, "chip", pw=4, pws=0x40, rel_=0)
instr("zap", 0x05, 0x00, "zap", pw=8, rel_=0)
instr("blip", 0x06, 0x60, "blip", pw=6, pws=0x20, rel_=1)

TEMPO = 6

# ----------------------------------------------------------------- title tune
CHORDS = ["A", "F", "C", "G", "A", "F", "G", "E"]
MINOR = {"A": True, "F": False, "C": False, "G": False, "E": False, "D": True}


def bass_bar(root, ins="@bass"):
    lo = f"{root}2" if root in ("A", "G", "F", "E") else f"{root}3"
    hi = lo[:-1] + str(int(lo[-1]) + 1)
    if root in ("A", "G", "F", "E"):
        pass
    return f"{ins} {lo}:2 {hi}:2 {lo}:2 {hi}:2 {lo}:2 {hi}:1 {lo}:1 {hi}:2 {lo}:2"


def drum_arp_bar(root, fill=False):
    ins = "@arpm" if MINOR.get(root) else "@arpM"
    r = f"{root}4"
    beats = []
    for b in range(4):
        d = "@kick C4:1" if b % 2 == 0 else "@snare C4:1"
        if fill and b == 3:
            beats.append("@snare C4:1 @snare C4:1 @snare C4:2")
        else:
            beats.append(f"{d} {ins} {r}:3")
    return " ".join(beats)


LEAD_A = [
    "E5:4 A5:4 G5:2 E5:2 C5:4",
    "D5:2 C5:2 A4:4 C5:4 F5:4",
    "E5:6 G5:2 E5:4 D5:4",
    "D5:4 B4:4 G4:4 B4:2 D5:2",
    "E5:4 A5:4 B5:2 C6:2 B5:4",
    "A5:6 G5:2 F5:4 E5:4",
    "D5:4 G5:4 F5:2 E5:2 D5:4",
    "E5:8 G#4:4 B4:4",
]
LEAD_B = [
    "A5:2 C6:2 E6:4 D6:2 C6:2 B5:4",
    "C6:4 A5:4 F5:4 A5:4",
    "G5:2 E5:2 G5:2 C6:2 E6:4 D6:4",
    "B5:8 G5:4 D5:4",
    "C6:4 B5:2 A5:2 E5:4 A5:4",
    "F5:4 A5:4 C6:4 F6:4",
    "D6:4 B5:4 G5:4 D6:4",
    "E6:8 D6:2 C6:2 B5:4",
]
INTRO_LEAD = ["-:16"] * 4


def title_song():
    v1 = [bass_bar(c) for c in CHORDS] * 3
    v2 = [drum_arp_bar(c, fill=(i % 8 == 7)) for i, c in enumerate(CHORDS)] * 3
    v3 = ["@pad A4:16", "=:16", "@pad G4:16", "=:16", "@pad A4:16", "=:16", "@pad G#4:16", "=:16"]
    v3 += ["@lead " + LEAD_A[0]] + LEAD_A[1:] + ["@lead " + LEAD_B[0]] + LEAD_B[1:]
    # loop from bar 8 (after the pad intro)
    return [(v1, 8), (v2, 8), (v3, 8)]


def game_song():
    """In-game groove: bass and hats only (voices 2/3 stay free for effects)."""
    prog = ["A", "A", "F", "G", "A", "A", "F", "E"]
    v1 = [bass_bar(c, "@bassg") for c in prog]
    return [(v1, 0), None, None]


def over_song():
    v1 = ["@bassg A2:4 E2:4 C2:4 A1:4", "@bassg A1:16"]
    v2 = ["@leads E5:4 C5:4 A4:4 E4:4", "@leads A4:12 -:4"]
    v3 = ["@pad A3:16", "-:16"]
    return [(v1, None), (v2, None), (v3, None)]


# sound effects: (voice preference 1 or 2, priority, events)
SFX = {
    "shot": (2, 1, "@shot C4:2"),
    "eshot": (1, 1, "@eshot C4:1"),
    "hit": (1, 2, "@hit C4:3"),
    "boom": (1, 3, "@boom C4:6"),
    "die": (2, 5, "@die C4:12"),
    "dive": (1, 1, "@dive C4:8"),
    "chip": (2, 4, "@chip C5:4"),
    "extra": (2, 4, "@blip C5:1 E5:1 G5:1 C6:1 E6:1 G6:1 C7:3"),
    "wave": (2, 3, "@blip A4:1 C5:1 E5:1 A5:2 -:1 E5:1 A5:4"),
    "bonus": (2, 3, "@blip C5:1 E5:1 G5:1 C6:1 G5:1 C6:1 E6:4"),
    "zap": (2, 2, "@zap C4:4"),
    "start": (2, 3, "@leads A4:2 C5:2 E5:2 A5:2 G5:2 E5:2 A5:6"),
}

# ------------------------------------------------------------------ encoding
INAMES = list(INSTR)


def encode(events, tempo=TEMPO):
    out, dur, last = [], None, None
    for ev in events.split():
        if ev.startswith("@"):
            out.append(0xC0 | INAMES.index(ev[1:]))
            continue
        n, d = ev.split(":")
        frames = int(d) * tempo
        while frames > 0:
            f = min(frames, 64)
            if f != dur:
                out.append(0x80 | (f - 1))
                dur = f
            if n == "-":
                out.append(0x60)
            elif n == "=" or last == "cont":
                out.append(0x61)
            else:
                out.append(note(n))
            frames -= f
            last = "cont" if frames > 0 else None
    return out


def build():
    pats, pat_index = [], {}

    def pattern(code):
        key = bytes(code)
        if key not in pat_index:
            pat_index[key] = len(pats)
            pats.append(code + [0xFF])
        return pat_index[key]

    songs = []
    for song in (title_song(), game_song(), over_song()):
        orders = []
        for v in song:
            if v is None:
                orders.append([0xFF])
                continue
            bars, loop = v
            order = [pattern(encode(b)) for b in bars]
            order += [0xFE, loop] if loop is not None else [0xFF]
            orders.append(order)
        songs.append(orders)
    sfx = []
    for name, (vpref, prio, ev) in SFX.items():
        sfx.append((name, vpref, prio, pattern(encode(ev, 3))))

    # wave table
    wrows, wstart = [], {}
    for name, (rows, loop) in WAVES.items():
        wstart[name] = len(wrows)
        wrows += rows
        wrows.append((0xFF, wstart[name] + loop))
    assert len(wrows) < 256

    L = []
    L.append("; generated by tools/music.py – do not edit\n")
    ft = freq_table()
    L.append("freq_lo !byte " + ",".join(f"${f & 255:02x}" for f in ft) + "\n")
    L.append("freq_hi !byte " + ",".join(f"${f >> 8:02x}" for f in ft) + "\n")
    L.append("wave_ctrl !byte " + ",".join(f"${c:02x}" for c, _ in wrows) + "\n")
    L.append("wave_note !byte " + ",".join(f"${n:02x}" for _, n in wrows) + "\n")
    for k, field in enumerate(("ins_ad", "ins_sr", "ins_wave", "ins_pw", "ins_pws", "ins_vib", "ins_vdel", "ins_rel")):
        vals = []
        for name in INAMES:
            v = INSTR[name][k]
            if k == 2:
                v = wstart[v]
            vals.append(v & 0xFF)
        L.append(f"{field} !byte " + ",".join(f"${v:02x}" for v in vals) + "\n")
    for i, p in enumerate(pats):
        L.append(f"pat{i} !byte " + ",".join(f"${b:02x}" for b in p) + "\n")
    L.append("pat_lo !byte " + ",".join(f"<pat{i}" for i in range(len(pats))) + "\n")
    L.append("pat_hi !byte " + ",".join(f">pat{i}" for i in range(len(pats))) + "\n")
    for s, orders in enumerate(songs):
        for v, o in enumerate(orders):
            L.append(f"song{s}_v{v} !byte " + ",".join(f"${b:02x}" for b in o) + "\n")
    L.append("song_lo !byte " + ",".join(f"<song{s}_v{v}" for s in range(len(songs)) for v in range(3)) + "\n")
    L.append("song_hi !byte " + ",".join(f">song{s}_v{v}" for s in range(len(songs)) for v in range(3)) + "\n")
    L.append("sfx_voice !byte " + ",".join(str(v) for _, v, _, _ in sfx) + "\n")
    L.append("sfx_prio !byte " + ",".join(str(p) for _, _, p, _ in sfx) + "\n")
    L.append("sfx_pat !byte " + ",".join(str(p) for _, _, _, p in sfx) + "\n")
    for i, (name, *_rest) in enumerate(sfx):
        L.append(f"SFX_{name.upper()} = {i}\n")
    L.append("SONG_TITLE = 0\nSONG_GAME = 1\nSONG_OVER = 2\n")
    size = sum(len(p) for p in pats) + 2 * len(wrows) + 8 * len(INAMES) + 190
    with open(OUT, "w") as f:
        f.writelines(L)
    print(f"music: {len(pats)} patterns, {len(wrows)} wave rows, ~{size} bytes")


if __name__ == "__main__":
    build()
