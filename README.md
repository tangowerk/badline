# badline

A cycle-exact, modern C64 emulator written in Rust.

> Status: **early development, tester builds until 1.0**. The CPU, memory map,
> both CIAs, the VIC-II (PAL 6569/8565, NTSC 6567R8/R56A/8562), the 1541 drive and
> the SID (6581 and 8580, with filters and analog output stages fitted to real chips)
> are cycle-exact and run real software (games, demos, fast loaders) in a desktop
> window on Linux, Windows and macOS.

## Download

Prebuilt binaries for Windows (x64, ARM64), macOS (Apple Silicon and Intel) and
Linux (x64, ARM64) are on the [releases page](https://github.com/tangowerk/badline/releases). They are
not signed:

- **macOS**: remove the quarantine flag once – `xattr -d com.apple.quarantine badline`
  – or allow the app under *System Settings → Privacy & Security*.
- **Windows**: SmartScreen may warn ("More info" → "Run anyway"); a console window
  opens next to the emulator window.
- **Linux**: install the package for your distribution – it puts badline into
  the app menu:
  - **Arch Linux**: download the `PKGBUILD` attached to each release and run
    `makepkg -si` in its folder (package `badline-bin`).
  - **Debian / Ubuntu**: `sudo apt install ./badline_<version>_amd64.deb` (`arm64`
    for ARM).
  - **Other distributions**: unpack the `.tar.gz` and start `badline` – it adds
    itself to the app menu on the first start (SYSTEM tab to remove). Needs ALSA
    (`libasound2`), udev, and Vulkan or OpenGL drivers.

Each `.zip`/`.tar.gz` archive also holds **GLITCHFALL** (`games/glitchfall/glitchfall.prg`), a fixed
shooter written for the C64 in assembler – open it in badline or on any PAL C64.
Source and notes: [games/glitchfall](games/glitchfall/README.md).

On first start badline asks for the Commodore ROMs – it can download them for you
(see [ROMs](#roms)).

**Testers**: until 1.0 every release is a tester build – [TESTING.md](TESTING.md)
explains what to check and how to send feedback (one ZIP, made in the menu).

## Goals

- **Accuracy first**: a strictly cycle-stepped core – every component is clocked
  per φ2 cycle, the CPU performs exactly one bus access per cycle.
- **Deterministic pure core library**: no I/O, no threads, fully serializable –
  the foundation for save states, rewind/time-travel debugging, run-ahead,
  rollback netplay and headless CI testing.
- **Developer & AI superpowers**: VICE-compatible monitor, a built-in MCP server,
  live VIC-II rasterline/badline visualizer.
- **Modern frontend**: wgpu rendering on Linux, Windows and macOS, smooth 50 Hz
  on 60 Hz displays (CRT/PAL shaders later).

Reference model: PAL C64 breadbin (6510, VIC-II 6569R3, 6526 CIA, 6581 SID) with
a 1541 floppy drive.

## Desktop app

```sh
badline                    # open the window (empty C64 at the BASIC prompt)
badline game.d64           # autostart a disk (.d64/.g64/.scp/.p64/.nib/.nbz), a .prg or a .sid tune
```

Files can also be dropped onto the window; zip and 7z archives are browsed like
folders (an archive with a single C64 medium starts it right away; on the command
line `game.zip/disk2.d64` picks one of several). A dropped PNG becomes a Koala
Painter picture shown on the C64 (`badline koala pic.png pic.koa|pic.prg` converts
on the command line). Programs on several disks or sides form a *disk set* when
their images sit next to each other with a disk marker in the name
(`game (disk 2).d64`, `game_side_b.g64`, `game-s2.d64`) or are listed in an `.m3u`:
when the screen asks for another disk ("INSERT DISK 2", "TURN DISK OVER") it goes
into drive 8 by itself (MACHINE → "Automatic disk change"), and the drive page has
"Next disk of the set". *Auto detection* (MACHINE, each part can be switched off)
watches what the running program uses: pad 1 moves to the joystick port it reads,
files named or marked NTSC (or PAL) start on that machine, and it suggests paddles,
a light pen, keys on the pad or a real 1541 when the program needs them (Alt+Y /
Alt+N). Everything is remembered per program – recognised by its content, so a
disk you saved a highscore to stays the same program; MEDIA → "Running" shows it
and forgets it. Nothing is looked up online. A *WiC64* (MACHINE → WiC64, or `--wic64`
on the command line) puts the WiFi module on the user port: its portal ("Start
portal"), WiC64 programs and demos load, post and chat over the host's internet
connection. The *AI agent* (Alt+E opens its panel, settings on the INPUT tab) learns
a game from your play and plays on: after Start badline records your session, and a
coach – Claude Code with your own login (`claude` installed and logged in; badline
stores no keys), or any other CLI agent as a command – studies it over badline's
MCP tools: which bytes follow the joystick, which count lives and score. In games with a
course it replays *your way* by place (a `follow` rule) and repairs the spots where
it dies with a search over held moves on copies of the game. It writes
*rules* (`fire: 1 => joy2 fire hold 2 rest 4`, conditions over RAM) that badline
runs every frame, tries variants on copies of your game in the background and
revises them every 30 s or when you chat with it. Alt+K hands control to the rules;
any key or joystick input takes it back at once (or let it take over by itself when
you stop playing). What it learned is kept per program and reused next time; MEDIA →
"Running" forgets it. `badline coach game.crt` runs the coach without a window. The
picture is
scaled sharply at the PAL pixel aspect or stretched to 4:3 (`--integer-scale`,
`--crop visible|full|window|smart`; *smart* zooms onto the screen plus whatever the
program draws into the border and follows it smoothly). CRT looks (VIDEO tab or
Alt+C): Commodore 1084S, CRT television, studio monitor (PVM) and soft – scanlines
that widen with brightness, phosphor mask, glow and a slightly curved tube; sharp
pixels stay the default. With a CRT look the tube lights up from a line at the
start and on power cycle and degausses with a hum (VIDEO → CRT power-on; a Degauss
row and a bindable hotkey are there too). badline measures the display and picks the smoothest
way to show 50 Hz frames on it: on a display running at about 100 Hz (or 50, 150 …)
the emulation locks to its VSync (each frame shown exactly twice, speed and pitch
change by well under 1 %), with working VRR/FreeSync it follows the emulation, and
otherwise Anti-Micro-Stuttering blends the frames to the display rate
(`--no-anti-stutter`). The status line shows the strategy (`lock2 99.98 Hz`,
`vrr2`, `blend`); what was measured is remembered per monitor and mode. Audio
follows the emulation speed, so there is no crackling. When a different refresh
rate or turning VRR on would help, the display setup (Alt+D) offers the change – for
fullscreen only, until badline quits, or permanently (with a Reset button). badline
only changes display settings you agreed to and puts session changes back when it
quits, also after a crash (on the next start). The interlace blender (VIDEO tab, on
by default) shows pixels that flicker between two colours every frame – interlaced
pictures such as IFLI and NUFLI, flicker sprites – as their mix, as calm as on a
CRT; everything else stays sharp.

On a fixed 100 Hz+ display locked to the emulation, **black frame insertion**
(Alt+B, VIDEO tab) shows each frame for one refresh and black for the rest –
sharper motion like a CRT, at the cost of brightness (compensated, adjustable) and
visible flicker; from 200 Hz it runs as a **rolling scan** that sweeps the picture
down like a CRT beam (experimental). By default the pitch follows a lock's small
speed change (99.98 Hz: −0.27 %); *Keep the pitch* on the AUDIO tab time-stretches
instead. Alt+T shows the display telemetry (strategy, rates, jitter, speed, audio).

**The menu** (F12, the gamepad's guide button, or the MENU tab at the top edge)
looks like a C64 screen with seven tabs: MEDIA (drives, datasette, cartridge, file
browser), MACHINE (model, SID, loading, rewind, modem), VIDEO, AUDIO, INPUT
(joysticks, keyboard, hotkeys), STATES and SYSTEM (system check, updates). One row
per setting, a help line explains the chosen row. Keyboard: arrows, RETURN, ESC
(back), TAB (next tab), DEL (more); gamepad: stick/D-pad, A, B, X, LB/RB for tabs;
mouse: click a row or its `< >`, right click for more, click the border to go
back. Picture settings fade the menu out for a moment so you see the change.

| Key | Action |
|---|---|
| F12 | menu: MEDIA, MACHINE, VIDEO, AUDIO, INPUT, STATES, SYSTEM (gamepad: guide button) |
| F11 | fullscreen |
| F10 | warp (also used automatically while autostarting) |
| F9 | swap joystick ports (while a program runs: for that program, remembered) |
| Ctrl+F12 / Ctrl+Shift+F12 | reset / power cycle |
| Ctrl+F11 | screenshot (PNG into `Pictures/badline`, folder set on the VIDEO tab) |
| Pause / Alt+P | pause / resume (a paused emulator uses next to no CPU) |
| Shift+Insert | type the clipboard text (letter case follows the C64's character set) |
| Alt+F11 / Alt+F12 | picture area (zoom the border away) / colour palette (Colodore, Pepto) |
| Alt+D / Alt+B / Alt+T | display setup / black frame insertion / display telemetry |
| Alt+S / Alt+L | save a state (a new entry each time) / load the newest |
| Alt+1 … Alt+9 | load the newest … ninth newest state |
| Alt+PageUp / Alt+PageDown / Alt+M | volume up / down / sound on-off |
| Alt+R | rip graphics and music of the running program (see below) |
| Alt+V | video recording start / stop (MP4) |
| Alt+Shift+V | save the last 30 s as MP4 (instant replay) |
| Alt+H | sprite hitboxes on / off |
| Alt+O | SID oscilloscope: the three voices and the mix as traces over the picture |
| Alt+I | inspector: debugger, memory, graphics, cheats |
| Alt+Z | freeze button of the cartridge (Action/Retro Replay, Final Cartridge III) |
| Alt+Y / Alt+N | accept / decline a suggestion of the auto detection |
| Alt+← (hold) | rewind: step back through the last 30 seconds, release to play on from there |

Saved states keep the whole machine with its disks, cartridge and tape; loading one
never writes to your image files by itself (changed disks go through the usual
save prompt). On quit badline saves the machine and continues there at the next
start without a file – a power cycle starts fresh; switch it off on the MACHINE tab.
The STATES tab (F12) lists all saved states with a picture, program, date, play
time and note; RETURN (or a click) loads one, DEL (right click, pad X) offers note,
export and delete.
States live in `~/.local/share/badline/states` (Windows/macOS: next to the config).

**Rewind and run-ahead** (MACHINE tab): badline keeps a copy of the machine five
times a second for the last 30 seconds (5-300 s, about 40 MB for 30 s); hold Alt+←
to go back – the picture steps back at five times play speed – and let go to play on
from there. Run-ahead (off by default, 1-4 frames) shows the picture that many
frames ahead of the machine, so games that react a frame or two late to the
joystick feel immediate; it costs one extra emulated frame per run-ahead frame and
pauses itself in warp and while a program loads. Too many frames make the picture
jump on input – one or two are usually right.

**Video recording** (Alt+V or VIDEO → Record video): an MP4 (H.264 video, AAC
sound) of the picture area into the screenshot folder, named after the program.
The C64 pixels stay sharp – scaled by a whole number to about 1080 lines (visible
area: 1536×1088) – at the C64's own frame rate (50.125 fps PAL, 59.83 NTSC), with
the sound exactly in sync over any length. Warp stretches are left out; the menu,
OSD and CRT look are not recorded. A red `● REC` badge shows the running time.
On the command line: `badline c64 … --cycles N --video out.mp4`.

**Instant replay** (Alt+Shift+V or VIDEO → Save instant replay): badline keeps
the last 30 seconds of play (15 s to 2 min or off in the VIDEO tab, a few MB of
memory), so a great moment or a bug can still be saved after it happened – as an
MP4 like the recording, or as an animated GIF without sound at twice the C64 size.

**Asset ripper** (Alt+R or the VIDEO tab): badline watches the next 10 seconds of
the running program on a copy of the machine – the emulation keeps going – and
saves what it shows and plays into a `rip-<program>-NNNN` folder next to the
screenshots: character sets (PNG sheet + PRG), bitmaps (PNG + Koala `.koa` or a
hires PRG), sprite shapes (sheet PNG + raw 64-byte blocks) and the music as a PSID
tune (`music.sid`). The music is found by following the program's calls into the
routine that writes the SID each frame; the tune starts where the program was, with
the player's zero page, SID registers and timer put back. Digi players and players
that run inside the interrupt handler without a subroutine can't be ripped this way
(`summary.txt` says why).

All hotkeys can be rebound in INPUT → Hotkeys, to other keys or to gamepad buttons
(the guide button opens the menu by default).

- **Keyboard**: *symbolic* (default) – types what your host layout prints, so `"`
  is `"` on German and US keyboards alike; *positional* – keys by position;
  *Keyrah* – for real C64 keyboards on a Keyrah V2 adapter. Any PC key can be
  put on another C64 key per mode in INPUT → Keyboard mapping (click the C64 key on the
  keyboard picture, press the PC key).
- **Joysticks**: gamepads (gilrs) and the numpad. Each pad model has its own
  mapping in INPUT → Pad n: d-pad and left stick (8 directions, adjustable dead
  zone) move; buttons can be fire, jump (= up), autofire (adjustable rate), 2nd/3rd
  fire on the POT lines (two-button joysticks) or a C64 key (SPACE, RETURN,
  RUN/STOP, F1-F7, Y/N, 1-4 …); a live test shows what the C64 gets. Standard: A
  fire, B jump, X autofire, Y SPACE.
- **Tester feedback** (until 1.0): SYSTEM → Feedback collects topics (what happened,
  what you expected, a picture of the C64 screen, the running program) and crash
  reports; *Make the package* writes one ZIP with them and a system report (version,
  OS, graphics, display measurements, settings without folder names) into the
  screenshot folder. Nothing is sent automatically – send the ZIP yourself.
- **Mouse and paddles**: with a 1351 mouse or paddles in a control port (INPUT
  tab), a click into the picture captures the host mouse; middle click or Alt+G
  releases it.
- **Light pen and light gun**: INPUT tab → "Light pen / gun" puts a light pen
  (button on Up or Left, Datel, Inkwell) or a light gun (Magnum Light Phaser, Stack
  Light Rifle) into port 1, aimed with the mouse pointer – it hits the C64 pixel
  under the pointer, also on a curved CRT look, without calibration. Left button =
  button or trigger, right = the Inkwell's second button; on a touch screen a
  finger on the picture aims and presses.
- **Drives #8/#9**: true 1541, virtual drive (image or host folder) or off; insert,
  eject, write protect, directory listing with LOAD+RUN by RETURN or a click. Changes to
  a disk are never written behind your back – on eject or quit badline asks
  whether to save them to the image (D64, or a G64 beside it).
- **Status line**: drive LEDs and track, joystick ports, keyboard mode, speed, FPS.
- **Layer effects**: VIDEO → "Layer effects" gives border, background, text and
  graphics, and sprites their own brightness and colour – the VIC-II knows where
  every pixel comes from. Presets (dim the border, spotlight on sprites, colour only
  for sprites, focus on text) or your own values.
- **Themes**: SYSTEM → Theme colours the menu, notices and status line – C64 (the
  machine's own blue), Cyberpunk, Pin-up or Matte Black; switches at once.
- Settings live in `config.toml` (`~/.config/badline/`, `~/Library/Application
  Support/badline/` or `%APPDATA%\badline\`).

## Current state

- 6510 CPU as a per-cycle state machine, including all undocumented opcodes,
  NMOS decimal mode, IRQ/NMI timing quirks (CLI/SEI latency, branch delay,
  NMI hijacking BRK) and RDY stalls.
- Passes all 2,560,000 [SingleStepTests 6502](https://github.com/SingleStepTests/65x02)
  cases (registers, memory **and** per-cycle bus trace) and Klaus Dormann's
  6502 functional test.
- C64 memory map: 6510 I/O port ($00/$01), PLA banking for all 32
  LORAM/HIRAM/CHAREN/GAME/EXROM modes (incl. Ultimax), 4-bit color RAM, I/O
  mirrors, open bus.
- CIA 6526 (old) and 6526A/8521 (new), selectable: cycle-exact timers incl.
  cascading, one-shot and PB6/PB7 output, ICR/IRQ/NMI timing, TOD clock with
  alarm, serial shift register output; keyboard matrix, joysticks, RESTORE,
  light pen (port 1, button on Up/Left, brightness gate).
- Passes all 307 programs of the
  [Lorenz C64 Emulator Test Suite 2.15](https://sourceforge.net/p/vice-emu/code/HEAD/tree/testprogs/general/Lorenz-2.15/)
  (CPU, CIA and CPU-port tests; old and new CIA variants).
- VIC-II 6569: cycle-stepped φ1/φ2 accesses, bad lines and BA/RDY stalls, all
  graphics modes incl. invalid ones, border flip-flops, sprites with priorities,
  expansion, crunch and collisions; raw 504×312 framebuffer, PNG screenshots.
- VIC-II 8565 (C64C, `--vic 8565`, GUI MACHINE tab, MCP `machine_reset vic`): grey
  dot on every color register write, light pen latch one X unit earlier; the early
  8565 without grey dot (`--vic 8565early`, preset `c64c-early`). Sprite multicolor
  switches in the middle of a sprite follow the real chips (6569 and 8565 differ).
  The 8565's graphics mode-split timing is not modelled yet.
- SID 6581 or 8580 (`--sid`), digital part: oscillators with hard sync and ring
  modulation, combined waveforms from tables measured on a real 6581 and 8580
  (incl. how they settle over time), 23-bit noise LFSR with two-phase shifting and
  combined-waveform writeback, ADSR envelopes incl. the rate-counter delay bug,
  OSC3/ENV3 readback, bus value; mono output at a host-chosen sample rate
  (`badline c64 --wav out.wav`); PSID/RSID tunes play headless
  (`badline sid tune.sid --wav out.wav`). 6581 filter: a state-variable filter
  whose cutoff curve, resonance and output levels are fitted to measurements of a
  real 6581 (linear part; distortion follows). The 8580 filter is still bypassed.
- 1541: drive 6502 at an exact 1.000 MHz against the PAL clock,
  2 KiB RAM, DOS ROM, both 6522 VIAs (timers, PB7 output, handshakes), IEC bus with
  the ATN acknowledge logic; the drive is caught up lazily at `$DD00` accesses. The
  disk read electronics are modelled on the 16 MHz crystal (bit-cell timing, SYNC,
  byte ready → SO/CA1), with stepper, half tracks and density zones. Tracks are
  flux-transition lists, so writes replace exactly the arc the head passed over.
  D64 (incl. error bytes) and G64 are converted on insert:
  `badline c64 --disk game.d64 --autoload`; `--save-disk out.d64|out.g64` writes the
  disk with all changes to a new file (the original is never touched),
  `--write-protect` covers the notch. Swapping disks runs a timed light-barrier
  sequence the DOS sees as a disk change. Motor ramps, head inertia, seeded RPM
  wobble, SCP and P64 flux images are in. NIB/NBZ raw track dumps (nibtools) load
  too and can be written back as NIB/NBZ; protected originals such as V-Max,
  Cyan, Radwar or weak-bit titles boot from them. All runnable VICE `drive/` tests pass,
  with the 1541-II and the original 1541 DOS; fast loaders (Krill, Spindle,
  Bitfire, Sparkle, …) load demos as on x64sc. An idle drive is fast-forwarded
  exactly (bit-identical), so an attached 1541 costs almost nothing.
- Virtual drive (`--vdrive`, or `--disk <directory>`): an IEC device without a drive
  CPU, with a DOS on top of a D64/G64 image or a host directory – files (PRG/SEQ/USR,
  REL records with side sectors), channel 15 commands (N/S/R/C/V/I, P, B-R/B-W/B-A/
  B-F/B-P, U1/U2, M-R/M-W) and direct-access buffers. KERNAL LOAD/SAVE are trapped
  (instant) unless `--no-traps`. Behaves like a real 1541 running the original
  DOS. No fast loaders (no M-E).
- Cartridges (CRT): normal 8K/16K/Ultimax, Ocean, Magic Desk, C64GS, Dinamic, Fun
  Play, Super Games, Simons' BASIC, Epyx FastLoad, EasyFlash (flash with write-back
  `--save-cart`, own EasyAPI driver), Retro/Nordic Replay, Action Replay and Final
  Cartridge III – the freeze button is Alt+Z (also in the cartridge's menu page and
  MCP `cart freeze=true`); T64 archives are injected like PRGs.
- Datasette: TAP v0-v2 played pulse-exact into CIA1 FLAG (turbo loaders work),
  recording, motor ramps and seeded wow & flutter:
  `badline c64 --tap game.tap --autoload`, `--save-tap out.tap`.
- Modem: on the user port (RS-232, 300-2400 baud, KERNAL `OPEN 2,2` and terminal
  programs; the rate follows the program's `AT`) or as a SwiftLink cartridge (6551
  ACIA at $DE00/$DF00, up to 38400 baud). Hayes commands; `ATDT host:port` calls a
  telnet BBS (phone book on the MACHINE tab: `ATDT 1` dials entry 1), with dial
  and handshake sounds. `badline c64 --modem userport …`, MCP tool `modem`.
  MACHINE tab → "Start terminal" runs badline's own PETSCII terminal (phone book
  of popular PETSCII BBSes, RETURN dials, F1 hangs up) on the SwiftLink.
- Savestates (`.bls`): the whole machine incl. ROMs, drives with their disks,
  cartridge flash and tape in one lz4-compressed file; saving never changes the run
  and a resumed state continues bit-identically.
  `badline c64 … --cycles N --save-state s.bls`, later
  `badline c64 --load-state s.bls --cycles M`.
- Passes 1064 of 1107 runnable VICE testprogs (several of the rest fail on VICE
  itself).
- ~250 MHz on a bare CPU, ~33× PAL realtime as a full C64 at the BASIC prompt and
  ~20× in a heavy scenario (sprites, raster splits, three SID voices, 48 kHz audio)
  on a modern desktop.

## Build

```sh
cargo build --release  # Linux needs libasound2-dev and libudev-dev
cargo build --release -p badline-cli --no-default-features   # headless, no GUI deps
```

## CLI

```sh
badline [file]                                               # desktop app (see above)
badline roms fetch                                           # download the stock ROMs (see below)
badline c64 --type 'PRINT 6*7\n'                             # boot, type, print the text screen
badline c64 --prg hello.prg --screenshot out.png             # boot, load, RUN, save a PNG
badline c64 --disk game.d64 --autoload                       # true 1541, LOAD"*",8,1 + RUN
badline c64 --disk ./folder --type 'LOAD"$",8\n'             # virtual drive on a host folder
badline c64 --cart game.crt --cycles 50000000 --save-state s.bls  # run a cartridge, save a state
badline c64 --load-state s.bls --cycles 1000000 --screenshot out.png  # resume it
badline sid tune.sid --song 2 --seconds 60 --wav out.wav     # play a SID tune headless
badline c64 --disk demo.d64 --autoload --cycles 30000000 --rip out/  # rip graphics + music
badline c64 --disk demo.d64 --autoload --cycles 30000000 --video demo.mp4  # record a video
badline c64 --disk game.d64 --autoload --cycles 90000000 --save-snapshot-crt game.crt  # running program as a startable EasyFlash cartridge
badline c64 --prg game.prg --cycles 9000000 --layers lay.png  # which layer each pixel is (border, background, foreground, sprite n)
badline run prog.bin --load '$0000' --pc '$0400' [--trace]   # bare 6510 machine
badline bench [--c64|--heavy]                               # speed vs PAL realtime
badline dashboard                                            # run the test suites, HTML report in target/dashboard
badline hashtest my.txt [--update]                           # frame-hash tests: name | file | cycle | hash
badline mcp                                                  # MCP server on 127.0.0.1:6464/mcp
badline --mcp [ADDR]                                         # window + MCP on its machine
badline monitor [file] [--listen ADDR] [--warp]              # remote monitor for IDEs (VICE protocol), headless
badline --binmon [ADDR] [file]                               # window + remote monitor (default 127.0.0.1:6502)
```

### MCP

`badline mcp` serves the [Model Context Protocol](https://modelcontextprotocol.io)
over streamable HTTP (localhost only). It runs a C64 when ROMs are available,
otherwise the bare 6510 machine. Tools: `machine_reset`, `load_file` (PRG, disk
images, CRT, T64, TAP, SID tunes), `screen_text`, `screenshot`, `vic_state`,
`sid_state`, `audio`, `rip` (asset ripper), `frame_hash`, `hashtest` (frame-hash
specs on machines of their own), `disk`, `cart`, `tape`, `state`
(savestates to files or named in-memory slots), `type_text`, `keys`, `joystick`, `port_device`, `lightpen`,
`write_memory`, `read_memory` (also drive RAM), `get_registers`, `set_registers`,
`step`, `run`, `breakpoints`, `disassemble`, `debug` (watchpoints on reads/writes,
raster-line breakpoints, conditions like `A == $20 && [$D012] > 100`, step
into/over/out, execution history), `agent` (the AI agent: record a session, study
it, rules, practice on copies, memory per game).

`badline --mcp` opens the window and serves the same tools on the running machine
(plus `display`: the display telemetry); a tool call pauses the emulation while it
runs.

```sh
claude mcp add --transport http badline http://127.0.0.1:6464/mcp
```

### Remote monitor for IDEs

`badline --binmon` (window) and `badline monitor` (headless) speak VICE's binary
monitor protocol, so debuggers and IDEs made for VICE attach to badline unchanged
(VS64, C64 Studio, IceBroLite, the cc65 VS Code debugger, …): point them at
`127.0.0.1:6502` instead of starting x64sc. Checkpoints on execution, loads and
stores (with conditions), stepping, step over/out, CPU history, memory and
registers of the C64 and the drives' RAM, screen and palette, keyboard feed,
joystick, autostart, savestates (badline's own format) and reset work as in VICE.
A checkpoint at a program's first instruction stops it right after an autostart.

## ROMs

badline does not ship Commodore ROMs. On request, `badline roms fetch` downloads
the original images (BASIC 901226-01, KERNAL 901227-03, character ROM 901225-01;
1541-II DOS 251968-03, original 1541 DOS 325302-01 + 901229-05) from
[zimmers.net](https://www.zimmers.net/anonftp/pub/cbm/firmware/)
and verifies them by SHA-256; you are responsible for having the right to use
them. ROM directory lookup: `--roms`/`--dir`, `$BADLINE_ROMS`, `./roms`, then the
platform data directory (e.g. `~/.local/share/badline/roms`). `badline roms
status` shows what was found; custom images of the right size (e.g. alternative
KERNALs) are accepted. The desktop app shows a ROM dialog when images are
missing: download them, or pick a folder that contains them.

## Clean-room policy

badline is MIT/Apache-2.0 licensed and developed clean-room: it is based on
public documentation, datasheets, chip analysis and black-box comparison with
real hardware and other emulators. Source code of GPL-licensed emulators
(e.g. VICE, reSID) is not used or consulted. Please keep contributions the same.

badline is developed with AI coding assistance under human direction: the code is
written with an AI coding agent, while design decisions, measurements on real
hardware and the acceptance of every change stay with the maintainer. The
clean-room rules above apply to the agent just the same.

What keeps this honest is a strict test regime – a change counts as done only
when the evidence says so:

- **Reference suites on every change**: all 2.56 million SingleStepTests CPU
  cases with per-cycle bus traces, Dormann, the complete Lorenz suite and the
  VICE testprogs (results compared against real-hardware tables where the tests
  embed them).
- **Black-box oracles**: the same program on badline and on another emulator,
  stopped at the same instruction, comparing registers, RAM, chip state and frames
  pixel by pixel; sweeps of small probe programs pin down timing rules one cycle
  at a time.
- **Measurements on real chips**: SID waveforms, noise, envelopes, filter curves
  and output levels are fitted to recordings of real 6581 and 8580 chips –
  oscillator read-back sweeps, noise sweeps fitted per filter setting, lock-in
  measurements of DC and DAC levels.
- **Differential tests**: the true-drive 1541 serves as the oracle for the
  virtual drive; every fast path (lazy chip clocking, drive fast-forward,
  run-ahead disk mechanics, batched rendering) is checked against plain per-cycle
  ticking, and those checks are themselves verified by deliberately breaking the
  code.
- **Bit-identity hashes**: performance work must leave audio, frames and RAM of a
  long benchmark run bit for bit unchanged.
- **Smoke tests with real software**: fast-loader demos, tape turbo loaders,
  cartridges, NTSC demos and copy-protected disk originals run headless against
  reference frames (frame-hash specs, `badline hashtest`).
- **Test dashboard**: `badline dashboard` runs the testprogs and every frame-hash
  spec and writes one HTML page – regressions with screenshot diffs (or last good |
  now), tests that started passing, all results per suite and the trend over
  earlier runs; it exits with an error on any regression.

## License

Licensed under either of [Apache License 2.0](LICENSE-APACHE) or
[MIT license](LICENSE-MIT) at your option.

The program contains third-party open-source components (Rust crates, the
OpenH264 video encoder by Cisco, the fonts Press Start 2P and Departure Mono).
Their licenses are listed in [THIRD-PARTY-LICENSES.txt](THIRD-PARTY-LICENSES.txt),
which the release archives and packages ship; in badline see **SYSTEM →
Licenses** or run `badline licenses`.
