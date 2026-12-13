#!/usr/bin/env python3
"""BAD-COPY graphics generator (own code, MIT/Apache-2.0).

Writes gfx.inc for badcopy.asm: screen codes + colour RAM (1000 bytes each),
the custom glyphs of both character sets and the sprites. Run
`python3 gfx.py`, then rebuild the PRG with acme (see badcopy.asm).

The screen is multicolour text mode in two bands with their own character
set (switched by a raster IRQ in the blank row 6):
  header (rows 0-5)  - riveted plates + chrome logo; MC colours: $D022 dark
                       grey, $D023 grey, per cell white
  body (rows 6-24)   - control panel, drives, track grids, status box; MC
                       colours: $D022 grey (grid lines, shutters), $D023 blue
                       (disk bodies), per cell 0-7
Both sets start as a copy of the mixed-case character ROM (made at run time,
the ROM itself is never shipped); custom glyphs replace $80-$FF and $5B-$7F.
Hires cells (colour RAM < 8) can only use colours 0-7 in this mode.
"""

import pathlib

W, H = 40, 25
BLACK, WHITE, RED, CYAN, PURPLE, GREEN, BLUE, YELLOW = range(8)
ORANGE, BROWN, LRED, DGREY, GREY, LGREEN, LBLUE, LGREY = range(8, 16)
MC = 8  # colour RAM bit 3: multicolour cell

screen = [0x20] * (W * H)
color = [BLACK] * (W * H)


def scr(ch):
    """Character -> screen code of the mixed-case ROM set."""
    if ch == "@":
        return 0
    if "a" <= ch <= "z":
        return ord(ch) - 96
    if "A" <= ch <= "Z":
        return ord(ch)
    if ch == "©":
        return None
    return ord(ch)


class Charset:
    def __init__(self, name):
        self.name = name
        self.free = list(range(0x80, 0x100)) + list(range(0x5B, 0x80))
        self.glyphs = {}  # bytes -> code

    def code(self, data):
        data = bytes(data)
        if data not in self.glyphs:
            if not self.free:
                raise SystemExit(f"{self.name}: out of glyph codes")
            self.glyphs[data] = self.free.pop(0)
        return self.glyphs[data]


HEAD, BODY = Charset("header"), Charset("body")


def mc_bytes(px):
    """4x8 multicolour pixels (values 0-3) -> 8 bytes."""
    return [px[y][0] << 6 | px[y][1] << 4 | px[y][2] << 2 | px[y][3] for y in range(8)]


def poke(row, col, code, col_):
    screen[row * W + col] = code
    color[row * W + col] = col_


def text(row, col, s, col_, cs=None):
    assert col_ < 8, "hires text needs a colour 0-7"
    for i, ch in enumerate(s):
        code = scr(ch)
        if code is None:  # © is a custom glyph
            code = cs.code([0x3C, 0x42, 0x9D, 0xA1, 0xA1, 0x9D, 0x42, 0x3C])
        poke(row, col + i, code, col_)


