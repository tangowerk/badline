#!/usr/bin/env python3
"""GLITCHFALL asset generator: charsets, sprites, tables, paths.

Everything the game shows is drawn here as ASCII art or computed, and written to
../gen/ (binary files plus small .asm files with labels). The files in gen/ are
committed, so building the game needs only acme. MIT licence, see ../LICENSE.

    python3 tools/gen.py [--preview DIR]   (preview: PNGs of sprites and paths)
"""

import math
import os
import random
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
GEN = os.path.join(HERE, "..", "gen")

# ---------------------------------------------------------------- font (hires)
# Screen-code order: @ = 0 (used as ©), A-Z = 1-26, space = 32, digits 48-57.
FONT = {
    "@": [".XXXXX..", "X.....X.", "X.XXX.X.", "X.X...X.", "X.XXX.X.", "X.....X.", ".XXXXX.."],
    "A": [".XXXXX..", "XX...XX.", "XX...XX.", "XXXXXXX.", "XX...XX.", "XX...XX.", "XX...XX."],
    "B": ["XXXXXX..", "XX...XX.", "XXXXXX..", "XX...XX.", "XX...XX.", "XX...XX.", "XXXXXX.."],
    "C": [".XXXXX..", "XX...XX.", "XX......", "XX......", "XX......", "XX...XX.", ".XXXXX.."],
    "D": ["XXXXX...", "XX..XX..", "XX...XX.", "XX...XX.", "XX...XX.", "XX..XX..", "XXXXX..."],
    "E": ["XXXXXXX.", "XX......", "XXXXX...", "XX......", "XX......", "XX......", "XXXXXXX."],
    "F": ["XXXXXXX.", "XX......", "XXXXX...", "XX......", "XX......", "XX......", "XX......"],
    "G": [".XXXXX..", "XX...XX.", "XX......", "XX.XXXX.", "XX...XX.", "XX...XX.", ".XXXXXX."],
    "H": ["XX...XX.", "XX...XX.", "XXXXXXX.", "XX...XX.", "XX...XX.", "XX...XX.", "XX...XX."],
    "I": [".XXXX...", "..XX....", "..XX....", "..XX....", "..XX....", "..XX....", ".XXXX..."],
    "J": ["....XXX.", ".....XX.", ".....XX.", ".....XX.", "XX...XX.", "XX...XX.", ".XXXXX.."],
    "K": ["XX...XX.", "XX..XX..", "XXXXX...", "XXXX....", "XX.XX...", "XX..XX..", "XX...XX."],
    "L": ["XX......", "XX......", "XX......", "XX......", "XX......", "XX......", "XXXXXXX."],
    "M": ["XX...XX.", "XXX.XXX.", "XXXXXXX.", "XX.X.XX.", "XX...XX.", "XX...XX.", "XX...XX."],
    "N": ["XX...XX.", "XXX..XX.", "XXXX.XX.", "XX.XXXX.", "XX..XXX.", "XX...XX.", "XX...XX."],
    "O": [".XXXXX..", "XX...XX.", "XX...XX.", "XX...XX.", "XX...XX.", "XX...XX.", ".XXXXX.."],
    "P": ["XXXXXX..", "XX...XX.", "XX...XX.", "XXXXXX..", "XX......", "XX......", "XX......"],
    "Q": [".XXXXX..", "XX...XX.", "XX...XX.", "XX...XX.", "XX.X.XX.", "XX..XX..", ".XXX.XX."],
    "R": ["XXXXXX..", "XX...XX.", "XX...XX.", "XXXXXX..", "XX.XX...", "XX..XX..", "XX...XX."],
    "S": [".XXXXX..", "XX...XX.", "XX......", ".XXXXX..", ".....XX.", "XX...XX.", ".XXXXX.."],
    "T": ["XXXXXX..", "..XX....", "..XX....", "..XX....", "..XX....", "..XX....", "..XX...."],
    "U": ["XX...XX.", "XX...XX.", "XX...XX.", "XX...XX.", "XX...XX.", "XX...XX.", ".XXXXX.."],
    "V": ["XX...XX.", "XX...XX.", "XX...XX.", "XX...XX.", ".XX.XX..", "..XXX...", "...X...."],
    "W": ["XX...XX.", "XX...XX.", "XX...XX.", "XX.X.XX.", "XXXXXXX.", "XXX.XXX.", "XX...XX."],
    "X": ["XX...XX.", ".XX.XX..", "..XXX...", "..XXX...", ".XX.XX..", "XX...XX.", "XX...XX."],
    "Y": ["XX..XX..", "XX..XX..", ".XXXX...", "..XX....", "..XX....", "..XX....", "..XX...."],
    "Z": ["XXXXXXX.", "....XX..", "...XX...", "..XX....", ".XX.....", "XX......", "XXXXXXX."],
    "0": [".XXXXX..", "XX..XXX.", "XX.X.XX.", "XX.X.XX.", "XXX..XX.", "XX...XX.", ".XXXXX.."],
    "1": ["..XX....", ".XXX....", "..XX....", "..XX....", "..XX....", "..XX....", ".XXXX..."],
    "2": [".XXXXX..", "XX...XX.", ".....XX.", "..XXXX..", ".XX.....", "XX......", "XXXXXXX."],
    "3": [".XXXXX..", "XX...XX.", ".....XX.", "...XXX..", ".....XX.", "XX...XX.", ".XXXXX.."],
    "4": ["...XXX..", "..XXXX..", ".XX.XX..", "XX..XX..", "XXXXXXX.", "....XX..", "....XX.."],
    "5": ["XXXXXXX.", "XX......", "XXXXXX..", ".....XX.", ".....XX.", "XX...XX.", ".XXXXX.."],
    "6": [".XXXXX..", "XX......", "XXXXXX..", "XX...XX.", "XX...XX.", "XX...XX.", ".XXXXX.."],
    "7": ["XXXXXXX.", ".....XX.", "....XX..", "...XX...", "..XX....", "..XX....", "..XX...."],
    "8": [".XXXXX..", "XX...XX.", "XX...XX.", ".XXXXX..", "XX...XX.", "XX...XX.", ".XXXXX.."],
    "9": [".XXXXX..", "XX...XX.", "XX...XX.", ".XXXXXX.", ".....XX.", "....XX..", ".XXXX..."],
    "!": ["..XX....", "..XX....", "..XX....", "..XX....", "..XX....", "........", "..XX...."],
    ".": ["........", "........", "........", "........", "........", "..XX....", "..XX...."],
    ",": ["........", "........", "........", "........", "........", "..XX....", "..XX....", ".XX....."],
    ":": ["........", "..XX....", "..XX....", "........", "..XX....", "..XX....", "........"],
    "-": ["........", "........", "........", ".XXXXX..", "........", "........", "........"],
    "(": ["...XX...", "..XX....", ".XX.....", ".XX.....", ".XX.....", "..XX....", "...XX..."],
    ")": [".XX.....", "..XX....", "...XX...", "...XX...", "...XX...", "..XX....", ".XX....."],
    "'": ["..XX....", "..XX....", ".XX.....", "........", "........", "........", "........"],
    "/": ["......XX", ".....XX.", "....XX..", "...XX...", "..XX....", ".XX.....", "XX......"],
    "?": [".XXXXX..", "XX...XX.", ".....XX.", "...XXX..", "..XX....", "........", "..XX...."],
    "=": ["........", "........", "XXXXXXX.", "........", "XXXXXXX.", "........", "........"],
    ">": [".XX.....", "..XX....", "...XX...", "....XX..", "...XX...", "..XX....", ".XX....."],
    "+": ["........", "..XX....", "..XX....", "XXXXXX..", "..XX....", "..XX....", "........"],
}


