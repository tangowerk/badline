#!/usr/bin/env python3
"""Envelope timing probe generator (M6b S2, own code).

Writes an acme source that measures ENV3 of the SID at BASE cycle by cycle around a
gate-on, ADSR = 0000 (every rate period is 9 cycles). Straight-line code with exactly
counted cycles: every experiment lasts a multiple of 9 cycles plus its phase p, so the
free-running rate counter has a known phase at each gate-on.

Experiment kinds:
  A: gate on after a long rest (envelope at 0 for thousands of cycles).
  B: short note (gate on 40 cycles), gate off, wait W cycles (release reaches 0 after
     a few rate periods), then the measured gate on - like VICE env_test's rezero.
For each kind, phase p = 0..8 and read offset r = 0..7: gate on, delay, 6 ENV3 reads
8 cycles apart -> one byte each at RESULT + 48 * (9 * kind + p) + 6 * r + j.

usage: envgen.py <base hex, e.g. d400> <out.asm> [wait_b]
"""
import sys

BASE = int(sys.argv[1], 16)
OUT = sys.argv[2]
WAIT_B = int(sys.argv[3]) if len(sys.argv) > 3 else 60
RESULT = 0xC000
SAMPLES = 6

lines = []
cyc = 0  # cycles since the experiment's reference point


def emit(s, c):
    global cyc
    lines.append("        " + s)
    cyc += c


def delay(d):
    """Exactly d cycles (d == 1 impossible). Long waits call the page-aligned `dly`
    loop (ldx #k + jsr: 5k + 13 cycles) so no branch crosses a page."""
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
    f"        sta ${BASE + 0x12:04x}",
    "        ldy #0",
    "w0:     dey",
    "        bne w0",
    "        ldx #0",
    "w1:     dex",
    "        bne w1",
    "        jmp start",
    "!align 255, 0",
    "dly:    dex",
    "        bne dly",
    "        rts",
    "start:",
]

G = f"${BASE + 0x12:04x}"
E = f"${BASE + 0x1c:04x}"
for kind in (0, 1):
    for p in range(9):
        for r in range(8):
            # Reference point: start of this experiment. Pad so that the gate-on write
            # happens at cycle (9 * m + p) relative to the previous experiment's
            # reference (cyc counts from that reference).
            cyc = 0
            lines.append(f"; kind {kind} p {p} r {r}")
            if kind == 1:
                emit("lda #$01", 2)
                emit(f"sta {G}", 4)
                delay(40)
                emit("lda #$00", 2)
                emit(f"sta {G}", 4)
                delay(WAIT_B)
            else:
                delay(4000)
            emit("lda #$01", 2)
            # the write happens in the last cycle of sta abs
            gate_at = cyc + 3
            emit(f"sta {G}", 4)
            delay(2 + r)
            for j in range(SAMPLES):
                emit(f"lda {E}", 4)
                emit(f"sta ${RESULT + 48 * (9 * kind + p) + 6 * r + j:04x}", 4)
            emit("lda #$00", 2)
            emit(f"sta {G}", 4)
            delay(3000)  # release to 0 (exp period 1: one step per 9 cycles)
            # pad: next experiment's gate-on must be p_next relative to a multiple of 9
            # from this gate-on. Next kind/p/r gate offset from its reference point is
            # gate_at again (same code shape), so pad this block to 9*m + (p_next - p).
            nxt = (p + (1 if r == 7 else 0)) % 9
            total = cyc
            want = (nxt - p) % 9
            pad = (want - total) % 9
            delay(pad + 18)
lines += ["        lda #$a5", "        sta $02", "        jmp *"]
open(OUT, "w").write("\n".join(lines) + "\n")