def centre(row, c0, c1, s, col_, cs=None):
    text(row, c0 + (c1 - c0 + 1 - len(s)) // 2, s, col_, cs)


# ============================================================ header ======
# Multicolour canvas at MC resolution, 160 x 48 (values: 0 black, 1 dark grey,
# 2 grey, 3 white). Cells listed in `head_text` stay hires text.
cv = [[0] * 160 for _ in range(48)]
head_text = set()


def rivet_tile():
    """One riveted metal tile (4 x 8 MC pixels)."""
    t = [[1] * 4 for _ in range(8)]
    for x in range(4):
        t[0][x] = 2
        t[7][x] = 0
    for y in range(8):
        t[y][0] = max(t[y][0], 2) if y < 7 else 0
    t[3][1], t[3][2] = 3, 2
    t[4][1], t[4][2] = 2, 0
    return t


def plate(c0, c1, r0, r1, lines):
    """Riveted frame around hires text lines (white)."""
    tile = rivet_tile()
    for r in range(r0, r1 + 1):
        for c in range(c0, c1 + 1):
            if r in (r0, r1) or c in (c0, c1):
                for y in range(8):
                    for x in range(4):
                        cv[r * 8 + y][c * 4 + x] = tile[y][x]
            else:
                head_text.add((r, c))
    for i, s in enumerate(lines):
        centre(r0 + 1 + i, c0 + 1, c1 - 1, s, WHITE, HEAD)


plate(0, 8, 0, 5, ["© 2026", "by", "TANGO-", "WERK"])
plate(31, 39, 0, 5, ["FOR", "BADLINE", "1541", "V 0.1"])

# Logo area: columns 9-30, rows 0-4 (88 x 40 MC pixels): riveted dark plate,
# chrome letters with a black outline on top.
LX, LW, LH = 9 * 4, 22 * 4, 40
for y in range(LH):
    for x in range(LW):
        v = 1
        if y == 0 or x == 0:
            v = 2
        if y == LH - 1 or x == LW - 1:
            v = 0
        if x % 8 == 3 and y % 10 == 4:
            v = 3
        elif x % 8 == 4 and y % 10 == 4 or x % 8 == 3 and y % 10 == 5:
            v = 1
        elif x % 8 == 4 and y % 10 == 5:
            v = 0
        cv[y][LX + x] = v

# Letters on a 3 x 5 block grid with uneven block sizes: columns 3/4/3 and
# rows 6/9/6/9/6 MC pixels -> 10 x 36 per letter, 1 pixel apart.
FONT = {
    "B": ["XX.", "X.X", "XX.", "X.X", "XX."],
    "A": ["XXX", "X.X", "XXX", "X.X", "X.X"],
    "D": ["XX.", "X.X", "X.X", "X.X", "XX."],
    "-": ["...", "...", "XXX", "...", "..."],
    "C": ["XXX", "X..", "X..", "X..", "XXX"],
    "O": ["XXX", "X.X", "X.X", "X.X", "XXX"],
    "P": ["XXX", "X.X", "XXX", "X..", "X.."],
    "Y": ["X.X", "X.X", "XXX", ".X.", ".X."],
}
COLS, ROWS = [3, 4, 3], [6, 9, 6, 9, 6]
mask = [[0] * LW for _ in range(LH)]
x0 = 0
for ch in "BAD-COPY":
    y = 2
    for by, line in enumerate(FONT[ch]):
        x = x0
        for bx, b in enumerate(line):
            if b == "X":
                for yy in range(ROWS[by]):
                    for xx in range(COLS[bx]):
                        mask[y + yy][x + xx] = 1
            x += COLS[bx]
        y += ROWS[by]
    x0 += 11


def m(x, y):
    return 0 <= x < LW and 0 <= y < LH and mask[y][x]


def chrome(y, x):
    """Light chrome: white sky, grey ground, bright reflection at the bottom."""
    d = (x + y) & 1
    yy = y - 2
    if yy < 10:
        return 3
    if yy < 17:
        return 3 if d else 2
    if yy < 18:
        return 1  # horizon
    if yy < 29:
        return 2
    return 3 if d else 2


for y in range(LH):
    for x in range(LW):
        if m(x, y):
            v = chrome(y, x)
            if not m(x, y - 1) or (not m(x - 1, y) and y < 20):
                v = 3
            elif not m(x, y + 1) or not m(x + 1, y):
                v = 1
            cv[y][LX + x] = v
        elif m(x - 1, y) or m(x, y - 1) or m(x - 1, y - 1):
            cv[y][LX + x] = 0  # drop shadow

# Tagline under the logo (row 5): hires yellow on black.
for c in range(9, 31):
    head_text.add((5, c))
centre(5, 9, 30, "* 1541 TRACK COPIER *", YELLOW, HEAD)

# Turn the canvas into header glyphs.
for r in range(6):
    for c in range(W):
        if (r, c) in head_text:
            continue
        px = [cv[r * 8 + y][c * 4:c * 4 + 4] for y in range(8)]
        if all(v == 0 for row in px for v in row):
            poke(r, c, 0x20, BLACK)
        else:
            poke(r, c, HEAD.code(mc_bytes(px)), MC | WHITE)

# ============================================================== body ======
# Frame glyphs (hires, cyan): single 2-pixel line with rounded corners.
FR = {
    "-": [0, 0, 0, 0xFF, 0xFF, 0, 0, 0],
    "|": [0x18] * 8,
    "tl": [0, 0, 0, 0x0F, 0x1F, 0x18, 0x18, 0x18],
    "tr": [0, 0, 0, 0xF0, 0xF8, 0x18, 0x18, 0x18],
    "bl": [0x18, 0x18, 0x18, 0x1F, 0x0F, 0, 0, 0],
    "br": [0x18, 0x18, 0x18, 0xF8, 0xF0, 0, 0, 0],
    "tt": [0, 0, 0, 0xFF, 0xFF, 0x18, 0x18, 0x18],
    "bt": [0x18, 0x18, 0x18, 0xFF, 0xFF, 0, 0, 0],
}


def frame(r0, c0, r1, c1, col_=CYAN, splits=()):
    f = lambda k: BODY.code(FR[k])
    for c in range(c0 + 1, c1):
        poke(r0, c, f("tt" if c in splits else "-"), col_)
        poke(r1, c, f("bt" if c in splits else "-"), col_)
    for r in range(r0 + 1, r1):
        poke(r, c0, f("|"), col_)
        poke(r, c1, f("|"), col_)
        for c in splits:
            poke(r, c, f("|"), col_)
    poke(r0, c0, f("tl"), col_)
    poke(r0, c1, f("tr"), col_)
    poke(r1, c0, f("bl"), col_)
    poke(r1, c1, f("br"), col_)


LED = [0x00, 0x3C, 0x7E, 0x7E, 0x7E, 0x7E, 0x3C, 0x00]
UP = [0x00, 0x00, 0x10, 0x38, 0x7C, 0xFE, 0x00, 0x00]
DOWN = [0x00, 0x00, 0xFE, 0x7C, 0x38, 0x10, 0x00, 0x00]


def led(row, col):
    poke(row, col, BODY.code(LED), YELLOW)


def arrows(col):
    poke(9, col, BODY.code(UP), BLUE)
    poke(11, col, BODY.code(DOWN), BLUE)


# --- control panel, rows 7-12 -------------------------------------------
frame(7, 0, 12, 39, splits=(3,))
text(8, 1, "GO", GREEN)
text(10, 1, "ST", RED)
text(11, 1, "OP", RED)
led(8, 4)
text(8, 5, "MODE", CYAN)
text(10, 4, "FULLCOPY", GREEN)
text(8, 13, "START", CYAN)
text(10, 14, "01", GREEN)
arrows(14), arrows(15)
text(8, 19, "END", CYAN)
text(10, 20, "35", GREEN)
arrows(20), arrows(21)
led(8, 23)
text(8, 24, "VFY", CYAN)
text(10, 24, "OFF", GREEN)
led(8, 28)
text(8, 29, "SRC", CYAN)
text(10, 30, "8", GREEN)
arrows(30)
led(8, 33)
text(8, 34, "DST", CYAN)
text(10, 35, "9", GREEN)
arrows(35)

# --- drives ---------------------------------------------------------------
centre(13, 0, 15, "SOURCE DRIVE", CYAN)
centre(21, 0, 15, "TARGET DRIVE", CYAN)

DIGITS = {
    "1": [".X.", "XX.", ".X.", ".X.", "XXX"], "2": ["XX.", "..X", ".X.", "X..", "XXX"],
    "3": ["XX.", "..X", ".X.", "..X", "XX."], "4": ["X.X", "X.X", "XXX", "..X", "..X"],
    "5": ["XXX", "X..", "XX.", "..X", "XX."], "6": [".XX", "X..", "XXX", "X.X", "XXX"],
    "7": ["XXX", "..X", ".X.", ".X.", ".X."], "8": ["XXX", "X.X", "XXX", "X.X", "XXX"],
    "9": ["XXX", "X.X", "XXX", "..X", "XX."],
    "O": ["XXX", "X.X", "X.X", "X.X", "XXX"], "R": ["XX.", "X.X", "XX.", "X.X", "X.X"],
    "W": ["X.X", "X.X", "XXX", "XXX", "X.X"], "V": ["X.X", "X.X", "X.X", "X.X", ".X."],
    "F": ["XXX", "X..", "XX.", "X..", "X.."], "E": ["XXX", "X..", "XX.", "X..", "XXX"],
    "-": ["...", "...", "XXX", "...", "..."],
}


def disk_icon(row, col, label):
    """Blue 3.5-inch disk, 4 x 3 cells (16 x 24 MC pixels)."""
    p = [[2] * 16 for _ in range(24)]
    for x in range(16):
        p[0][x] = 3
        p[23][x] = 0
    for y in range(24):
        p[y][0] = 3
        p[y][15] = 0
    p[23][0] = 0
    for y in range(2, 14):
        for x in range(3, 13):
            p[y][x] = 3
    for dy, line in enumerate(DIGITS[label]):
        for dx, b in enumerate(line):
            if b == "X":
                for yy in range(2):
                    for xx in range(2):
                        p[3 + dy * 2 + yy][5 + dx * 2 + xx] = 0
    for y in range(16, 23):
        for x in range(4, 12):
            p[y][x] = 1
    for y in range(17, 22):
        p[y][9] = p[y][10] = 0
    for r in range(3):
        for c in range(4):
            px = [p[r * 8 + y][c * 4:c * 4 + 4] for y in range(8)]
            poke(row + r, col + c, BODY.code(mc_bytes(px)), MC | WHITE)


disk_icon(16, 2, "8")
disk_icon(16, 9, "9")

# --- track grids: row = tens, column = units (X-Copy style) ---------------
LETTER_COL = {"O": GREEN, "R": YELLOW, "W": WHITE, "V": CYAN, "F": WHITE,
              "E": WHITE, "-": WHITE}


def cell_glyph(key):
    p = [[0] * 4 for _ in range(8)]
    for x in range(4):
        p[0][x] = 1
    for y in range(8):
        p[y][0] = 1
    if key != " ":
        v = 1 if key == "-" else 3
        for dy, line in enumerate(DIGITS[key]):
            for dx, b in enumerate(line):
                if b == "X":
                    p[2 + dy][1 + dx] = v
    return BODY.code(mc_bytes(p))


GRID_SRC, GRID_DST = 16, 28


def grid(col, title, state):
    centre(13, col + 1, col + 10, title, CYAN)
    for u in range(10):
        text(14, col + 1 + u, str(u), CYAN)
    for t in range(5):
        text(15 + t, col, str(t), CYAN)
        for u in range(10):
            key = state.get(t * 10 + u, " ")
            c = RED if key.isdigit() else LETTER_COL.get(key, WHITE)
            poke(15 + t, col + 1 + u, cell_glyph(key), MC | c)
    right = BODY.code(mc_bytes([[1, 0, 0, 0]] * 8))
    bottom = BODY.code(mc_bytes([[1, 1, 1, 1]] + [[0, 0, 0, 0]] * 7))
    corner = BODY.code(mc_bytes([[1, 0, 0, 0]] + [[0, 0, 0, 0]] * 7))
    for t in range(5):
        poke(15 + t, col + 11, right, MC)
    for u in range(10):
        poke(20, col + 1 + u, bottom, MC)
    poke(20, col + 11, corner, MC)


# Start screen: tracks 1-35 open, 36-40 skipped (badcopy.asm redraws the
# grids from its own state; these are only the power-on contents).
CELL_KEYS = " ORWVFE-123456789"
cell_codes = [cell_glyph(k) for k in CELL_KEYS]
cell_colors = [MC | (RED if k.isdigit() else LETTER_COL.get(k, WHITE)) for k in CELL_KEYS]
start = {t: "-" for t in range(36, 41)}
grid(GRID_SRC, "SOURCE 8", start)
grid(GRID_DST, "TARGET 9", start)
text(21, 17, "REL 0.1", GREEN)
text(21, 29, "TIME 00:00", WHITE)

# --- status box ---------------------------------------------------------------
frame(22, 0, 24, 39)

# ============================================================ sprites ======


def sprite(rows):
    """rows: up to 21 strings of 24 hires pixels or 12 MC pixels."""
    data = []
    for y in range(21):
        line = rows[y] if y < len(rows) else ""
        if len(line) <= 12 and any(ch in "123" for ch in line):  # multicolour
            v = 0
            for x in range(12):
                v = v << 2 | (int(line[x]) if x < len(line) and line[x] in "123" else 0)
        else:
            v = 0
            for x in range(24):
                v = v << 1 | (1 if x < len(line) and line[x] == "X" else 0)
        data += [v >> 16, (v >> 8) & 255, v & 255]
    return data + [0]


ARROW = ["X", "XX", "XXX", "XXXX", "XXXXX", "XXXXXX", "XXXXXXX", "XXXXX",
         "XX.XX", "X...XX", "....XX", ".....XX", ".....XX"]
fill = [" " + r for r in ARROW]
fill = ["" ] + fill
outline = []
for y in range(len(fill) + 1):
    line = ""
    for x in range(10):
        inside = lambda yy, xx: 0 <= yy < len(fill) and 0 <= xx < len(fill[yy]) and fill[yy][xx] == "X"
        if inside(y, x):
            line += "."
        elif any(inside(y + dy, x + dx) for dx in (-1, 0, 1) for dy in (-1, 0, 1)):
            line += "X"
        else:
            line += "."
    outline.append(line)

# Bulb: 1 = highlight ($D025 white), 2 = glass (sprite colour), 3 = socket
# ($D026 grey). 12 MC pixels wide, bulb centred.
BULB = [
    "....2222....",
    "...222222...",
    "..21122222..",
    "..21222222..",
    "..22222222..",
    "..22222222..",
    "..22222222..",
    "...222222...",
    "....2222....",
    "....3333....",
    "....3003....",
    "....3333....",
    "....3003....",
    "....3333....",
    ".....33.....",
]
BULB = [r.replace("0", ".") for r in BULB]

spr_fill = sprite(fill)
spr_line = sprite(outline)
spr_bulb = sprite(BULB)


def bulb_pos(icon_col, row, below):
    x = 24 + icon_col * 8 + 16 - 12
    y = 50 + row * 8 + (2 if below else 0)
    return x, y


# sprite 0/1 pointer (badcopy.asm moves it; hot spot = sprite pixel 1,1),
# 2-5 bulbs: above 8, above 9 (source), below 8, below 9 (target)
sprites = [
    (0, 24 + 160 - 1, 50 + 100 - 1, LBLUE),
    (1, 24 + 160 - 1, 50 + 100 - 1, BLACK),
    (2,) + bulb_pos(2, 14, False) + (ORANGE,),
    (2,) + bulb_pos(9, 14, False) + (LGREY,),
    (2,) + bulb_pos(2, 19, True) + (LGREY,),
    (2,) + bulb_pos(9, 19, True) + (ORANGE,),
]

# ============================================================== output ======
out = ["; generated by gfx.py - do not edit\n"]


def table(name, data):
    out.append(f"{name}\n")
    for i in range(0, len(data), 16):
        out.append("        !byte " + ",".join(f"${b:02x}" for b in data[i:i + 16]) + "\n")


table("gfx_screen", screen)
table("gfx_color", color)
for cs in (HEAD, BODY):
    items = sorted(cs.glyphs.items(), key=lambda kv: kv[1])
    out.append(f"{cs.name.upper()}_GLYPHS = {len(items)}\n")
    table(f"{cs.name}_codes", [c for _, c in items])
    table(f"{cs.name}_data", [b for g, _ in items for b in g])
table("cell_code", cell_codes)
table("cell_color", cell_colors)
out.append(f"GRID_SRC = {GRID_SRC}\nGRID_DST = {GRID_DST}\n")
table("sprite_data", spr_fill + spr_line + spr_bulb)
out.append(f"SPRITE_COUNT = {len(sprites)}\n")
table("sprite_block", [s[0] for s in sprites])
table("sprite_x", [s[1] & 255 for s in sprites])
table("sprite_y", [s[2] for s in sprites])
table("sprite_col", [s[3] for s in sprites])
msb = sum(1 << i for i, s in enumerate(sprites) if s[1] > 255)
out.append(f"SPRITE_MSB = ${msb:02x}\n")
pathlib.Path(__file__).with_name("gfx.inc").write_text("".join(out))
print(f"header glyphs {len(HEAD.glyphs)}, body glyphs {len(BODY.glyphs)}")