def scr_code(ch):
    if ch == "@":
        return 0
    if "A" <= ch <= "Z":
        return ord(ch) - 64
    return ord(ch)  # space, digits and punctuation keep their ASCII code


def hires(rows):
    rows = (rows + ["........"] * 8)[:8]
    return bytes(int(r.replace(".", "0").replace("X", "1"), 2) for r in rows)


# ------------------------------------------------- multicolour art helpers
# Art symbols: '.' background, 'g' grey shade, 'w' white, 'm' main colour.
CHAR_BITS = {".": 0, "g": 1, "w": 2, "m": 3}  # $D021, $D022, $D023, colour RAM
SPR_BITS = {".": 0, "g": 1, "m": 2, "w": 3}  # -, $D025, sprite colour, $D026


def mc_row(row, bits):
    v = 0
    for ch in row:
        v = (v << 2) | bits[ch]
    return v


def pad(art, w, h):
    art = [r.ljust(w, ".")[:w] for r in art]
    return (art + ["." * w] * h)[:h]


# ----------------------------------------------------------------- enemies
# 8 multicolour pixels (16 px) wide, 16 rows; they face up (head on top).
MITE = [
    [
        "........",
        "........",
        ".w....w.",
        "..w..w..",
        "..mmmm..",
        ".mwmmwm.",
        ".mmmmmm.",
        "gmmmmmmg",
        "g.mggm.g",
        "g.mmmm.g",
        "..mggm..",
        ".gmmmmg.",
        "g.mggm.g",
        "g..mm..g",
        "...gg...",
        "........",
    ],
    [
        "........",
        "........",
        "w......w",
        ".w....w.",
        "..mmmm..",
        ".mwmmwm.",
        "gmmmmmmg",
        ".gmmmmg.",
        "..mggm..",
        "g.mmmm.g",
        "g.mggm.g",
        ".gmmmmg.",
        "..mggm..",
        ".g.mm.g.",
        "g..gg..g",
        "........",
    ],
]
MOTH = [
    [
        "........",
        "........",
        "w......w",
        "mw....wm",
        "mmw..wmm",
        "mmmwwmmm",
        "gmmmmmmg",
        ".gmwwmg.",
        "..mwwm..",
        ".gmmmmg.",
        "gmm..mmg",
        "mm....mm",
        "m......m",
        "........",
        "........",
        "........",
    ],
    [
        "........",
        "........",
        "........",
        ".w....w.",
        ".mw..wm.",
        "mmmwwmmm",
        "mmmmmmmm",
        "gmmwwmmg",
        "g.mwwm.g",
        "..mmmm..",
        ".gm..mg.",
        ".m....m.",
        "........",
        "........",
        "........",
        "........",
    ],
]
WARDEN = [
    [
        "........",
        "...ww...",
        "..wmmw..",
        ".wmmmmw.",
        "wmgmmgmw",
        "mmwmmwmm",
        "mmmmmmmm",
        "gmmggmmg",
        "gm.mm.mg",
        "m.mmmm.m",
        "m.gmmg.m",
        "..m..m..",
        ".m....m.",
        "m......m",
        "........",
        "........",
    ],
    [
        "........",
        "...ww...",
        "..wmmw..",
        ".wmmmmw.",
        "wmgmmgmw",
        "mmwmmwmm",
        "mmmmmmmm",
        "gmmggmmg",
        "gm.mm.mg",
        "m.mmmm.m",
        "m.gmmg.m",
        ".m....m.",
        "..m..m..",
        "...mm...",
        "........",
        "........",
    ],
]
# A hit warden shows cracks (same shape, other colour in the game).
WARDEN_HIT = [
    [r.replace("w", "g", 1) if i in (4, 9) else r for i, r in enumerate(f)] for f in WARDEN
]
ENEMIES = [MITE, MOTH, WARDEN, WARDEN_HIT]


