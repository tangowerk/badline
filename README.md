# badline

A cycle-exact, modern C64 emulator written in Rust.

> Status: **early development (milestone M7)** – the MOS 6510 CPU, the C64 memory
> map, both CIAs and the VIC-II (incl. sprites) are done; the stock KERNAL boots to
> BASIC `READY.` headless, passes Wolfgang Lorenz's complete test suite and most of
> the in-scope VICE testprogs. The SID's digital part is in (oscillators, noise,
> envelopes, WAV output); its filter and combined waveforms are still to come. The
> 1541 drive reads and writes disks (LOAD, SAVE, FORMAT; save to a new D64/G64), and
> there is no graphical frontend.

## Goals

- **Accuracy first**: a strictly cycle-stepped core – every component is clocked
  per φ2 cycle, the CPU performs exactly one bus access per cycle.
- **Deterministic pure core library**: no I/O, no threads, fully serializable –
  the foundation for save states, rewind/time-travel debugging, run-ahead,
  rollback netplay and headless CI testing.
- **Developer & AI superpowers**: VICE-compatible monitor, a built-in MCP server,
  live VIC-II rasterline/badline visualizer.
- **Modern frontend** (later): wgpu rendering on Linux, Windows and macOS,
  stutter-free 50 Hz on 60 Hz displays, CRT/PAL shaders.

Reference model: PAL C64 breadbin (6510, VIC-II 6569R3, 6526 CIA, 6581 SID).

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
- SID 6581, digital part: oscillators with hard sync and ring modulation, 23-bit
  noise LFSR with two-phase shifting and combined-waveform writeback, ADSR
  envelopes incl. the rate-counter delay bug, OSC3/ENV3 readback, bus value; mono
  output at a host-chosen sample rate (`badline c64 --wav out.wav`); PSID/RSID tunes
  play headless (`badline sid tune.sid --wav out.wav`). Filter bypassed,
  combined waveforms approximated (AND) for now.
- 1541 (in progress): drive 6502 at an exact 1.000 MHz against the PAL clock,
  2 KiB RAM, DOS ROM, both 6522 VIAs (timers, PB7 output, handshakes), IEC bus with
  the ATN acknowledge logic; the drive is caught up lazily at `$DD00` accesses. The
  disk read electronics are modelled on the 16 MHz crystal (bit-cell timing, SYNC,
  byte ready → SO/CA1), with stepper, half tracks and density zones. Tracks are
  flux-transition lists, so writes replace exactly the arc the head passed over.
  D64 (incl. error bytes) and G64 are converted on insert:
  `badline c64 --disk game.d64 --autoload`; `--save-disk out.d64|out.g64` writes the
  disk with all changes to a new file (the original is never touched),
  `--write-protect` covers the notch. Swapping disks runs a timed light-barrier
  sequence the DOS sees as a disk change. All 48 runnable VICE `drive/` tests
  pass; motor ramps, head inertia, seeded RPM wobble and SCP flux images are in.
- Virtual drive (`--vdrive`, or `--disk <directory>`): an IEC device without a drive
  CPU, with a DOS on top of a D64/G64 image or a host directory – files (PRG/SEQ/USR,
  REL records with side sectors), channel 15 commands (N/S/R/C/V/I, P, B-R/B-W/B-A/
  B-F/B-P, U1/U2, M-R/M-W) and direct-access buffers. KERNAL LOAD/SAVE are trapped
  (instant) unless `--no-traps`. Behaviour is checked against the true-drive 1541
  running the original DOS (`tests/vdrive_vs_1541.rs`). No fast loaders (no M-E).
- VICE testprogs runner (`badline testprogs`): exit-code and screenshot tests,
  checked against a baseline of known failures; x64sc oracle tooling for state
  diffs (`cargo xtask oracle`).
