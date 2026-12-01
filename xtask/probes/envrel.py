#!/usr/bin/env python3
"""Envelope release probe generator (M6b S2, own code) - exponential counter timing.

ADSR = 0000 (rate period 9 cycles). For hold H in HOLDS, phase p = 0..8 and read
offset r in (0, 7): gate on (rate-counter phase p, see envgen.py), hold H cycles
(attack climbs past $06, where the exponential period becomes 30), gate off, wait r
cycles, then read ENV3 every 14 cycles, 256 times (page-aligned loop) -> one page per
run at BUF + 256 * (18 * h + 2 * p + (r == 7)). Decrements come at most every
9 * 30 cycles, so the two runs (7 cycles apart) pin each to one rate-counter match.
The read loop starts `LOOP_OFS` cycles after the gate-off write.

usage: envrel.py <base hex> <out.asm>
"""
import sys

BASE = int(sys.argv[1], 16)
OUT = sys.argv[2]
HOLDS = (60, 80, 100)
BUF = 0x2000

lines = []
cyc = 0


def emit(s, c):
    global cyc
    lines.append("        " + s)
    cyc += c


def delay(d):
    assert d != 1 and d >= 0
    while d > 60:
        k = min(255, (d - 16) // 5)
        emit(f"ldx #{k}", 2)
        emit("jsr dly", 5 * k + 11)
        d -= 5 * k + 13
    if d % 2 == 1:
        emit("bit $ea", 3)
        d -= 3
    for _ in range(d // 2):
        emit("nop", 2)


G = f"${BASE + 0x12:04x}"
E = f"${BASE + 0x1c:04x}"
lines += [
    "* = $0801",
    "!byte $0b,$08,$0a,$00,$9e,$32,$30,$36,$31,$00,$00,$00",
    "* = $080d",
    "        sei",
    "        lda #$7f",
    "        sta $dc0d",
    "        sta $dd0d",
    "        lda $dc0d",
    "        lda $dd0d",
    "        lda #0",
    "        sta $d011",
    f"        sta ${BASE + 0x13:04x}",
    f"        sta ${BASE + 0x14:04x}",
    f"        sta {G}",
    # let a stale rate counter run through $7FFF first (ADSR delay bug at start-up)
    "        ldy #0",
    "w0:     ldx #0",
    "w1:     dex",
    "        bne w1",
    "        dey",
    "        bne w0",
    "        jmp start",
    "!align 255, 0",
    "dly:    dex",
    "        bne dly",
    "        rts",
    # read loop: 14 cycles per read; the store page is patched into rl+4
    "rd:     ldx #0",
    "rl:     lda " + E,
    "rs:     sta $2000,x",
    "        inx",
    "        bne rl",
    "        rts",
    "start:",
]

# rd: jsr 6 + ldx 2 + 256 * 14 - 1 + rts 6; first read 2 + 4 cycles after the jsr
READ_CALL = 6 + 2 + 256 * 14 - 1 + 6
for h, hold in enumerate(HOLDS):
    for p in range(9):
        for ri, r in enumerate((0, 7)):
            cyc = 0
            page = (BUF >> 8) + 18 * h + 2 * p + ri
            lines.append(f"; hold {hold} p {p} r {r}")
            emit(f"lda #${page:02x}", 2)
            emit("sta rs+2", 4)
            delay(3000)
            emit("lda #$01", 2)
            gate_at = cyc + 3
            emit(f"sta {G}", 4)
            delay(hold - 6)
            emit("lda #$00", 2)
            emit(f"sta {G}", 4)
            delay(2 + r)
            emit("jsr rd", READ_CALL)
            delay(4000)  # rest: release reaches 0 (8 steps x 270 cycles)
            nxt = (p + (1 if ri == 1 else 0)) % 9
            pad = ((nxt - p) - cyc) % 9
            delay(pad + 18)
lines += ["        lda #$a5", "        sta $02", "        jmp *"]
open(OUT, "w").write("\n".join(lines) + "\n")