def enemy_chars(art):
    """2×2 chars (TL, TR, BL, BR) of a 16×16 multicolour picture."""
    out = b""
    for cy in (0, 1):
        for cx in (0, 1):
            for y in range(8):
                row = art[cy * 8 + y][cx * 4 : cx * 4 + 4]
                out += bytes([mc_row(row, CHAR_BITS)])
    return out


# ----------------------------------------------------------------- sprites
def sprite_from(art, bits=SPR_BITS, ox=0, oy=0):
    """64-byte multicolour sprite (12 × 21 MC pixels) with art placed at (ox, oy)."""
    grid = [["."] * 12 for _ in range(21)]
    for y, r in enumerate(art):
        for x, ch in enumerate(r):
            if 0 <= x + ox < 12 and 0 <= y + oy < 21 and ch != ".":
                grid[y + oy][x + ox] = ch
    data = bytearray()
    for r in grid:
        v = mc_row("".join(r), bits)
        data += bytes([(v >> 16) & 255, (v >> 8) & 255, v & 255])
    return bytes(data) + b"\0"


SHIP = [
    [
        ".....ww.....",
        ".....ww.....",
        "....wmmw....",
        "....wmmw....",
        "....mwwm....",
        "...gmwwmg...",
        "...gmmmmg...",
        "..gmmwwmmg..",
        "w.gmwmmwmg.w",
        "w.mmwmmwmm.w",
        "wgmmmmmmmmgw",
        "mgmmmggmmmgm",
        "mmmmg..gmmmm",
        "mmmg.ww.gmmm",
        "gmg..ww..gmg",
        ".g...ww...g.",
        "......w.....",
        ".....w......",
    ],
]
SHIP.append(SHIP[0][:15] + ["....w..w....", ".....ww.....", "......w.....", "......w....."])
PSHOT = ["....w....."] * 0 + [".....w", ".....w", ".....m", ".....m", ".....w", ".....m", ".....g"]
ESHOT = [".....w", "....wmw", "....mwm", ".....m", ".....g"]
CHIP = [
    [
        "...gggggg...",
        "..gwwwwwwg..",
        ".gwmmmmmmwg.",
        ".gwmwmmwmwg.",
        ".gwmmwwmmwg.",
        ".gwmwmmwmwg.",
        ".gwmmmmmmwg.",
        "..gwwwwwwg..",
        "...gggggg...",
        "..g.g..g.g..",
    ],
    [
        "...gggggg...",
        "..gmmmmmmg..",
        ".gmwwwwwwmg.",
        ".gmwmwwmwmg.",
        ".gmwwmmwwmg.",
        ".gmwmwwmwmg.",
        ".gmwwwwwwmg.",
        "..gmmmmmmg..",
        "...gggggg...",
        "...g.gg.g...",
    ],
]