- ~250 MHz on a bare CPU, ~35× PAL realtime as a full C64 at the BASIC prompt and
  ~12× in a heavy scenario (sprites, raster splits, three SID voices, 48 kHz audio;
  `badline bench --heavy`, `cargo xtask bench-vs-x64sc`) on a modern desktop.

## Build & test

```sh
cargo build --release
cargo xtask fetch      # downloads third-party test data into testdata/ (~1.1 GB)
cargo test --workspace
```

Test data is never committed; `xtask fetch` pins upstream commits and checksums.

The VICE testprogs run as part of `cargo test` (needs ROMs in `roms/`) against
`crates/badline-cli/tests/testprogs-baseline.txt`: only tests outside the baseline
run by default (`BADLINE_TESTPROGS_ALL=1` runs all, `BADLINE_TESTPROGS=<substr>`
filters). With a local x64sc (VICE ≥ 3.6) as black-box oracle:

```sh
cargo xtask oracle some.prg [--sync exit|<pc>[:hits]]   # diff regs/RAM/IO/frame vs x64sc
cargo xtask vice-suite [--all] [filter…]                # tag baseline tests x64sc fails too
```

An Ultimate 64 on the LAN serves as a second black-box oracle for the SID
(`BADLINE_U64_HOST=<ip>`, optional `BADLINE_U64_PASSWORD`):

```sh
cargo xtask u64-oracle probe.prg --dump C000:512 [--audio 2] [--profile 6581]
```

The probe PRG signals completion by writing `$A5` to `$02` (`--done ADDR=VAL`); RAM
ranges are compared against badline, the U64's audio stream (multicast) is saved as
WAV. Configuration changes are volatile and reverted after each run.

## CLI

```sh
badline roms fetch                                           # download the stock ROMs (see below)
badline c64 --type 'PRINT 6*7\n'                             # boot, type, print the text screen
badline c64 --prg hello.prg                                  # boot, load, RUN
badline run prog.bin --load '$0000' --pc '$0400' [--trace]   # bare 6510 machine
badline bench [--c64]                                        # speed vs PAL realtime
badline testprogs [filter…] [-v]                             # VICE testprogs vs baseline
badline mcp                                                  # MCP server on 127.0.0.1:6464/mcp
```

### MCP

`badline mcp` serves the [Model Context Protocol](https://modelcontextprotocol.io)
over streamable HTTP (localhost only). It runs a C64 when ROMs are available,
otherwise the bare 6510 machine. Tools: `machine_reset`, `load_file`,
`screen_text`, `screenshot`, `vic_state`, `type_text`, `keys`, `joystick`,
`lightpen`, `write_memory`, `read_memory`, `get_registers`, `set_registers`,
`step`, `run`, `breakpoints`, `disassemble`.

```sh
claude mcp add --transport http badline http://127.0.0.1:6464/mcp
```

## ROMs

badline does not ship Commodore ROMs. On request, `badline roms fetch` downloads
the original images (BASIC 901226-01, KERNAL 901227-03, character ROM 901225-01;
1541-II DOS 251968-03, original 1541 DOS 325302-01 + 901229-05) from
[zimmers.net](https://www.zimmers.net/anonftp/pub/cbm/firmware/)
and verifies them by SHA-256; you are responsible for having the right to use
them. ROM directory lookup: `--roms`/`--dir`, `$BADLINE_ROMS`, `./roms`, then the
platform data directory (e.g. `~/.local/share/badline/roms`). `badline roms
status` shows what was found; custom images of the right size (e.g. alternative
KERNALs) are accepted.

## Clean-room policy

badline is MIT/Apache-2.0 licensed and developed clean-room: it is based on
public documentation, datasheets, chip analysis and black-box comparison with
real hardware and other emulators. Source code of GPL-licensed emulators
(e.g. VICE, reSID) is not used or consulted. Please keep contributions the same.

## License

Licensed under either of [Apache License 2.0](LICENSE-APACHE) or
[MIT license](LICENSE-MIT) at your option.
