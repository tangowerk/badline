#!/usr/bin/env python3
"""Builds BadlinePetscii.ttf: the PETSCII graphics Departure Mono lacks (eighth
lines and corners from "Symbols for Legacy Computing", shades, circles,
triangles), drawn on Departure Mono's pixel grid (cell 7 x 14 pixels of 50 units,
advance 350, ascent 550, descent 150) so directory art lines up with it.
Own design (MIT/Apache like badline). Run: python3 petscii-supplement.py
"""
from fontTools.fontBuilder import FontBuilder
from fontTools.pens.ttGlyphPen import TTGlyphPen

PX, COLS, ROWS, ASC, DESC = 50, 7, 14, 550, 150


def hrow(k):  # k-th eighth from the top -> pixel row
    return round((k - 1) * (ROWS - 1) / 7)


def vcol(k):  # k-th eighth from the left -> pixel column
    return round((k - 1) * (COLS - 1) / 7)


def pixels(fn):
    return {(c, r) for c in range(COLS) for r in range(ROWS) if fn(c, r)}


def bitmap(rows, top):
    return {(c, top + r) for r, line in enumerate(rows) for c, ch in enumerate(line) if ch == "X"}


DISC = ["..XXX..", ".XXXXX.", "XXXXXXX", "XXXXXXX", "XXXXXXX", ".XXXXX.", "..XXX.."]
RING = ["..XXX..", ".X...X.", "X.....X", "X.....X", "X.....X", ".X...X.", "..XXX.."]
CHECK = lambda c, r: (c + r) % 2 == 0

GLYPHS = {
    0x1FB70: pixels(lambda c, r: c == vcol(2)),
    0x1FB71: pixels(lambda c, r: c == vcol(3)),
    0x1FB72: pixels(lambda c, r: c == vcol(4)),
    0x1FB73: pixels(lambda c, r: c == vcol(5)),
    0x1FB74: pixels(lambda c, r: c == vcol(6)),
    0x1FB75: pixels(lambda c, r: c == vcol(7)),
    0x1FB76: pixels(lambda c, r: r == hrow(2)),
    0x1FB77: pixels(lambda c, r: r == hrow(3)),
    0x1FB78: pixels(lambda c, r: r == hrow(4)),
    0x1FB79: pixels(lambda c, r: r == hrow(5)),
    0x1FB7A: pixels(lambda c, r: r == hrow(6)),
    0x1FB7B: pixels(lambda c, r: r == hrow(7)),
    0x1FB7C: pixels(lambda c, r: c == 0 or r == ROWS - 1),
    0x1FB7D: pixels(lambda c, r: c == 0 or r == 0),
    0x1FB7E: pixels(lambda c, r: c == COLS - 1 or r == 0),
    0x1FB7F: pixels(lambda c, r: c == COLS - 1 or r == ROWS - 1),
    0x1FB8C: pixels(lambda c, r: c < 4 and CHECK(c, r)),
    0x1FB8F: pixels(lambda c, r: r >= ROWS // 2 and CHECK(c, r)),
    0x25CF: bitmap(DISC, 4),
    0x25CB: bitmap(RING, 4),
    0x25E4: pixels(lambda c, r: c + 0.5 < COLS * (ROWS - r - 0.5) / ROWS),
    0x25E5: pixels(lambda c, r: (COLS - 1 - c) + 0.5 < COLS * (ROWS - r - 0.5) / ROWS),
}


def glyph(px):
    pen = TTGlyphPen(None)
    for c, r in sorted(px):
        x0, y1 = c * PX, ASC - r * PX
        x1, y0 = x0 + PX, y1 - PX
        pen.moveTo((x0, y0))
        pen.lineTo((x0, y1))
        pen.lineTo((x1, y1))
        pen.lineTo((x1, y0))
        pen.closePath()
    return pen.glyph()


names = [".notdef"] + [f"u{u:04X}" for u in GLYPHS]
fb = FontBuilder(ASC + DESC - 150, isTTF=True)  # 550 units per em like Departure Mono
fb.setupGlyphOrder(names)
fb.setupCharacterMap({u: f"u{u:04X}" for u in GLYPHS})
glyphs = {".notdef": TTGlyphPen(None).glyph()}
glyphs.update({f"u{u:04X}": glyph(px) for u, px in GLYPHS.items()})
fb.setupGlyf(glyphs)
fb.setupHorizontalMetrics({n: (COLS * PX, 0) for n in names})
fb.setupHorizontalHeader(ascent=ASC, descent=-DESC)
fb.setupNameTable({"familyName": "Badline PETSCII", "styleName": "Regular"})
fb.setupOS2(sTypoAscender=ASC, sTypoDescender=-DESC, usWinAscent=ASC, usWinDescent=DESC)
fb.setupPost()
fb.save(__file__.rsplit("/", 1)[0] + "/BadlinePetscii.ttf")