def explosion(frame, n, big, seed):
    """Expanding particle burst; centre at (6, 10) in MC pixels."""
    rnd = random.Random(seed)
    grid = [["."] * 12 for _ in range(21)]
    t = (frame + 1) / n
    count = 46 if big else 30
    for i in range(count):
        a = rnd.random() * 2 * math.pi
        sp = (0.35 + rnd.random() * 0.65) * (11 if big else 8.5)
        r = sp * (t ** 0.7)
        x = 6 + math.cos(a) * r / 2  # MC pixels are twice as wide
        y = 10 + math.sin(a) * r
        if rnd.random() < t * 0.45:
            continue
        ch = "w" if t < 0.35 else ("m" if t < 0.7 else "g")
        if rnd.random() < 0.25:
            ch = "w" if t < 0.6 else "m"
        xi, yi = int(round(x)), int(round(y))
        if 0 <= xi < 12 and 0 <= yi < 21:
            grid[yi][xi] = ch
            if big and t < 0.5 and 0 <= yi + 1 < 21:
                grid[yi + 1][xi] = "m"
    if frame == 0:
        for y in range(7, 14):
            for x in range(4, 8):
                if abs(x - 5.5) * 2 + abs(y - 10) < 5:
                    grid[y][x] = "w"
    return ["".join(r) for r in grid]


