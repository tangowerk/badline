# badline

A cycle-exact, modern C64 emulator written in Rust.

> Status: **early development (milestone M1)** – the MOS 6510 CPU core is done and
> verified; the rest of the C64 (VIC-II, CIA, SID, 1541) is next. There is no
> graphical frontend yet.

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
- ~170 MHz on a bare CPU (≈170× PAL realtime) on a modern desktop.

## Build & test

```sh
cargo build --release
cargo xtask fetch      # downloads third-party test data into testdata/ (~1.1 GB)
cargo test --workspace
```

Test data is never committed; `xtask fetch` pins upstream commits and checksums.

## CLI

```sh
badline run prog.bin --load '$0000' --pc '$0400' [--trace]   # bare 6510 machine
badline bench                                                # speed vs PAL realtime
badline mcp                                                  # MCP server on 127.0.0.1:6464/mcp
```

### MCP

`badline mcp` serves the [Model Context Protocol](https://modelcontextprotocol.io)
over streamable HTTP (localhost only). Tools: `machine_reset`, `load_file`,
`write_memory`, `read_memory`, `get_registers`, `set_registers`, `step`, `run`,
`breakpoints`, `disassemble`.

```sh
claude mcp add --transport http badline http://127.0.0.1:6464/mcp
```

## ROMs

badline does not ship Commodore ROMs. The emulator will offer to download them
from well-known sources on request.

## Clean-room policy

badline is MIT/Apache-2.0 licensed and developed clean-room: it is based on
public documentation, datasheets, chip analysis and black-box comparison with
real hardware and other emulators. Source code of GPL-licensed emulators
(e.g. VICE, reSID) is not used or consulted. Please keep contributions the same.

## License

Licensed under either of [Apache License 2.0](LICENSE-APACHE) or
[MIT license](LICENSE-MIT) at your option.
