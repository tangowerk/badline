# GLITCHFALL

A fixed shooter for the Commodore 64 (PAL), written in 6502 assembler for
badline. It runs on any PAL C64 or emulator: load `glitchfall.prg` with
`LOAD"GLITCHFALL",8,1` and `RUN`, or open it in badline (it autostarts).

## Playing

Joystick in port 2. Fire on the title screen starts a game.

- A formation of corrupted sprites swarms in wave by wave and settles at the
  top of the screen. From there they break off and dive at your ship, alone
  or with escorts, and fire on the way down.
- Wardens (top row) take two hits. Now and then a shot-down warden drops a
  power chip: catch it and your ship fires two shots at once until you lose
  it.
- Waves 3, 7, 11, … are bonus rounds: the enemies only fly through and
  never shoot. Shoot all of them for a bonus.
- Extra ships at 30 000 points and every 70 000 after that.

## What is in it

- Sprite multiplexer: 32 virtual sprites (ship, 4 shots, 8 enemy shots, 12
  flying enemies, 7 effects) on 8 hardware sprites, sorted per frame and
  double-buffered so the IRQ never shows a half-built list.
- The docked formation is drawn in multicolour chars and sways with the
  hardware scroll register; an enemy that leaves its slot becomes a sprite
  whose "up" frame matches the chars pixel for pixel.
- Three-layer char starfield that keeps still while the playfield scrolls
  sideways and hides behind anything it would cover.
- Title screen with a raster-timed colour logo (unrolled per-line writes,
  bad lines included), "glitch" bursts, a figure-eight sprite dance and a
  scroller with a copper bar.
- Own five-channel music and sound effects player (song on three voices,
  effects borrowing voices 2 and 3), filter sweeps and hard restart.
- Frame catch-up: game logic keeps the pace of 50 Hz even when one frame
  overruns.

## Building

Needs [acme](https://sourceforge.net/projects/acmecrossass/) and, only when
changing graphics or music, Python 3:

    python3 tools/gen.py      # gen/*.bin, gen/tables.asm (graphics, tables)
    python3 tools/music.py    # gen/music.asm (songs, effects)
    acme src/main.asm         # → glitchfall.prg

Memory: code and data from $0801, variables after the code, VIC bank 3
($C000 game screen, $C400 title screen, $C800 game charset, $D000 title
charset under I/O, $E000 sprites). KERNAL and BASIC are banked out ($01 =
$35); a reset is the only way back.

## Licence

MIT, see `LICENSE`. All code, graphics, music and sound are original.