def rotate_enemy(art, angle):
    """Enemy art (8 MC × 16) rotated by `angle` radians (clockwise on screen),
    placed with its 16×16 box at sprite pixel (4, 2) – i.e. MC column 2, row 2."""
    # Real-pixel picture 16×16 (each MC pixel 2 px wide).
    px = {}
    for y in range(16):
        for x in range(16):
            px[(x, y)] = art[y][x // 2]
    grid = [["."] * 12 for _ in range(21)]
    cx, cy = 7.5 + 4, 7.5 + 2  # centre of the box in sprite pixels
    ca, sa = math.cos(-angle), math.sin(-angle)
    for sy in range(21):
        for mx in range(12):
            votes = {}
            for sub in (0.5, 1.5):
                x = mx * 2 + sub - cx
                y = sy + 0.5 - cy
                ux = x * ca - y * sa + 7.5
                uy = x * sa + y * ca + 7.5
                xi, yi = int(math.floor(ux)), int(math.floor(uy))
                ch = px.get((xi, yi), ".")
                votes[ch] = votes.get(ch, 0) + 1
            # Prefer something over background: thin parts survive rotation.
            best = max(votes, key=lambda c: (votes[c], c != "."))
            if votes.get(".", 0) == 2:
                best = "."
            grid[sy][mx] = best
    return ["".join(r) for r in grid]


# --------------------------------------------------------------------- logo
LOGO_LETTERS = {
    "G": [".#####", "######", "##....", "##....", "##.###", "##.###", "##..##", "##..##", "######", ".#####"],
    "L": ["##....", "##....", "##....", "##....", "##....", "##....", "##....", "##....", "######", "######"],
    "I": ["######", "######", "..##..", "..##..", "..##..", "..##..", "..##..", "..##..", "######", "######"],
    "T": ["######", "######", "..##..", "..##..", "..##..", "..##..", "..##..", "..##..", "..##..", "..##.."],
    "C": [".#####", "######", "##....", "##....", "##....", "##....", "##....", "##....", "######", ".#####"],
    "H": ["##..##", "##..##", "##..##", "##..##", "######", "######", "##..##", "##..##", "##..##", "##..##"],
    "F": ["######", "######", "##....", "##....", "#####.", "#####.", "##....", "##....", "##....", "##...."],
    "A": [".####.", "######", "##..##", "##..##", "######", "######", "##..##", "##..##", "##..##", "##..##"],
}
LOGO_TEXT = "GLITCHFALL"
LOGO_COLS = 35  # 10 letters × 7 blocks × 2 MC px = 140 MC px = 35 chars
LOGO_ROWS = 5  # 10 blocks × 4 lines


def logo_bitmap():
    """MC pixel grid (140 × 40) of the logo: 0 = inside (raster bars), 1 = white
    edge, 2 = grey edge, 3 = outside (black)."""
    W, H = LOGO_COLS * 4, LOGO_ROWS * 8
    inside = [[False] * W for _ in range(H)]
    for li, ch in enumerate(LOGO_TEXT):
        rows = LOGO_LETTERS[ch]
        for by, r in enumerate(rows):
            for bx, c in enumerate(r):
                if c == "#":
                    for y in range(4):
                        for x in range(2):
                            inside[by * 4 + y][li * 14 + bx * 2 + x] = True
    grid = [[3] * W for _ in range(H)]
    for y in range(H):
        for x in range(W):
            if not inside[y][x]:
                continue
            up = y == 0 or not inside[y - 1][x]
            left = x == 0 or not inside[y][x - 1]
            down = y == H - 1 or not inside[y + 1][x]
            right = x == W - 1 or not inside[y][x + 1]
            if up or left:
                grid[y][x] = 1
            elif down or right:
                grid[y][x] = 2
            else:
                grid[y][x] = 0
    return grid


def logo_chars():
    grid = logo_bitmap()
    cells, screen = [], []
    index = {}
    for cy in range(LOGO_ROWS):
        line = []
        for cx in range(LOGO_COLS):
            data = bytes(
                (grid[cy * 8 + y][cx * 4] << 6)
                | (grid[cy * 8 + y][cx * 4 + 1] << 4)
                | (grid[cy * 8 + y][cx * 4 + 2] << 2)
                | grid[cy * 8 + y][cx * 4 + 3]
                for y in range(8)
            )
            if data not in index:
                index[data] = len(cells)
                cells.append(data)
            line.append(index[data])
        screen.append(line)
    return cells, screen


# ------------------------------------------------------------------- tables
def s8(v):
    return v & 255


def tables():
    out = []
    # Velocity per angle for the speeds (1/16 px per frame); angle 0 = right,
    # 64 = down, 128 = left, 192 = up. Split into x and y tables.
    speeds = [16, 24, 32, 40, 48, 64]
    # 8.8 pixels per frame (fraction table, integer table); vy(a) = vx(a − 64).
    for s in speeds:
        v = [round(math.cos(a * 2 * math.pi / 256) * s * 16) & 0xFFFF for a in range(256)]
        out.append((f"vf{s}", [x & 255 for x in v]))
        out.append((f"vi{s}", [x >> 8 for x in v]))
    # atan2 via logarithms: log2(v)·16 for v = 1..255 (0 → 0), and the angle
    # (0..64 = 0..90°) for a log difference d = log(dy) − log(dx), stored as a
    # signed byte index.
    log = [0] + [min(127, round(math.log2(v) * 16)) for v in range(1, 256)]
    atan = []
    for i in range(256):
        d = i if i < 128 else i - 256
        atan.append(min(64, round(math.atan(2 ** (d / 16)) / (math.pi / 2) * 64)))
    out.append(("logtab", log))
    out.append(("atantab", atan))
    # Sine 0..255 → 0..255 (title effects), and signed ±127.
    out.append(("sine", [round(127.5 + 127.5 * math.sin(i * 2 * math.pi / 256)) for i in range(256)]))
    out.append(("sins", [s8(round(127 * math.sin(i * 2 * math.pi / 256))) for i in range(256)]))
    return out, speeds


# -------------------------------------------------------------------- paths
# A path is a list of (frames, turn): fly `frames` frames turning `turn`
# angle units per frame (256 = full circle; positive = clockwise on screen:
# 0 right, 64 down, 128 left, 192 up). End codes: ("home",) fly to the
# formation slot, ("exit",) leave the screen, ("track",) dive at the player.
# Coordinates: the enemy's 16×16 box in sprite coordinates (visible x 31..335,
# y 51..226). Mirrored paths (right side) are made by the game: x' = 352 - x,
# angle' = 128 - angle, turn' = -turn.
PATHS = {
    # From the top, straight down past the formation, a full loop outwards
    # below it, then home.
    "swoop": dict(start=(150, 26), angle=64, speed=40,
                  steps=[(44, 0), (40, 3.2), (40, 3.2), ("home",)]),
    # From the lower left edge in a wide arc over the middle, then home.
    "side": dict(start=(8, 132), angle=224, speed=40,
                 steps=[(10, 0), (64, 1.6), (40, 2.6), ("home",)]),
    # From the top-left corner down across, a big loop, then home.
    "corner": dict(start=(36, 26), angle=44, speed=40,
                   steps=[(34, 0), (80, -3.2), ("home",)]),
    # Dive: up and around (half loop outwards), then at the player.
    "dive": dict(start=None, angle=192, speed=32,
                 steps=[(6, 0), (36, -3.6), ("track",)]),
    # Bonus rounds: sweep across and leave.
    "bonus1": dict(start=(14, 90), angle=8, speed=48,
                   steps=[(26, 0), (64, 4.0), (26, 0), (40, -3.2), (80, 0), ("exit",)]),
    "bonus2": dict(start=(150, 26), angle=64, speed=48,
                   steps=[(20, 0), (64, -4.0), (30, 0), (64, 4.0), (80, 0), ("exit",)]),
}
PATH_ORDER = ["swoop", "side", "corner", "dive", "bonus1", "bonus2"]


def path_bytes(p):
    data = []
    for st in p["steps"]:
        if st[0] == "home":
            data += [0, 0]
        elif st[0] == "exit":
            data += [0, 1]
        elif st[0] == "track":
            data += [0, 2]
        else:
            frames, turn = st
            t = round(turn * 16)  # 1/16 angle units per frame
            assert -128 <= t < 128
            data += [frames, t & 255]
    return data


def slot_pos(r, c, fx=28):
    return 60 + fx + 24 * c, 65 + 24 * r


def simulate(name, mirror=False, slot=(2, 3), player_x=176):
    """Positions per frame as the game computes them (float approximation)."""
    p = PATHS[name]
    sp = p["speed"] / 16
    x, y = p["start"] or slot_pos(*slot)
    a = p["angle"]
    if mirror:
        x, a = 352 - x, 128 - a
    pts = []
    for st in p["steps"]:
        if isinstance(st[0], str):
            mode = st[0]
            break
        for _ in range(st[0]):
            a += -st[1] if mirror else st[1]
            x += math.cos(a * 2 * math.pi / 256) * sp
            y += math.sin(a * 2 * math.pi / 256) * sp
            pts.append((x, y))
    if mode == "home":
        tx, ty = slot_pos(*slot)
        for _ in range(300):
            dx, dy = tx - x, ty - y
            if abs(dx) + abs(dy) < 24:
                step = 2
                x += max(-step, min(step, dx))
                y += max(-step, min(step, dy))
                pts.append((x, y))
                if abs(dx) < 1 and abs(dy) < 1:
                    break
                continue
            want = math.atan2(dy, dx) * 256 / (2 * math.pi)
            diff = (want - a + 128) % 256 - 128
            a += max(-6, min(6, diff))
            x += math.cos(a * 2 * math.pi / 256) * sp
            y += math.sin(a * 2 * math.pi / 256) * sp
            pts.append((x, y))
    elif mode == "track":
        for _ in range(200):
            if y < 190:
                want = math.atan2(260 - y, player_x - x) * 256 / (2 * math.pi)
                diff = (want - a + 128) % 256 - 128
                a += max(-2, min(2, diff))
            x += math.cos(a * 2 * math.pi / 256) * 2.5
            y += math.sin(a * 2 * math.pi / 256) * 2.5
            pts.append((x, y))
            if y > 240:
                break
    else:
        for _ in range(200):
            x += math.cos(a * 2 * math.pi / 256) * sp
            y += math.sin(a * 2 * math.pi / 256) * sp
            pts.append((x, y))
    return pts


# ------------------------------------------------------------------ writing
def write(name, data):
    with open(os.path.join(GEN, name), "wb") as f:
        f.write(bytes(data))


def main():
    os.makedirs(GEN, exist_ok=True)
    preview = None
    if "--preview" in sys.argv:
        preview = sys.argv[sys.argv.index("--preview") + 1]

    # ---- game charset (2 KB)
    cs = bytearray(2048)
    for ch, rows in FONT.items():
        code = scr_code(ch)
        cs[code * 8 : code * 8 + 8] = hires(rows)
    # life icon (2 hires chars, 16 × 8)
    icon = [
        ".......XX.......",
        "......XXXX......",
        "......X..X......",
        ".....XXXXXX.....",
        "..X.XXXXXXXX.X..",
        "..XXXXX..XXXXX..",
        ".XXXX......XXXX.",
        "................",
    ]
    for half in (0, 1):
        cs[88 * 8 + half * 8 : 88 * 8 + half * 8 + 8] = hires([r[half * 8 : half * 8 + 8] for r in icon])
    # glitch noise chars 90-95 (multicolour noise)
    rnd = random.Random(64)
    for c in range(90, 96):
        for y in range(8):
            cs[c * 8 + y] = rnd.randrange(256) if rnd.random() < 0.7 else 0
    # enemy chars 96-111, frame A (the game copies frames in)
    anim = bytearray()
    for t, frames in enumerate(ENEMIES):
        for f in frames:
            anim += enemy_chars(f)
    for t in range(4):
        cs[(96 + 4 * t) * 8 : (100 + 4 * t) * 8] = anim[t * 64 : t * 64 + 32]
    # solid char 127 (all bits 11) for HUD bars
    cs[127 * 8 : 128 * 8] = b"\xff" * 8
    write("charset.bin", cs)
    write("enemyanim.bin", anim)  # type × frame × 32 bytes

    # ---- title charset: font (0-63) + logo cells (64..) + solid black (63? no: 255)
    cells, logo_screen = logo_chars()
    assert len(cells) <= 190, len(cells)
    tcs = bytearray(2048)
    tcs[0 : 64 * 8] = cs[0 : 64 * 8]
    for i, c in enumerate(cells):
        tcs[(64 + i) * 8 : (65 + i) * 8] = c
    tcs[255 * 8 : 256 * 8] = b"\xff" * 8  # solid "outside" (11 = black)
    write("titlecharset.bin", tcs)
    write("logoscreen.bin", [64 + c for row in logo_screen for c in row])

    # ---- sprites
    sprites = []
    names = {}

    def add(name, data):
        names[name] = len(sprites)
        sprites.append(data)

    add("ship0", sprite_from(SHIP[0]))
    add("ship1", sprite_from(SHIP[1]))
    add("pshot", sprite_from(PSHOT, oy=0))
    add("eshot", sprite_from(ESHOT))
    for i in range(6):
        add(f"expl{i}", sprite_from(explosion(i, 6, False, 11)))
    for i in range(6):
        add(f"pexpl{i}", sprite_from(explosion(i, 6, True, 23)))
    add("chip0", sprite_from(CHIP[0], oy=5))
    add("chip1", sprite_from(CHIP[1], oy=5))
    while len(sprites) < 24:
        add(f"spare{len(sprites)}", bytes(64))
    for t, frames in enumerate(ENEMIES[:4]):
        for d in range(16):
            # direction index d covers angle d*16; 12 = up = the art unrotated.
            ang = (d * 16 - 192) * 2 * math.pi / 256
            art = rotate_enemy(frames[0], ang)
            add(f"enemy{t}_{d}", sprite_from(art))
    assert len(sprites) <= 120
    blob = b"".join(sprites)
    write("sprites.bin", blob)

    # ---- tables + paths
    tabs, speeds = tables()
    asm = ["; generated by tools/gen.py – do not edit", ""]
    for n, i in names.items():
        asm.append(f"SPR_{n.upper()} = {i}")
    asm.append(f"LOGO_CELLS = {len(cells)}")
    asm.append("")
    for name, vals in tabs:
        asm.append(f"{name}")
        for k in range(0, len(vals), 16):
            asm.append("    !byte " + ",".join(f"${v:02x}" for v in vals[k : k + 16]))
    asm.append("")
    for i, s in enumerate(speeds):
        asm.append(f"SPD_{s} = {i}")
    for name, pre in (("speed_f", "vf"), ("speed_i", "vi")):
        asm.append(f"{name}_lo")
        asm.append("    !byte " + ",".join(f"<{pre}{s}" for s in speeds))
        asm.append(f"{name}_hi")
        asm.append("    !byte " + ",".join(f">{pre}{s}" for s in speeds))
    asm.append("")
    for i, n in enumerate(PATH_ORDER):
        p = PATHS[n]
        asm.append(f"PATH_{n.upper()} = {i}")
    asm.append("path_lo")
    asm.append("    !byte " + ",".join(f"<path_{n}" for n in PATH_ORDER))
    asm.append("path_hi")
    asm.append("    !byte " + ",".join(f">path_{n}" for n in PATH_ORDER))
    asm.append("path_angle")
    asm.append("    !byte " + ",".join(str(PATHS[n]["angle"]) for n in PATH_ORDER))
    asm.append("path_speed")
    asm.append("    !byte " + ",".join(f"SPD_{PATHS[n]['speed']}" for n in PATH_ORDER))
    asm.append("path_x")
    asm.append("    !word " + ",".join(str((PATHS[n]["start"] or (0, 0))[0]) for n in PATH_ORDER))
    asm.append("path_y")
    asm.append("    !byte " + ",".join(str((PATHS[n]["start"] or (0, 0))[1]) for n in PATH_ORDER))
    for n in PATH_ORDER:
        asm.append(f"path_{n}")
        asm.append("    !byte " + ",".join(str(v) for v in path_bytes(PATHS[n])))
    with open(os.path.join(GEN, "tables.asm"), "w") as f:
        f.write("\n".join(asm) + "\n")

    if preview:
        write_previews(preview, sprites, cs, tcs, logo_screen)
    print(f"charset, title charset ({len(cells)} logo cells), {len(sprites)} sprites, tables")


def write_previews(d, sprites, cs, tcs, logo_screen):
    from PIL import Image

    os.makedirs(d, exist_ok=True)
    pal = {0: (0, 0, 0), 1: (150, 150, 150), 2: (90, 200, 90), 3: (255, 255, 255)}
    cols = 12
    img = Image.new("RGB", (cols * 26, ((len(sprites) + cols - 1) // cols) * 23), (40, 0, 60))
    for i, s in enumerate(sprites):
        ox, oy = (i % cols) * 26, (i // cols) * 23
        for y in range(21):
            v = (s[y * 3] << 16) | (s[y * 3 + 1] << 8) | s[y * 3 + 2]
            for x in range(12):
                b = (v >> (22 - 2 * x)) & 3
                if b:
                    img.putpixel((ox + 2 * x, oy + y), pal[b])
                    img.putpixel((ox + 2 * x + 1, oy + y), pal[b])
    img.resize((img.width * 3, img.height * 3), Image.NEAREST).save(os.path.join(d, "sprites.png"))
    # logo
    grid = logo_bitmap()
    lp = {0: (255, 120, 40), 1: (255, 255, 255), 2: (110, 110, 110), 3: (0, 0, 0)}
    im = Image.new("RGB", (len(grid[0]) * 2, len(grid)))
    for y, r in enumerate(grid):
        for x, v in enumerate(r):
            im.putpixel((2 * x, y), lp[v])
            im.putpixel((2 * x + 1, y), lp[v])
    im.resize((im.width * 3, im.height * 3), Image.NEAREST).save(os.path.join(d, "logo.png"))
    # paths over the playfield (one panel each, mirrored darker), slots grey
    from PIL import ImageDraw

    big = Image.new("RGB", (384 * 3, 272 * 2))
    for k, n in enumerate(PATH_ORDER):
        im = Image.new("RGB", (384, 272), (0, 0, 0))
        dr = ImageDraw.Draw(im)
        dr.rectangle([31 + 8, 51 - 16, 335 + 8, 226 - 16], outline=(70, 70, 70))
        for r in range(4):
            for c in range(8):
                if r == 0 and not 2 <= c <= 5:
                    continue
                x, y = slot_pos(r, c)
                dr.rectangle([x + 8, y - 16, x + 8 + 15, y - 16 + 15], outline=(90, 90, 90))
        dr.text((44, 40), n, fill=(255, 255, 255))
        for mirror in (False, True):
            col = (255, 200, 60) if not mirror else (60, 160, 255)
            pts = simulate(n, mirror, slot=(1, 2 if not mirror else 5))
            for i, (x, y) in enumerate(pts):
                X, Y = int(x + 16), int(y - 8)
                if 0 <= X < 384 and 0 <= Y < 272:
                    im.putpixel((X, Y), col if i % 8 else (255, 255, 255))
        big.paste(im, ((k % 3) * 384, (k // 3) * 272))
    im = big
    im.save(os.path.join(d, "paths.png"))


if __name__ == "__main__":
    main()
