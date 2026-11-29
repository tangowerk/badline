# badline

A cycle-exact, modern C64 emulator written in Rust.

> Status: **early development (milestone M3)** – the MOS 6510 CPU, the C64 memory
> map and both CIAs are done; the stock KERNAL boots to BASIC `READY.` headless and
> passes Wolfgang Lorenz's complete test suite. VIC-II and SID are still
> placeholders, so there is no video or sound yet, and no graphical frontend.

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
  alarm, serial shift register output; keyboard matrix, joysticks, RESTORE.
- Passes all 307 programs of the
  [Lorenz C64 Emulator Test Suite 2.15](https://sourceforge.net/p/vice-emu/code/HEAD/tree/testprogs/general/Lorenz-2.15/)
  (CPU, CIA and CPU-port tests; old and new CIA variants).
- ~170 MHz on a bare CPU, ~90 MHz as a C64 with real CIAs and stub VIC/SID
  (≈90× PAL realtime) on a modern desktop.

## Build & test

```sh
cargo build --release
cargo xtask fetch      # downloads third-party test data into testdata/ (~1.1 GB)
cargo test --workspace
```

Test data is never committed; `xtask fetch` pins upstream commits and checksums.

## CLI

```sh
badline roms fetch                                           # download the stock ROMs (see below)
badline c64 --type 'PRINT 6*7\n'                             # boot, type, print the text screen
badline c64 --prg hello.prg                                  # boot, load, RUN
badline run prog.bin --load '$0000' --pc '$0400' [--trace]   # bare 6510 machine
badline bench [--c64]                                        # speed vs PAL realtime
badline mcp                                                  # MCP server on 127.0.0.1:6464/mcp
```

### MCP

`badline mcp` serves the [Model Context Protocol](https://modelcontextprotocol.io)
over streamable HTTP (localhost only). It runs a C64 when ROMs are available,
otherwise the bare 6510 machine. Tools: `machine_reset`, `load_file`,
`screen_text`, `type_text`, `write_memory`, `read_memory`, `get_registers`,
`set_registers`, `step`, `run`, `breakpoints`, `disassemble`.

```sh
claude mcp add --transport http badline http://127.0.0.1:6464/mcp
```

## ROMs

badline does not ship Commodore ROMs. On request, `badline roms fetch` downloads
the original images (BASIC 901226-01, KERNAL 901227-03, character ROM 901225-01)
from [zimmers.net](https://www.zimmers.net/anonftp/pub/cbm/firmware/computers/c64/)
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
