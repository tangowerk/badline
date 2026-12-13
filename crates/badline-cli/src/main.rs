//! `badline` – desktop emulator (no subcommand), headless runner, benchmark and MCP
//! server.

use badline_cli::{roms, screenshot, util};

use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Instant;

use badline_core::PAL_CPU_HZ;
use badline_core::c64::C64;
use badline_core::c64::input::PotDevice;
use badline_core::c64::sid::{Board, SidModel};
use badline_core::c64::vic::VicModel;
use badline_core::drive::MechConfig;
use badline_core::machine::BareMachine;
use clap::{Parser, Subcommand};

#[derive(Parser)]
#[command(
    name = "badline",
    version,
    about = "badline – cycle-exact C64 emulator",
    args_conflicts_with_subcommands = true
)]
struct Cli {
    #[command(subcommand)]
    cmd: Option<Cmd>,
    /// Without a subcommand: open the emulator window and autostart this file
    /// (.prg, .d64/.g64/.scp/.p64/.nib/.nbz, .sid).
    file: Option<PathBuf>,
    #[command(flatten)]
    gui: GuiArgs,
}

/// Options of the emulator window (no subcommand).
#[derive(clap::Args)]
struct GuiArgs {
    #[arg(long)]
    roms: Option<PathBuf>,
    /// Picture region: visible (384×272, NTSC 384×247), full (whole frame), window
    /// (320×200) or smart (screen plus used border, GUI only);
    /// default from the config (visible).
    #[arg(long)]
    crop: Option<String>,
    /// Machine preset for this session: c64 (PAL), c64c, c64c-early, ntsc, ntsc-old
    /// or c64c-ntsc; default from the config (Machine page).
    #[arg(long = "machine", visible_alias = "vic")]
    machine: Option<String>,
    /// Switch Anti-Micro-Stuttering off: show each frame as is instead of blending
    /// 50 Hz frames to the display rate.
    #[arg(long, alias = "no-blend")]
    no_anti_stutter: bool,
    /// Scale by whole numbers only.
    #[arg(long)]
    integer_scale: bool,
    /// Serve MCP on the running machine (all machine tools plus `display`
    /// telemetry); default address 127.0.0.1:6464, another one as --mcp=ADDR (a
    /// separate word after --mcp is the file to start).
    #[arg(long, value_name = "ADDR", num_args = 0..=1, require_equals = true, default_missing_value = "127.0.0.1:6464")]
    mcp: Option<String>,
    /// Remote monitor for IDEs (VICE binary monitor protocol) on the running
    /// machine; default address 127.0.0.1:6502, another one as --binmon=ADDR.
    #[arg(long, value_name = "ADDR", num_args = 0..=1, require_equals = true, default_missing_value = badline_cli::binmon::DEFAULT_LISTEN)]
    binmon: Option<String>,
    /// Use this config file instead of the usual one.
    #[arg(long, value_name = "FILE")]
    config: Option<PathBuf>,
    /// Never write the config file (settings changed in the menu last until quit).
    #[arg(long)]
    no_save_config: bool,
    /// Demo/kiosk mode for recordings and shows: no system-check card or start hints,
    /// no display-strategy notices, home folder shown as ~, config not written.
    #[arg(long)]
    demo: bool,
}

// Parsed once at start-up: variant size does not matter.
#[allow(clippy::large_enum_variant)]
#[derive(Subcommand)]
enum Cmd {
    /// Run a binary on the bare 6510 test machine (flat 64 KiB RAM).
    Run {
        file: String,
        /// Load address (default: PRG header, else $0000).
        #[arg(long, value_parser = util::parse_addr)]
        load: Option<u16>,
        /// Start PC (default: load address).
        #[arg(long, value_parser = util::parse_addr)]
        pc: Option<u16>,
        #[arg(long, default_value_t = 100_000_000)]
        max_cycles: u64,
        /// Print every executed instruction.
        #[arg(long)]
        trace: bool,
    },
    /// Boot a C64 (stock ROMs), optionally load a PRG and type text; print the screen.
    C64 {
        /// PRG (or T64 archive, see --t64-entry) to load after boot (BASIC programs
        /// are started with RUN).
        #[arg(long)]
        prg: Option<String>,
        /// Entry of a T64 given with --prg (0-based).
        #[arg(long, default_value_t = 0)]
        t64_entry: usize,
        /// Cartridge (.crt) plugged in at power-on; the machine then runs the
        /// cartridge instead of waiting for READY.
        #[arg(long)]
        cart: Option<PathBuf>,
        /// Text to type after boot (and after loading); `\n` = RETURN.
        #[arg(long = "type")]
        text: Option<String>,
        /// Cycles to run after the last input (default ≈ 1 s PAL).
        #[arg(long, default_value_t = 1_000_000)]
        cycles: u64,
        /// Write a PNG of the last complete frame.
        #[arg(long)]
        screenshot: Option<PathBuf>,
        /// Write a PNG of the frame's layers (#133: background dark, foreground white,
        /// border grey, each sprite its own colour). Runs two more frames with the
        /// layer map on; `--screenshot` then shows that same frame.
        #[arg(long)]
        layers: Option<PathBuf>,
        /// Screenshot region: visible (384×272), full (504×312 raw) or window (320×200).
        #[arg(long, default_value = "visible")]
        crop: String,
        /// Integer screenshot scale.
        #[arg(long, default_value_t = 2)]
        scale: usize,
        #[arg(long)]
        roms: Option<PathBuf>,
        /// SID chip: 6581 (default) or 8580.
        #[arg(long, default_value = "6581", value_parser = parse_sid)]
        sid: SidModel,
        /// Machine preset: c64 (PAL 6569, default), c64c (PAL 8565), c64c-early (8565
        /// without grey dot), ntsc (6567R8), ntsc-old (6567R56A) or c64c-ntsc (8562) –
        /// sets VIC-II, clock and mains frequency. `--vic` takes the same names or a
        /// chip number.
        #[arg(long = "machine", visible_alias = "vic", default_value = "c64", value_parser = parse_vic)]
        vic: VicModel,
        /// Board audio output stage: auto (6581 → 250407, 8580 → 250469), 250407,
        /// 250469 or off (chip output, AC coupled only).
        #[arg(long, default_value = "auto", value_parser = parse_board)]
        board: Board,
        /// 8580 digi boost (mixer DC hardware mod: $D418 digis audible).
        #[arg(long)]
        digiboost: bool,
        /// Second SID chip: address ($D420-$D7E0 or $DE00-$DFE0, steps of $20) and
        /// optionally its model, e.g. `d420` or `d500:8580` (default: same as --sid).
        /// The WAV is the mono sum of all chips.
        #[arg(long, value_parser = parse_extra_sid)]
        sid2: Option<(u16, Option<SidModel>)>,
        /// Third SID chip, like --sid2.
        #[arg(long, value_parser = parse_extra_sid, requires = "sid2")]
        sid3: Option<(u16, Option<SidModel>)>,
        /// Device in control port 1 / 2 besides the joystick: none, paddles (both at
        /// 128), mouse (1351) or koala (pen centred).
        #[arg(long, default_value = "none", value_parser = parse_port_device)]
        port1: PotDevice,
        #[arg(long, default_value = "none", value_parser = parse_port_device)]
        port2: PotDevice,
        /// Record the SID output of the final run (after load/typing) as a mono WAV.
        #[arg(long)]
        wav: Option<PathBuf>,
        /// Sample rate for --wav.
        #[arg(long, default_value_t = 48_000)]
        rate: u32,
        /// Record the final run (after load/typing) as an MP4 video (H.264 + AAC):
        /// the --crop region, sharply scaled to about 1080 lines.
        #[arg(long)]
        video: Option<PathBuf>,
        /// Disk image (.d64/.g64/.scp/.p64/.nib/.nbz) to insert; attaches a true-drive 1541. A
        /// directory attaches a virtual drive on it (PRG/SEQ/USR files, writes go back).
        #[arg(long)]
        disk: Option<PathBuf>,
        /// Use a virtual drive (IEC byte level, DOS simulated) instead of a true 1541;
        /// no fast loaders. KERNAL LOAD/SAVE are trapped (instant) unless --no-traps.
        #[arg(long)]
        vdrive: bool,
        /// Virtual drive without KERNAL traps (LOAD/SAVE over the serial bus).
        #[arg(long)]
        no_traps: bool,
        /// Device number of the drive (8 or 9); given alone it attaches an empty drive.
        #[arg(long)]
        drive: Option<u8>,
        /// Type LOAD"*",8,1 and RUN after boot (needs --disk).
        #[arg(long)]
        autoload: bool,
        /// DOS ROM: ii (1541-II, default), original (1541), or a parallel-cable speeder:
        /// dolphindos / speeddos (their KERNAL too, cable to this drive – `roms fetch`).
        #[arg(long, default_value = "ii")]
        dos: String,
        /// Plug the user-port parallel cable into the true drive (parallel copiers
        /// like Burst Nibbler with the stock ROMs; the speeders plug it in themselves).
        #[arg(long)]
        parallel: bool,
        /// Insert the disk write-protected (notch covered).
        #[arg(long)]
        write_protect: bool,
        /// After the run, save the disk (with everything written to it) to this new
        /// file; .d64 if every sector decodes cleanly, .g64 always works, .scp/.p64 keep
        /// the exact flux, .nib/.nbz store raw track reads.
        #[arg(long)]
        save_disk: Option<PathBuf>,
        /// After the run, save the cartridge (EasyFlash / Retro Replay flash contents)
        /// as a CRT to this file; it may be the inserted image to write changes back.
        #[arg(long)]
        save_cart: Option<PathBuf>,
        /// Drive spindle speed in RPM (real drives: 297-303).
        #[arg(long, default_value_t = 300.0)]
        rpm: f64,
        /// Reproducible drive mechanics: no speed wobble, no read noise.
        #[arg(long)]
        ideal_drive: bool,
        /// Seed for the drive's speed wobble and read noise.
        #[arg(long, default_value_t = 0x1541)]
        drive_seed: u64,
        /// Tape image (.tap) in the datasette; with --autoload (and no --disk) it is
        /// loaded with LOAD + PLAY (turbo loaders included).
        #[arg(long)]
        tap: Option<PathBuf>,
        /// Reproducible datasette: no motor ramps, no wow & flutter.
        #[arg(long)]
        ideal_tape: bool,
        /// After the run, save the tape (with everything recorded) as TAP v1.
        #[arg(long)]
        save_tap: Option<PathBuf>,
        /// Modem (#77): userport, swiftlink ($DE00) or swiftlink-df; ATDT host:port
        /// opens a TCP (telnet) connection while the run lasts.
        #[arg(long, value_parser = ["userport", "swiftlink", "swiftlink-df"])]
        modem: Option<String>,
        /// WiC64 on the user port (#61): programs reach the network over HTTP/TCP
        /// while the run lasts (the emulation waits for each network answer).
        #[arg(long, conflicts_with = "modem")]
        wic64: bool,
        /// Resume from a savestate (.bls) instead of booting: the state holds the whole
        /// machine incl. ROMs, disks, cartridge and tape, so the machine setup options
        /// are refused. --prg/--type/--cycles and the --save-* options work as usual
        /// (--drive picks the device for --save-disk).
        #[arg(long, conflicts_with_all = [
            "cart", "roms", "sid", "vic", "board", "digiboost", "sid2", "sid3", "port1", "port2", "disk",
            "vdrive", "no_traps", "autoload", "dos", "write_protect", "rpm", "ideal_drive",
            "drive_seed", "tap", "ideal_tape",
        ])]
        load_state: Option<PathBuf>,
        /// After the run (before the other --save-* files are written), save the whole
        /// machine as a savestate (.bls); resume it with --load-state.
        #[arg(long)]
        save_state: Option<PathBuf>,
        /// After the run, save memory, chips and CPU as a startable EasyFlash
        /// cartridge (.crt) that continues the program on any C64 (#58).
        #[arg(long)]
        save_snapshot_crt: Option<PathBuf>,
        /// After the run, save the same snapshot as a program (.prg, LOAD + RUN)
        /// that restores memory, chips and CPU and continues (#58).
        #[arg(long)]
        save_snapshot_prg: Option<PathBuf>,
        /// After the run, watch the machine for --rip-frames more frames and rip what
        /// it shows and plays into this directory: character sets, bitmaps (Koala /
        /// hires), sprites (PNG + raw blocks) and the music as a PSID (`music.sid`).
        #[arg(long)]
        rip: Option<PathBuf>,
        /// Frames to watch for --rip (500 = 10 s PAL).
        #[arg(long, default_value_t = 500)]
        rip_frames: u32,
    },
    /// Convert a PNG into a Koala Painter picture: `out.koa` (Koala file) or
    /// `out.prg` (self-starting viewer). A .koa/.kla input only builds the viewer.
    Koala { input: PathBuf, output: PathBuf },
    /// Play a PSID/RSID tune headless and record it as WAV.
    Sid {
        file: PathBuf,
        /// Song number (1-based; default: the file's start song).
        #[arg(long, default_value_t = 0)]
        song: u16,
        #[arg(long, default_value_t = 30.0)]
        seconds: f64,
        /// SID chip: 6581 (default) or 8580.
        #[arg(long, default_value = "6581", value_parser = parse_sid)]
        sid: SidModel,
        /// Board audio output stage: auto (6581 → 250407, 8580 → 250469), 250407,
        /// 250469 or off (chip output, AC coupled only).
        #[arg(long, default_value = "auto", value_parser = parse_board)]
        board: Board,
        /// 8580 digi boost (mixer DC hardware mod: $D418 digis audible).
        #[arg(long)]
        digiboost: bool,
        /// Machine preset (see `c64 --machine`); auto = NTSC (6567R8) for tunes flagged
        /// NTSC-only, else PAL.
        #[arg(long = "machine", visible_alias = "vic", default_value = "auto")]
        machine: String,
        /// Output WAV (default: <file>.wav next to the tune).
        #[arg(long)]
        wav: Option<PathBuf>,
        #[arg(long, default_value_t = 48_000)]
        rate: u32,
        #[arg(long)]
        roms: Option<PathBuf>,
    },
    /// Greaseweazle (USB floppy flux interface): read and write real C64 disks on a
    /// 5.25" PC drive.
    Gw {
        #[command(subcommand)]
        action: GwCmd,
        /// Serial device (default: the first Greaseweazle found).
        #[arg(long, global = true)]
        device: Option<PathBuf>,
        /// Drive: A or B (PC cable), 0-2 (Shugart bus).
        #[arg(long, global = true, default_value = "A")]
        drive: String,
    },
    /// Show, or download, the C64 system ROMs.
    Roms {
        #[command(subcommand)]
        action: RomsCmd,
        /// ROM directory (default: $BADLINE_ROMS, ./roms, or the platform data dir).
        #[arg(long, global = true)]
        dir: Option<PathBuf>,
    },
    /// Measure core speed against PAL realtime.
    Bench {
        /// Program to run (default: built-in ALU loop).
        file: Option<String>,
        #[arg(long, value_parser = util::parse_addr)]
        load: Option<u16>,
        #[arg(long, value_parser = util::parse_addr)]
        pc: Option<u16>,
        #[arg(long, default_value_t = 200_000_000)]
        cycles: u64,
        /// Benchmark the C64 (boot + BASIC idle loop) instead of the bare CPU.
        #[arg(long)]
        c64: bool,
        /// C64 heavy scenario: built-in PRG (sprites multiplexed, raster splits, bad
        /// lines, 3 SID voices) with 48 kHz audio collected per frame.
        #[arg(long)]
        heavy: bool,
        /// With --heavy: print a hash of audio, frames, RAM and CPU state (bit-identity
        /// check for optimizations; timing then includes the hashing).
        #[arg(long)]
        hash: bool,
        /// With --heavy: attach an idle true-drive 1541-II (no disk, ideal mechanics).
        #[arg(long)]
        drive: bool,
        /// Active-load scenario: autoload this disk image on a true-drive 1541-II
        /// (ideal mechanics) and time `--cycles` cycles from absolute cycle `--from`.
        #[arg(long)]
        disk: Option<PathBuf>,
        /// Start of the timed window for --disk (cycles since power-on).
        #[arg(long, default_value_t = 20_000_000)]
        from: u64,
        /// With --disk: default drive mechanics (wobble, flux noise, motor/head inertia)
        /// as in the GUI and CLI instead of the ideal ones.
        #[arg(long)]
        default_mech: bool,
        /// With --heavy: machine preset (see `c64 --machine`). Speeds stay in units of
        /// PAL realtime (985 248 cycles/s) so ratios to x64sc compare across presets.
        #[arg(long = "machine", default_value = "c64", value_parser = parse_vic)]
        machine: VicModel,
        #[arg(long)]
        roms: Option<PathBuf>,
    },
    /// Run the VICE testprogs (`cargo xtask fetch` → testdata/testprogs) and report.
    Testprogs {
        /// Only tests whose id contains one of these substrings.
        filter: Vec<String>,
        /// testprogs checkout.
        #[arg(long, default_value = "testdata/testprogs")]
        root: PathBuf,
        /// Baseline of expected failures (shown next to each result).
        #[arg(
            long,
            default_value = "crates/badline-cli/tests/testprogs-baseline.txt"
        )]
        baseline: PathBuf,
        /// Rewrite the baseline: failing tests become `fail` (existing tags and
        /// reasons are kept), passing ones are removed. Only with no filter.
        #[arg(long)]
        update_baseline: bool,
        /// Directory for screenshot diffs (ours | reference | difference).
        #[arg(long, default_value = "target/testprogs")]
        diff_dir: PathBuf,
        /// Also list unsupported entries.
        #[arg(long)]
        unsupported: bool,
        /// Write each test's final RAM image to `<diff-dir>/<id>.ram`.
        #[arg(long)]
        dump_ram: bool,
        /// DOS ROM of the true drive in drive tests: ii (1541-II, default) or original.
        #[arg(long, default_value = "ii")]
        dos: String,
        /// Run PAL entries that don't ask for the 6569 on this VIC-II (e.g. 8565,
        /// 8565early) and judge them against its references.
        #[arg(long)]
        vic: Option<String>,
        /// Print the screen of failing tests.
        #[arg(short, long)]
        verbose: bool,
        #[arg(long)]
        jobs: Option<usize>,
        #[arg(long)]
        roms: Option<PathBuf>,
    },
    /// Fast-loader smoke tests: autoload CSDb releases from testdata/fastloaders,
    /// screenshot at fixed cycles, compare with the reference hashes.
    Fastloaders {
        /// Only demos whose name contains one of these substrings.
        filter: Vec<String>,
        #[arg(long, default_value = "testdata/fastloaders")]
        root: PathBuf,
        /// Reference hashes: a frame-hash spec (`badline hashtest --update` rewrites it).
        #[arg(
            long,
            default_value = "crates/badline-cli/tests/hashtests/fastloaders.txt"
        )]
        refs: PathBuf,
        /// Screenshots go here as `<name>-<cycle>M.png`.
        #[arg(long, default_value = "target/fastloaders")]
        out: PathBuf,
        #[arg(long)]
        roms: Option<PathBuf>,
    },
    /// Test dashboard: run the VICE testprogs (vs the baseline) and the frame-hash
    /// specs, write one HTML page with regressions, fixes, every result and the trend
    /// over earlier runs. Exit status 1 on regressions.
    Dashboard {
        /// Only tests whose id contains one of these substrings (such runs are not
        /// added to the history).
        filter: Vec<String>,
        /// Suites to run: testprogs, hashtests.
        #[arg(long, value_delimiter = ',', default_value = "testprogs,hashtests")]
        suites: Vec<String>,
        /// Page (index.html), images and history.jsonl go here.
        #[arg(long, default_value = "target/dashboard")]
        out: PathBuf,
        /// testprogs checkout.
        #[arg(long, default_value = "testdata/testprogs")]
        root: PathBuf,
        #[arg(
            long,
            default_value = "crates/badline-cli/tests/testprogs-baseline.txt"
        )]
        baseline: PathBuf,
        /// Frame-hash specs (default: every *.txt in crates/badline-cli/tests/hashtests).
        #[arg(long)]
        spec: Vec<PathBuf>,
        /// Do not add this run to the history.
        #[arg(long)]
        no_history: bool,
        #[arg(long)]
        jobs: Option<usize>,
        #[arg(long)]
        roms: Option<PathBuf>,
    },
    /// Frame-hash tests: run the cases of spec files and compare the frame hashes.
    /// Spec lines: `<name> | <file> | <cycle> | <hash or -> [| <options>]`, `@root
    /// <dir>`; options `machine=<preset> sid=8580 cia=new keys=<cycle>:<text>
    /// entry=<n> song=<n> drive=real`; cycles like `40M`.
    Hashtest {
        /// Spec files (default: every *.txt in crates/badline-cli/tests/hashtests).
        specs: Vec<PathBuf>,
        /// Only cases whose name contains one of these substrings (repeatable).
        #[arg(long)]
        filter: Vec<String>,
        /// Write the measured hashes into the spec files.
        #[arg(long)]
        update: bool,
        /// Frames of mismatching shots (all shots with --update) go here as PNG.
        #[arg(long, default_value = "target/hashtest")]
        out: PathBuf,
        #[arg(long)]
        jobs: Option<usize>,
        #[arg(long)]
        roms: Option<PathBuf>,
    },
    /// Analyse a GUI presentation log (written with BADLINE_PRESENT_LOG=<file>):
    /// repeats, skipped frames, judder, blending.
    PresentLog {
        file: PathBuf,
        /// Leave out the first seconds (start-up, warm-up) – of the selected
        /// stretch with --only.
        #[arg(long, default_value_t = 3.0)]
        skip: f64,
        /// Only the longest stretch with this strategy (e.g. vrr2).
        #[arg(long)]
        only: Option<String>,
    },
    /// Look for a newer badline release on GitHub and install it (only when asked:
    /// badline never checks by itself).
    Update {
        /// Only report whether there is a newer release.
        #[arg(long)]
        check: bool,
        /// Download and verify, but don't replace the binary.
        #[arg(long)]
        dry_run: bool,
        /// Act as if this version were running (testing).
        #[arg(long, hide = true)]
        pretend: Option<String>,
    },
    /// Print the licenses of the third-party components built into badline.
    Licenses,
    /// SID tune library (HVSC): index a folder, search it, or download the complete
    /// High Voltage SID Collection.
    Hvsc {
        /// scan (statistics), search <words…>, download, or latest (version only).
        action: String,
        words: Vec<String>,
        /// Collection folder (default: the downloaded one in the data folder).
        #[arg(long)]
        dir: Option<PathBuf>,
    },
    /// Remote monitor for IDEs: VICE's binary monitor protocol on a headless C64
    /// (VS64, C64 Studio, IceBroLite, … – point them at the address).
    Monitor {
        /// File to autostart (PRG, disk, tape, cartridge, archive …).
        file: Option<PathBuf>,
        #[arg(long, default_value = badline_cli::binmon::DEFAULT_LISTEN)]
        listen: String,
        /// Run as fast as possible instead of real time.
        #[arg(long)]
        warp: bool,
        #[arg(long)]
        roms: Option<PathBuf>,
    },
    /// Serve the MCP endpoint (streamable HTTP).
    Mcp {
        #[arg(long, default_value = "127.0.0.1:6464")]
        listen: String,
        /// ROM directory for the C64 machine.
        #[arg(long)]
        roms: Option<PathBuf>,
    },
}

#[derive(Subcommand)]
enum GwCmd {
    /// Show the Greaseweazle's firmware and hardware, and the drive's speed.
    Info,
    /// Read a C64 disk (side 0) into an image: .scp/.p64 (lossless flux), .g64,
    /// .nib/.nbz or .d64 (only if every sector reads cleanly).
    Read {
        output: PathBuf,
        /// Tracks to read (1-based, ranges and .5 half tracks: "1-35", "1-40,18.5").
        #[arg(long, default_value = "1-42")]
        tracks: String,
        /// Only whole tracks (faster; half tracks matter for some copy protections).
        #[arg(long)]
        whole: bool,
        /// Cylinders per track: 96 = two (1541 disk on a 1.2 MB drive, half tracks
        /// reachable), 48 = one (360 KB drive, or a disk written at 96 TPI spacing),
        /// auto = from the sector headers at cylinder 2.
        #[arg(long, default_value = "auto")]
        tpi: String,
        /// Revolutions to sample per track.
        #[arg(long, default_value_t = 2)]
        revs: u16,
    },
    /// Write an image (.d64/.g64/.p64/.scp/.nib …) onto the disk in the drive –
    /// overwrites it. Each track is read back; standard sectors must match.
    Write {
        image: PathBuf,
        /// The drive's track pitch – required, never guessed: 48 = 360 KB drive (one
        /// cylinder per track, no half tracks), 96 = 1.2 MB drive (half tracks written
        /// and empty ones erased). Writing at the wrong pitch scrambles the disk.
        #[arg(long)]
        tpi: u16,
        /// Do not ask before overwriting.
        #[arg(long)]
        yes: bool,
        /// Write even when the disk in the drive is laid out for the other pitch.
        #[arg(long)]
        force: bool,
    },
}

#[derive(Subcommand)]
enum RomsCmd {
    /// Show which ROMs are present and whether they are the stock images.
    Status,
    /// Download ROMs (SHA-256 verified): the stock Commodore ROMs from zimmers.net,
    /// or with `dolphindos` / `speeddos` the parallel-cable speeders' KERNAL and 1541
    /// DOS from GitHub (ytmytm/1541-RAMBOardII, pinned commit).
    Fetch {
        /// ROM sets: stock (default), dolphindos, speeddos.
        sets: Vec<String>,
    },
}

fn gw_cmd(action: GwCmd, device: Option<&Path>, drive: &str) -> Result<(), String> {
    use badline_cli::gw;
    use badline_core::media::{HALF_TRACKS, d64};
    let sel = gw::DriveSel::parse(drive)?;
    let mut unit = gw::Unit::open(device)?;
    let i = unit.info.clone();
    match action {
        GwCmd::Info => {
            println!("device:   {}", unit.path.display());
            println!("model:    {}", i.model());
            println!("firmware: {}.{}", i.major, i.minor);
            println!("sampling: {} MHz", i.sample_freq as f64 / 1e6);
            let mut d = unit.drive(sel).map_err(String::from)?;
            d.seek(0, 0).map_err(String::from)?;
            let f = d.read_flux(2).map_err(String::from)?;
            match f.rpm(0) {
                Some(rpm) => println!("drive {drive}: {rpm:.2} rpm"),
                None => println!("drive {drive}: no index pulses (no disk?)"),
            }
            let wp = d.write_protected().map_err(String::from)?;
            println!("write protect: {}", if wp { "on" } else { "off" });
            // Pin 34: /DSKCHG on 1.2 MB drives (low after a door open until a step),
            // often /READY or unconnected on 360 KB ones.
            let p34 = d.pin(34).map_err(String::from)?;
            println!("pin 34 (disk change): {}", if p34 { "high" } else { "low" });
            match gw::detect_tpi(&mut d).map_err(String::from)? {
                Some(true) => {
                    println!("disk layout: 2 cylinders per track (1541 disk, 96 TPI drive)")
                }
                Some(false) => println!(
                    "disk layout: 1 cylinder per track – a 48 TPI drive, or on a 1.2 MB drive a \
                     disk written without double stepping (gw write without --tracks step=2), \
                     which a real 1541 cannot read"
                ),
                None => println!("disk layout: unknown (no standard C64 sectors at cylinder 2)"),
            }
            Ok(())
        }
        GwCmd::Read {
            output,
            tracks,
            whole,
            tpi,
            revs,
        } => {
            let tpi96 = match tpi.as_str() {
                "auto" => None,
                "96" => Some(true),
                "48" => Some(false),
                t => return Err(format!("--tpi {t}: use auto, 48 or 96")),
            };
            let ext = output
                .extension()
                .and_then(|e| e.to_str())
                .unwrap_or("")
                .to_ascii_lowercase();
            let opts = gw::ReadOpts {
                positions: gw::parse_tracks(&tracks, !whole)?,
                tpi96,
                revs: revs.max(1),
            };
            let mut d = unit.drive(sel).map_err(String::from)?;
            let mut bad = 0;
            let (disk, tpi96) = gw::read_disk(&mut d, &opts, |r| {
                let track = (r.half / 2 + 1) as u8;
                let rpm = r.flux.rpm(0).unwrap_or(0.0);
                let mut line = format!(
                    "track {:>4}: {rpm:6.2} rpm, {:>6} transitions",
                    format!("{}{}", track, if r.half % 2 == 1 { ".5" } else { "" }),
                    r.track.flux.len()
                );
                if r.half % 2 == 0 && track <= 40 {
                    let secs = d64::read_sectors(r.track, track);
                    let ok = secs.iter().filter(|s| s.is_some()).count();
                    line += &format!(", sectors {ok}/{}", secs.len());
                    if ok < secs.len() && track <= 35 {
                        bad += 1;
                    }
                }
                // Sectors of another track here: the disk's layout differs from the
                // expected one (packed disk, misplaced write).
                let ok_as = |t: u8| d64::read_sectors(r.track, t).iter().flatten().count();
                let expected = if r.half % 2 == 0 { ok_as(track) } else { 0 };
                if let Some((t, n)) = (1..=42u8)
                    .filter(|&t| r.half % 2 == 1 || t != track)
                    .map(|t| (t, ok_as(t)))
                    .filter(|&(_, n)| n > expected)
                    .max_by_key(|&(_, n)| n)
                {
                    line += &format!(", holds {n} sectors of track {t}");
                }
                println!("{line}");
            })?;
            drop(d);
            let image = disk.to_image(&ext)?;
            std::fs::write(&output, image).map_err(|e| format!("{}: {e}", output.display()))?;
            let read = disk.tracks[..HALF_TRACKS]
                .iter()
                .filter(|t| !t.flux.is_empty())
                .count();
            println!(
                "{}: {read} positions with flux ({}){}{}",
                output.display(),
                if tpi96 {
                    "2 cylinders per track"
                } else {
                    "1 cylinder per track"
                },
                if bad > 0 {
                    format!(", {bad} of tracks 1-35 with unreadable sectors")
                } else {
                    String::new()
                },
                if disk.write_protect {
                    ", write protected"
                } else {
                    ""
                }
            );
            Ok(())
        }
        GwCmd::Write {
            image,
            tpi,
            yes,
            force,
        } => {
            let tpi96 = match tpi {
                48 => false,
                96 => true,
                t => {
                    return Err(format!(
                        "--tpi {t}: use 48 (360 KB drive) or 96 (1.2 MB drive)"
                    ));
                }
            };
            let data = std::fs::read(&image).map_err(|e| format!("{}: {e}", image.display()))?;
            let disk = badline_core::media::Disk::from_image(&data)?;
            let plan = gw::write::plan(&disk, tpi96);
            let last = plan.positions.last().copied().unwrap_or(0);
            println!(
                "{}: tracks 1-{} at {tpi} TPI ({} positions)",
                image.display(),
                last / 2 + 1,
                plan.positions.len()
            );
            if !plan.lost.is_empty() {
                let names: Vec<String> = plan
                    .lost
                    .iter()
                    .map(|&h| format!("{}.5", h / 2 + 1))
                    .collect();
                println!(
                    "warning: a 48 TPI drive cannot write the half tracks {} of this image                      (copy protections may need them)",
                    names.join(", ")
                );
            }
            if !yes {
                use std::io::Write as _;
                print!("Overwrite the disk in drive {drive}? [y/N] ");
                std::io::stdout().flush().ok();
                let mut a = String::new();
                std::io::stdin()
                    .read_line(&mut a)
                    .map_err(|e| e.to_string())?;
                if !matches!(a.trim(), "y" | "Y" | "yes") {
                    return Err("not written".into());
                }
            }
            let mut d = unit.drive(sel).map_err(String::from)?;
            let res = gw::write::write_disk(&mut d, &disk, tpi96, force, |w| {
                let name = format!(
                    "{}{}",
                    w.half / 2 + 1,
                    if w.half % 2 == 1 { ".5" } else { "" }
                );
                let what = match w.done {
                    gw::write::Done::Written(0) => "written".to_string(),
                    gw::write::Done::Written(n) => format!("written, {n} sectors verified"),
                    gw::write::Done::Erased => "erased".to_string(),
                    gw::write::Done::Failed(e) => format!("FAILED: {e}"),
                };
                println!("[{:>2}/{}] track {name:>4}: {what}", w.n, w.total);
            })?;
            let failed = res
                .iter()
                .filter(|(_, d)| matches!(d, gw::write::Done::Failed(_)))
                .count();
            if failed > 0 {
                return Err(format!("{failed} positions did not read back"));
            }
            println!("done, every position verified");
            Ok(())
        }
    }
}

#[cfg(feature = "gui")]
fn gui(file: Option<PathBuf>, args: GuiArgs) -> Result<(), String> {
    badline_cli::gui::run(badline_cli::gui::Options {
        file,
        roms: args.roms,
        crop: args.crop,
        machine: args.machine,
        no_anti_stutter: args.no_anti_stutter,
        integer_scale: args.integer_scale,
        mcp: args.mcp,
        binmon: args.binmon,
        config: args.config,
        no_save_config: args.no_save_config || args.demo,
        demo: args.demo,
    })
}

#[cfg(not(feature = "gui"))]
fn gui(_file: Option<PathBuf>, _args: GuiArgs) -> Result<(), String> {
    Err("built without the `gui` feature – use a subcommand (see --help)".into())
}

fn main() -> ExitCode {
    // What an update left behind (the replaced binary).
    badline_cli::update::cleanup();
    let cli = Cli::parse();
    let Some(cmd) = cli.cmd else {
        return match gui(cli.file, cli.gui) {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("error: {e}");
                ExitCode::FAILURE
            }
        };
    };
    let result = match cmd {
        Cmd::Run {
            file,
            load,
            pc,
            max_cycles,
            trace,
        } => run(&file, load, pc, max_cycles, trace),
        Cmd::C64 {
            prg,
            t64_entry,
            cart,
            text,
            cycles,
            screenshot,
            layers,
            crop,
            scale,
            roms,
            sid,
            vic,
            board,
            digiboost,
            sid2,
            sid3,
            port1,
            port2,
            wav,
            rate,
            video,
            disk,
            vdrive,
            no_traps,
            drive,
            autoload,
            dos,
            parallel,
            write_protect,
            save_disk,
            save_cart,
            rpm,
            ideal_drive,
            drive_seed,
            tap,
            ideal_tape,
            save_tap,
            modem,
            wic64,
            load_state,
            save_state,
            save_snapshot_crt,
            save_snapshot_prg,
            rip,
            rip_frames,
        } => (|| {
            // Media may sit inside zip/7z archives (`game.zip` or `game.zip/disk2.d64`).
            let arc = |p: Option<PathBuf>, exts: &[&str]| {
                p.map(|p| badline_cli::archive::resolve(&p, exts))
                    .transpose()
            };
            let prg = arc(prg.map(PathBuf::from), &["prg", "t64"])?
                .map(|p| p.to_string_lossy().into_owned());
            let cart = arc(cart, &["crt"])?;
            let disk = arc(disk, &["d64", "g64", "scp", "p64", "nib", "nbz"])?;
            let tap = arc(tap, &["tap"])?;
            let rip_name = [
                prg.as_deref().map(PathBuf::from),
                disk.clone(),
                cart.clone(),
                tap.clone(),
            ]
            .into_iter()
            .flatten()
            .next()
            .and_then(|p| p.file_stem().map(|s| s.to_string_lossy().into_owned()))
            .unwrap_or_default();
            c64(
                (prg.as_deref().map(|p| (p, t64_entry)), cart.as_deref()),
                text.as_deref(),
                cycles,
                roms.as_deref(),
                (
                    (sid, board, digiboost),
                    [sid2, sid3]
                        .into_iter()
                        .flatten()
                        .map(|(a, m)| (a, m.unwrap_or(sid)))
                        .collect(),
                    [port1, port2],
                ),
                wav.as_deref().map(|p| (p, rate)),
                &DiskOpts {
                    disk,
                    vdrive,
                    no_traps,
                    drive,
                    autoload,
                    dos,
                    parallel,
                    write_protect,
                    save_disk,
                    save_cart,
                    rpm,
                    ideal_drive,
                    drive_seed,
                    tap,
                    ideal_tape,
                    save_tap,
                    modem: modem
                        .as_deref()
                        .and_then(badline_core::c64::modem::Interface::from_name),
                    wic64,
                    load_state,
                    save_state,
                    save_snapshot_crt,
                    save_snapshot_prg,
                    vic,
                    video: video.map(|p| (p, crop.clone())),
                },
            )
            .and_then(|mut m| match &layers {
                Some(path) => {
                    m.bus.vic.set_layers(true);
                    let t = m.bus.vic.timing();
                    let frame = m.bus.vic.frame;
                    while m.bus.vic.frame < frame + 2 {
                        m.tick();
                    }
                    let png = screenshot::layers_png(
                        m.bus.vic.last_layers().unwrap_or_default(),
                        t,
                        screenshot::Crop::for_timing(&crop, t)?,
                        scale,
                    )?;
                    std::fs::write(path, png).map_err(|e| format!("{}: {e}", path.display()))?;
                    eprintln!("layers: {}", path.display());
                    Ok(m)
                }
                None => Ok(m),
            })
            .and_then(|m| match screenshot {
                Some(path) => {
                    let t = m.bus.vic.timing();
                    let png = screenshot::png_of(
                        &m.bus.vic.last_frame[..],
                        t,
                        screenshot::Crop::for_timing(&crop, t)?,
                        scale,
                    )?;
                    std::fs::write(&path, png).map_err(|e| format!("{}: {e}", path.display()))?;
                    eprintln!("screenshot: {}", path.display());
                    Ok(m)
                }
                None => Ok(m),
            })
            .and_then(|m| match rip {
                Some(dir) => {
                    let opts = badline_core::c64::rip::RipOptions {
                        frames: rip_frames,
                        name: rip_name.clone(),
                        ..Default::default()
                    };
                    let (r, files) = badline_cli::rip::rip_to_dir(&m, &opts, &dir)?;
                    print!("{}", r.summary());
                    eprintln!("rip: {} files in {}", files.len(), dir.display());
                    Ok(())
                }
                None => Ok(()),
            })
        })(),
        Cmd::Koala { input, output } => (|| {
            let data = std::fs::read(&input).map_err(|e| format!("{}: {e}", input.display()))?;
            let ext = |p: &std::path::Path| {
                p.extension()
                    .map(|e| e.to_string_lossy().to_ascii_lowercase())
                    .unwrap_or_default()
            };
            let koa = match ext(&input).as_str() {
                "koa" | "kla" => data,
                _ => badline_cli::koala::png_to_koala(&data)?,
            };
            let out = match ext(&output).as_str() {
                "prg" => badline_cli::koala::viewer_prg(&koa)?,
                "koa" | "kla" => koa,
                e => return Err(format!("output must be .koa, .kla or .prg, not .{e}")),
            };
            std::fs::write(&output, out).map_err(|e| format!("{}: {e}", output.display()))
        })(),
        Cmd::Sid {
            file,
            song,
            seconds,
            sid: model,
            board,
            digiboost,
            machine,
            wav,
            rate,
            roms,
        } => badline_cli::archive::resolve(&file, &["sid"]).and_then(|file| {
            let vic = match machine.as_str() {
                "auto" => None,
                m => Some(parse_vic(m)?),
            };
            sid(
                &file,
                song,
                seconds,
                (model, board, digiboost, vic),
                wav,
                rate,
                roms.as_deref(),
            )
        }),
        Cmd::Update {
            check,
            dry_run,
            pretend,
        } => run_update(check, dry_run, pretend.as_deref()),
        Cmd::Hvsc { action, words, dir } => run_hvsc(&action, &words, dir),
        Cmd::Licenses => {
            // A closed pipe (`badline licenses | head`) ends the output quietly.
            use std::io::Write;
            let _ = std::io::stdout().write_all(badline_cli::licenses::TEXT.as_bytes());
            Ok(())
        }
        Cmd::Gw {
            action,
            device,
            drive,
        } => gw_cmd(action, device.as_deref(), &drive),
        Cmd::Roms { action, dir } => {
            let dir = roms::resolve_dir(dir.as_deref());
            match action {
                RomsCmd::Status => {
                    print!("{}", roms::status(&dir));
                    Ok(())
                }
                RomsCmd::Fetch { sets } => {
                    let names = if sets.is_empty() {
                        vec!["stock".to_string()]
                    } else {
                        sets
                    };
                    names.iter().try_for_each(|n| {
                        let set = roms::RomSet::by_name(n)?;
                        roms::fetch_set(&dir, set).map(|s| print!("{s}"))
                    })
                }
            }
        }
        Cmd::Bench {
            file,
            load,
            pc,
            cycles,
            c64,
            heavy,
            hash,
            drive,
            disk,
            from,
            default_mech,
            machine,
            roms,
        } => {
            if let Some(disk) = disk {
                bench_disk(&disk, from, cycles, hash, default_mech, roms.as_deref())
            } else if heavy {
                bench_heavy(cycles, hash, drive, machine, roms.as_deref())
            } else if c64 {
                bench_c64(cycles, roms.as_deref())
            } else {
                bench(file.as_deref(), load, pc, cycles)
            }
        }
        Cmd::PresentLog { file, skip, only } => std::fs::read_to_string(&file)
            .map_err(|e| format!("{}: {e}", file.display()))
            .map(|text| {
                use badline_cli::timing::presentlog::{Record, analyse, longest_stretch};
                let mut recs: Vec<Record> = text.lines().filter_map(Record::parse).collect();
                if let Some(s) = only {
                    recs = longest_stretch(&recs, &s).to_vec();
                }
                print!("{}", analyse(&recs, skip));
            }),
        Cmd::Dashboard {
            filter,
            suites,
            out,
            root,
            baseline,
            spec,
            no_history,
            jobs,
            roms,
        } => dashboard_cmd(&DashboardArgs {
            filter,
            suites,
            out,
            root,
            baseline,
            spec,
            no_history,
            jobs,
            roms,
        }),
        Cmd::Hashtest {
            specs,
            filter,
            update,
            out,
            jobs,
            roms,
        } => hashtest_cmd(&specs, &filter, update, &out, jobs, roms.as_deref()),
        Cmd::Fastloaders {
            filter,
            root,
            refs,
            out,
            roms,
        } => fastloaders_cmd(&filter, &root, &refs, &out, roms.as_deref()),
        Cmd::Testprogs {
            filter,
            root,
            baseline,
            update_baseline,
            diff_dir,
            unsupported,
            dump_ram,
            dos,
            vic,
            verbose,
            jobs,
            roms,
        } => testprogs_cmd(&TestprogsArgs {
            filter,
            root,
            baseline,
            update_baseline,
            diff_dir,
            unsupported,
            dump_ram,
            dos,
            vic,
            verbose,
            jobs,
            roms,
        }),
        Cmd::Monitor {
            file,
            listen,
            warp,
            roms,
        } => badline_cli::binmon::serve_headless(
            &listen,
            roms::resolve_dir(roms.as_deref()),
            file,
            warp,
        ),
        Cmd::Mcp { listen, roms } => {
            badline_cli::mcp::serve(&listen, roms::resolve_dir(roms.as_deref()))
        }
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::FAILURE
        }
    }
}

fn run(
    file: &str,
    load: Option<u16>,
    pc: Option<u16>,
    max_cycles: u64,
    trace: bool,
) -> Result<(), String> {
    let mut m = BareMachine::new();
    let (addr, len) = util::load_file(&mut m, file, load)?;
    m.cpu.set_pc(pc.unwrap_or(addr));
    eprintln!("loaded {len} bytes at ${addr:04X}, start ${:04X}", m.cpu.pc);
    let stop = if trace {
        loop {
            if m.cpu.is_jammed() {
                break badline_core::machine::StopReason::Jammed;
            }
            if m.cpu.cycles >= max_cycles {
                break badline_core::machine::StopReason::CycleLimit;
            }
            let pc = m.cpu.pc;
            let (text, _) = util::disasm_at(&m, pc);
            println!("{pc:04X}  {text:<24} {}", util::regs_line(&m.cpu));
            m.step();
            if m.cpu.pc == pc {
                break badline_core::machine::StopReason::Trap(pc);
            }
        }
    } else {
        m.run(max_cycles)
    };
    println!("stop: {stop}");
    println!("{}", util::regs_line(&m.cpu));
    Ok(())
}

/// The live Greaseweazle disk of a `c64 --disk gw` run (written tracks go back at
/// the end).
static LIVE: std::sync::Mutex<Option<badline_cli::gw::live::LiveDisk>> =
    std::sync::Mutex::new(None);

/// `--disk gw[:<drive>[:<tpi>]]` = the real disk in a Greaseweazle drive (drive A
/// by default, track pitch from the disk unless 48/96 is given).
#[allow(clippy::type_complexity)]
fn gw_spec(p: &Path) -> Option<Result<(badline_cli::gw::DriveSel, Option<bool>), String>> {
    let s = p.to_str()?;
    let rest = s.strip_prefix("gw")?;
    if !(rest.is_empty() || rest.starts_with(':')) || p.exists() {
        return None;
    }
    let mut parts = rest.split(':').skip(1);
    Some((|| {
        let sel = badline_cli::gw::DriveSel::parse(parts.next().unwrap_or("A"))?;
        let tpi = match parts.next() {
            None | Some("") | Some("auto") => None,
            Some("48") => Some(false),
            Some("96") => Some(true),
            Some(t) => return Err(format!("--disk gw: track pitch {t:?} (48, 96 or auto)")),
        };
        Ok((sel, tpi))
    })())
}

struct DiskOpts {
    disk: Option<PathBuf>,
    vdrive: bool,
    no_traps: bool,
    drive: Option<u8>,
    autoload: bool,
    dos: String,
    parallel: bool,
    write_protect: bool,
    save_disk: Option<PathBuf>,
    save_cart: Option<PathBuf>,
    rpm: f64,
    ideal_drive: bool,
    drive_seed: u64,
    tap: Option<PathBuf>,
    ideal_tape: bool,
    save_tap: Option<PathBuf>,
    modem: Option<badline_core::c64::modem::Interface>,
    wic64: bool,
    load_state: Option<PathBuf>,
    save_state: Option<PathBuf>,
    save_snapshot_crt: Option<PathBuf>,
    save_snapshot_prg: Option<PathBuf>,
    vic: VicModel,
    /// `--video` file and the crop it records.
    video: Option<(PathBuf, String)>,
}

fn c64(
    (prg, cart): (Option<(&str, usize)>, Option<&std::path::Path>),
    text: Option<&str>,
    cycles: u64,
    roms_dir: Option<&std::path::Path>,
    sid_ports: SidSetup,
    wav: Option<(&std::path::Path, u32)>,
    disk: &DiskOpts,
) -> Result<Box<C64>, String> {
    let (mut m, device, virtual_drive) = match &disk.load_state {
        Some(path) => {
            let data = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
            let m =
                Box::new(C64::from_state(&data).map_err(|e| format!("{}: {e}", path.display()))?);
            eprintln!(
                "state: {} (cycle {}, {} KB)",
                path.display(),
                m.cpu.cycles,
                data.len().div_ceil(1024)
            );
            let device = disk.drive.unwrap_or(8);
            let virtual_drive = m.vdrive(device).is_some();
            (m, device, virtual_drive)
        }
        None => boot_c64(cart, roms_dir, sid_ports, disk)?,
    };
    if disk.modem.is_some() {
        m.set_modem(disk.modem);
    }
    if disk.wic64 {
        m.set_wic64(true);
    }
    let mut typed = text.map(|t| t.replace("\\n", "\n")).unwrap_or_default();
    if let Some((path, entry)) = prg {
        let data = if path.to_ascii_lowercase().ends_with(".t64") {
            let (prg, list) = util::t64_entry(std::path::Path::new(path), entry)?;
            eprint!("{list}");
            prg
        } else {
            std::fs::read(path).map_err(|e| format!("{path}: {e}"))?
        };
        let (start, end) = m.load_prg(&data)?;
        eprintln!("loaded {path}: ${start:04X}-${:04X}", end.wrapping_sub(1));
        if start == 0x0801 && text.is_none() {
            typed = "RUN\n".into();
        }
    }
    if !typed.is_empty() && !m.type_text(&typed, 50_000_000) {
        return Err("keyboard buffer not consumed (is BASIC waiting for input?)".into());
    }
    let mut net = m
        .modem()
        .is_some()
        .then(|| badline_cli::modem_net::NetModem::new(Vec::new()));
    let mut rec = match &disk.video {
        Some((path, crop)) => {
            let t = m.bus.vic.timing();
            let c = screenshot::Crop::for_timing(crop, t)?;
            let palette = badline_core::c64::palette::for_machine("colodore", t.mains_hz == 60)
                .ok_or("no palette")?;
            let spec = badline_cli::record::Spec::for_timing(t, c, palette);
            Some((badline_cli::record::Recorder::start(path, spec)?, c))
        }
        None => None,
    };
    let mut wic = m.bus.wic64.is_some().then(|| {
        badline_cli::wic64_net::NetWic64::new(badline_cli::wic64_net::Settings::generate())
    });
    if wav.is_none() && net.is_none() && rec.is_none() && wic.is_none() {
        m.run_cycles(cycles);
    } else {
        let rate = wav.map_or(badline_cli::record::AUDIO_RATE, |(_, r)| r);
        m.set_audio_rate(rate);
        m.take_audio();
        let mut samples = Vec::new();
        let mut left = cycles;
        while left > 0 {
            // One frame at a time (the recording takes whole frames).
            let frame = m.bus.vic.frame;
            let mut n = 0;
            while n < left && m.bus.vic.frame == frame {
                m.tick();
                n += 1;
            }
            left -= n;
            let audio = m.take_audio();
            if wav.is_some() {
                samples.extend_from_slice(&audio);
            }
            if let Some((r, c)) = &mut rec
                && m.bus.vic.frame != frame
            {
                let t = m.bus.vic.timing();
                let px =
                    badline_cli::record::crop_pixels(&m.bus.vic.last_frame[..], t.fb_width, *c);
                if !r.frame(px, audio) {
                    break;
                }
            }
            if let Some(net) = &mut net {
                for note in net.pump(&mut m) {
                    eprintln!("{note}");
                }
            }
            if let Some(live) = LIVE.lock().unwrap().as_ref() {
                match live.pump(&mut m, device) {
                    Some(badline_cli::gw::live::Change::Removed) => {
                        eprintln!("real disk taken out")
                    }
                    Some(badline_cli::gw::live::Change::Inserted) => {
                        eprintln!("real disk in")
                    }
                    None => {}
                }
            }
            if let Some(w) = &mut wic {
                // Network answers take real time; the run waits for them (at full
                // speed a C64 program's timeout would expire first).
                loop {
                    for e in w.pump(&mut m) {
                        if let badline_cli::wic64_net::Event::Network(h) = e {
                            eprintln!("wic64: {h}");
                        }
                    }
                    if !w.busy() {
                        break;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(2));
                }
            }
        }
        m.sync_drives();
        if let Some((path, rate)) = wav {
            std::fs::write(path, badline_cli::audio::wav_f32(&samples, rate))
                .map_err(|e| format!("{}: {e}", path.display()))?;
            let (peak, rms) = badline_cli::audio::levels(&samples);
            eprintln!(
                "wav: {} ({} samples, peak {peak:.3}, rms {rms:.3})",
                path.display(),
                samples.len()
            );
        }
        if let Some((r, _)) = rec.take() {
            let s = r.finish()?;
            eprintln!(
                "video: {} ({:.1} s, {} frames, {} KB)",
                s.path.display(),
                s.seconds,
                s.frames,
                s.bytes.div_ceil(1024)
            );
        }
    }
    for line in m.screen_text() {
        println!("{line}");
    }
    eprintln!("{}", util::regs_line(&m.cpu));
    if let Some(path) = &disk.save_snapshot_crt {
        let mut s = m.clone();
        badline_cli::snapcart::settle(&mut s);
        let name = path
            .file_stem()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let crt = badline_cli::snapcart::build(&s, &name)?;
        std::fs::write(path, &crt).map_err(|e| format!("{}: {e}", path.display()))?;
        eprintln!("snapshot cartridge saved: {}", path.display());
    }
    if let Some(path) = &disk.save_snapshot_prg {
        let mut s = m.clone();
        badline_cli::snapcart::settle(&mut s);
        let prg = badline_cli::snapcart::build_prg(&s)?;
        std::fs::write(path, &prg).map_err(|e| format!("{}: {e}", path.display()))?;
        eprintln!(
            "snapshot program saved: {} ({} KB)",
            path.display(),
            prg.len().div_ceil(1024)
        );
    }
    if let Some(path) = &disk.save_state {
        let data = m.save_state();
        std::fs::write(path, &data).map_err(|e| format!("{}: {e}", path.display()))?;
        eprintln!(
            "state saved: {} (cycle {}, {} KB)",
            path.display(),
            m.cpu.cycles,
            data.len().div_ceil(1024)
        );
    }
    if let Some(live) = LIVE.lock().unwrap().take() {
        m.run_cycles(3_000_000); // let the drive finish writing and stop
        let n = live.collect(&mut m, device, true);
        if n > 0 {
            eprintln!("writing {n} track(s) back to the real disk …");
        }
        live.flush();
        let st = live.status();
        for e in &st.write_errors {
            eprintln!("real disk: {e}");
        }
        if let Some(e) = &st.error {
            eprintln!("real disk: {e}");
        }
        eprintln!("real disk: {} track(s) written", st.writes_done);
    }
    if let Some(path) = &disk.save_disk {
        if path.exists() && disk.disk.as_deref().is_some_and(|d| d == path) {
            return Err("--save-disk must not overwrite the inserted image".into());
        }
        if virtual_drive {
            eprint!("{}", util::save_vdrive_disk(&mut m, device, path)?);
        } else {
            eprint!("{}", util::save_disk(&mut m, device, path)?);
        }
    }
    if let Some(path) = &disk.save_cart {
        eprint!("{}", util::save_cart(&mut m, path)?);
    }
    if let Some(path) = &disk.save_tap {
        let tap = m.tape_image().ok_or("--save-tap: no tape inserted")?;
        std::fs::write(path, tap.to_bytes()).map_err(|e| format!("{}: {e}", path.display()))?;
        eprintln!(
            "tape saved: {} ({} pulses)",
            path.display(),
            tap.pulses.len()
        );
    }
    if let Some(dir) = disk.disk.as_ref().filter(|p| virtual_drive && p.is_dir()) {
        eprint!("{}", util::apply_host_changes(&mut m, device, dir)?);
    }
    if disk.load_state.is_some() {
        // The host directory a resumed virtual drive came from is unknown here.
        for dev in 8..=9 {
            if let Some(badline_core::vdrive::Storage::Host(h)) =
                m.vdrive(dev).map(|v| &v.dos.storage)
                && !h.changes.is_empty()
            {
                eprintln!(
                    "note: {} host-directory change(s) of virtual drive {dev} are not written \
                     back (resumed state; they stay in --save-state)",
                    h.changes.len()
                );
            }
        }
    }
    Ok(m)
}

/// Power on a C64 with the given setup (cartridge, ports, drives, media) and run it to
/// READY (or into the cartridge). Returns the machine, the drive device and whether
/// it is a virtual drive.
fn boot_c64(
    cart: Option<&std::path::Path>,
    roms_dir: Option<&std::path::Path>,
    ((model, board, digiboost), extra_sids, ports): SidSetup,
    disk: &DiskOpts,
) -> Result<(Box<C64>, u8, bool), String> {
    let dir = roms::resolve_dir(roms_dir);
    let roms = roms::load(&dir)?;
    let mut m = Box::new(C64::new(roms));
    m.set_sid_model(model);
    m.set_vic_model(disk.vic);
    m.set_sid_board(board);
    m.set_sid_digiboost(digiboost);
    m.set_extra_sids(&extra_sids)?;
    // The WAV is mono: sum the chips.
    m.sid_stereo = false;
    for (i, d) in ports.into_iter().enumerate() {
        m.set_port_device(i, d);
    }
    if let Some(path) = cart {
        let c = util::load_cartridge(path)?;
        eprintln!(
            "cartridge: {} \"{}\" ({} banks)",
            c.kind.name(),
            c.name,
            c.banks()
        );
        m.bus.set_cartridge(Some(c));
    }
    let device = disk.drive.unwrap_or(8);
    if !(8..=9).contains(&device) {
        return Err("--drive must be 8 or 9".into());
    }
    let virtual_drive = disk.vdrive || disk.disk.as_ref().is_some_and(|p| p.is_dir());
    if virtual_drive {
        let mut v = badline_core::vdrive::VDrive::new(device);
        if let Some(path) = &disk.disk {
            v.dos.storage = util::vdrive_storage(path, disk.write_protect)?;
            eprintln!(
                "virtual drive {device}: {} ({})",
                path.display(),
                v.dos.storage.describe()
            );
        }
        v.traps = !disk.no_traps;
        // M-R of the ROM area (drive detection) reads the real DOS ROM if available.
        v.dos
            .set_rom(roms::load_dos(&dir, roms::DriveModel::Ii).ok());
        m.set_vdrive(device, Some(v));
    } else if disk.disk.is_some()
        || disk.drive.is_some()
        || roms::DriveModel::by_name(&disk.dos)?.speeder()
    {
        let model = roms::DriveModel::by_name(&disk.dos)?;
        let r = roms::load_drive(&dir, model)?;
        m.set_drive_expanded(device, Some(r.dos), r.exp);
        if let Some(k) = r.kernal {
            // The speeder's KERNAL and the user-port cable to this drive.
            m.set_kernal(&k)?;
            m.set_parallel(Some(device));
            m.reset();
            eprintln!("drive {device}: {} with the parallel cable", disk.dos);
        } else if disk.parallel {
            m.set_parallel(Some(device));
            eprintln!("drive {device}: parallel cable plugged in");
        }
        if !(250.0..=350.0).contains(&disk.rpm) {
            return Err("--rpm must be within 250..350".into());
        }
        let base = if disk.ideal_drive {
            badline_core::drive::MechConfig::ideal()
        } else {
            badline_core::drive::MechConfig::default()
        };
        m.set_drive_config(
            device,
            badline_core::drive::MechConfig {
                rpm_centi: (disk.rpm * 100.0).round() as u32,
                seed: disk.drive_seed,
                ..base
            },
        );
    }
    if cart.is_none() && !m.run_until_ready(10_000_000) {
        return Err(format!(
            "no READY. after 10M cycles\n{}",
            m.screen_text().join("\n")
        ));
    }
    if let Some(spec) = disk.disk.as_ref().and_then(|p| gw_spec(p)) {
        let (sel, tpi) = spec?;
        let live = badline_cli::gw::live::LiveDisk::open(
            None,
            sel,
            tpi.map_or(
                badline_cli::gw::live::Pitch::Detect,
                badline_cli::gw::live::Pitch::Fixed,
            ),
            None,
            false,
        );
        let image = live.wait_disk(|n, total| eprint!("\rreading the real disk: {n}/{total}"))?;
        let st = live.status();
        eprintln!(
            "\rdisk: real disk in the Greaseweazle drive (drive {device}, {} TPI{})",
            if st.tpi96 == Some(true) { 96 } else { 48 },
            if st.write_protect {
                ", write protected"
            } else {
                ""
            }
        );
        m.attach_disk(device, Some(image));
        *LIVE.lock().unwrap() = Some(live);
    } else if let Some(path) = disk.disk.as_ref().filter(|_| !virtual_drive) {
        let data = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
        let mut image = badline_core::media::Disk::from_image(&data)
            .map_err(|e| format!("{}: {e}", path.display()))?;
        image.write_protect = disk.write_protect;
        m.attach_disk(device, Some(image));
        eprintln!("disk: {} in drive {device}", path.display());
    }
    if disk.ideal_tape {
        m.set_tape_config(badline_core::c64::datasette::TapeConfig::ideal());
    }
    if let Some(path) = &disk.tap {
        let data = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
        let tap = badline_core::media::tap::Tap::parse(&data)
            .map_err(|e| format!("{}: {e}", path.display()))?;
        eprintln!(
            "tape: {} (TAP v{}, {} pulses, {:.0} s)",
            path.display(),
            tap.version,
            tap.pulses.len(),
            tap.cycles() as f64 / tap.clock_hz() as f64
        );
        m.insert_tape(Some(&tap));
    }
    if disk.autoload {
        if disk.disk.is_some() {
            m.autoload(device, 1_000_000_000)?;
        } else if disk.tap.is_some() {
            m.autoload_tape(2_000_000_000)?;
        } else {
            return Err("--autoload needs --disk or --tap".into());
        }
    }
    Ok((m, device, virtual_drive))
}

fn sid(
    file: &std::path::Path,
    song: u16,
    seconds: f64,
    (model, board, digiboost, vic): (SidModel, Board, bool, Option<VicModel>),
    wav: Option<PathBuf>,
    rate: u32,
    roms_dir: Option<&std::path::Path>,
) -> Result<(), String> {
    use badline_core::c64::psid::SidTune;
    let data = std::fs::read(file).map_err(|e| format!("{}: {e}", file.display()))?;
    let tune = SidTune::parse(&data)?;
    eprintln!(
        "{} \"{}\" by {} ({}), {} song(s), load ${:04X}-${:04X}, init ${:04X}, play ${:04X}",
        if tune.rsid { "RSID" } else { "PSID" },
        tune.name,
        tune.author,
        tune.released,
        tune.songs,
        tune.load,
        tune.end() - 1,
        tune.init,
        tune.play
    );
    let roms = roms::load(&roms::resolve_dir(roms_dir))?;
    let mut m = Box::new(C64::new(roms));
    m.set_sid_model(model);
    m.set_sid_board(board);
    m.set_sid_digiboost(digiboost);
    // A stereo tune's chips go into the mono WAV together.
    m.sid_stereo = false;
    let vic = vic.unwrap_or(if tune.ntsc_only() {
        VicModel::Mos6567R8
    } else {
        VicModel::Mos6569
    });
    m.set_vic_model(vic);
    if !m.run_until_ready(10_000_000) {
        return Err("no READY. after 10M cycles".into());
    }
    let driver = m.start_sid_tune(&tune, song)?;
    eprintln!("driver at ${driver:04X}, machine {}", vic.preset_label());
    m.set_audio_rate(rate);
    let t = Instant::now();
    let clock = m.clock_hz() as f64;
    let cycles = (seconds * clock) as u64;
    let mut samples = Vec::new();
    let mut left = cycles;
    while left > 0 {
        let n = left.min(19_656);
        m.run_cycles(n);
        samples.extend(m.take_audio());
        left -= n;
    }
    let secs = t.elapsed().as_secs_f64();
    let path = wav.unwrap_or_else(|| file.with_extension("wav"));
    std::fs::write(&path, badline_cli::audio::wav_f32(&samples, rate))
        .map_err(|e| format!("{}: {e}", path.display()))?;
    let (peak, rms) = badline_cli::audio::levels(&samples);
    eprintln!(
        "wav: {} ({seconds:.1} s, peak {peak:.3}, rms {rms:.3}; {:.1}x realtime)",
        path.display(),
        cycles as f64 / clock / secs
    );
    Ok(())
}

/// Heavy bench scenario PRG (source: `bench/heavy.asm`, own code).
const HEAVY_PRG: &[u8] = include_bytes!("../bench/heavy.prg");

/// FNV-1a accumulator for the bench bit-identity hashes.
struct Fnv(u64);

impl Fnv {
    fn new() -> Self {
        Fnv(0xcbf2_9ce4_8422_2325)
    }
    fn add(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.0 = (self.0 ^ b as u64).wrapping_mul(0x100_0000_01b3);
        }
    }
    /// RAM, CPU and (if attached) drive 8's RAM and CPU.
    fn add_machine(&mut self, m: &mut C64) {
        self.add(&m.bus.ram[..]);
        let c = &m.cpu;
        self.add(&[c.a, c.x, c.y, c.s, c.p]);
        self.add(&c.pc.to_le_bytes());
        self.add(&c.cycles.to_le_bytes());
        m.sync_drives();
        if let Some(d) = m.drive(8) {
            self.add(&d.bus.ram[..]);
            let c = &d.cpu;
            self.add(&[c.a, c.x, c.y, c.s, c.p]);
            self.add(&c.pc.to_le_bytes());
            self.add(&c.cycles.to_le_bytes());
        }
    }
}

/// Run `cycles` in frame-sized chunks, collecting audio (and hashing audio + frames).
/// Returns (seconds, samples, chunks with drive 8's motor on, chunks).
fn bench_run(m: &mut C64, cycles: u64, h: Option<&mut Fnv>) -> (f64, usize, u32, u32) {
    let t = Instant::now();
    let mut left = cycles;
    let mut samples = 0usize;
    let (mut motor, mut chunks) = (0, 0);
    let mut h = h;
    while left > 0 {
        let n = left.min(19_656);
        m.run_cycles(n);
        let audio = m.take_audio();
        samples += audio.len();
        if let Some(h) = h.as_deref_mut() {
            for s in &audio {
                h.add(&s.to_bits().to_le_bytes());
            }
            h.add(&m.bus.vic.last_frame[..]);
        }
        motor += m.drive(8).is_some_and(|d| d.motor()) as u32;
        chunks += 1;
        left -= n;
    }
    (t.elapsed().as_secs_f64(), samples, motor, chunks)
}

fn bench_heavy(
    cycles: u64,
    hash: bool,
    drive: bool,
    machine: VicModel,
    roms_dir: Option<&std::path::Path>,
) -> Result<(), String> {
    let roms = roms::load(&roms::resolve_dir(roms_dir))?;
    let dos = if drive {
        Some(roms::load_dos(
            &roms::resolve_dir(roms_dir),
            roms::DriveModel::by_name("ii")?,
        )?)
    } else {
        None
    };
    let mut m = Box::new(C64::new(roms));
    m.set_vic_model(machine);
    if let Some(dos) = dos {
        m.set_drive(8, Some(dos));
        m.set_drive_config(8, MechConfig::ideal());
    }
    if !m.run_until_ready(10_000_000) {
        return Err("no READY.".into());
    }
    m.load_prg(HEAVY_PRG)?;
    m.type_text_buffered("RUN\n", 10_000_000);
    m.run_cycles(1_000_000);
    m.set_audio_rate(48_000);
    let mut h = hash.then(Fnv::new);
    let (secs, samples, _, _) = bench_run(&mut m, cycles, h.as_mut());
    if let Some(mut h) = h {
        h.add_machine(&mut m);
        println!("hash {:016x}", h.0);
    }
    if drive {
        let total = m.drive(8).map_or(0, |d| d.cpu.cycles).max(1);
        println!(
            "drive idle fast-forward: {}%",
            m.bus.iec.idle_skipped * 100 / total
        );
    }
    println!(
        "{cycles} cycles in {secs:.3} s = {:.1} MHz = {:.1}x PAL realtime (C64 heavy{}{}, {samples} samples)",
        cycles as f64 / secs / 1e6,
        cycles as f64 / secs / PAL_CPU_HZ,
        if drive { " + idle 1541" } else { "" },
        if machine == VicModel::Mos6569 {
            String::new()
        } else {
            format!(", {}", machine.preset_label())
        }
    );
    if m.bus.peek(0x0426) == m.bus.ram[0x0426] && m.cpu.pc < 0x0801 {
        return Err("heavy PRG not running".into());
    }
    Ok(())
}

/// Active-load scenario: autoload `image` on a true drive and time a window of
/// `cycles` starting at absolute cycle `from` (same window as `xtask bench-vs-x64sc`).
fn bench_disk(
    image: &Path,
    from: u64,
    cycles: u64,
    hash: bool,
    default_mech: bool,
    roms_dir: Option<&std::path::Path>,
) -> Result<(), String> {
    let dir = roms::resolve_dir(roms_dir);
    let roms = roms::load(&dir)?;
    let dos = roms::load_dos(&dir, roms::DriveModel::by_name("ii")?)?;
    let img = std::fs::read(image).map_err(|e| format!("{}: {e}", image.display()))?;
    let disk = badline_core::media::Disk::from_image(&img)?;
    let mut m = Box::new(C64::new(roms));
    m.set_drive(8, Some(dos));
    let mech = if default_mech {
        MechConfig::default()
    } else {
        MechConfig::ideal()
    };
    m.set_drive_config(8, mech);
    if !m.run_until_ready(10_000_000) {
        return Err("no READY.".into());
    }
    m.attach_disk(8, Some(disk));
    m.autoload(8, from.max(100_000_000))?;
    m.run_cycles(from.saturating_sub(m.cpu.cycles));
    let start = m.cpu.cycles;
    m.set_audio_rate(48_000);
    let mut h = hash.then(Fnv::new);
    let skipped = m.bus.iec.idle_skipped;
    let batched = m.drive(8).map_or(0, |d| d.bus.batched);
    let rollbacks = m.drive(8).map_or(0, |d| d.bus.rollbacks);
    let (secs, samples, motor, chunks) = bench_run(&mut m, cycles, h.as_mut());
    if let Some(mut h) = h {
        h.add_machine(&mut m);
        println!("hash {:016x}", h.0);
    }
    println!(
        "drive idle fast-forward: {}% of the window",
        (m.bus.iec.idle_skipped - skipped) * 100 / (cycles * 1_000_000 / 985_248).max(1)
    );
    println!(
        "drive mechanics run ahead: {}% of the window, {} rollbacks",
        (m.drive(8).map_or(0, |d| d.bus.batched) - batched) * 100
            / (cycles * 1_000_000 / 985_248).max(1),
        m.drive(8).map_or(0, |d| d.bus.rollbacks) - rollbacks
    );
    println!(
        "{cycles} cycles in {secs:.3} s = {:.1} MHz = {:.1}x PAL realtime (C64 + 1541 loading {}, from cycle {start}, {samples} samples, motor on {}%)",
        cycles as f64 / secs / 1e6,
        cycles as f64 / secs / PAL_CPU_HZ,
        image.display(),
        motor * 100 / chunks.max(1)
    );
    Ok(())
}

fn bench_c64(cycles: u64, roms_dir: Option<&std::path::Path>) -> Result<(), String> {
    let roms = roms::load(&roms::resolve_dir(roms_dir))?;
    let mut m = C64::new(roms);
    let t = Instant::now();
    m.run_cycles(cycles);
    let secs = t.elapsed().as_secs_f64();
    let mhz = cycles as f64 / secs / 1e6;
    println!(
        "{cycles} cycles in {secs:.3} s = {mhz:.1} MHz = {:.1}x PAL realtime (C64)",
        cycles as f64 / secs / PAL_CPU_HZ
    );
    if !m.screen_contains("READY.") {
        return Err("C64 did not reach READY.".into());
    }
    Ok(())
}

fn bench(
    file: Option<&str>,
    load: Option<u16>,
    pc: Option<u16>,
    cycles: u64,
) -> Result<(), String> {
    let mut m = BareMachine::new();
    match file {
        Some(f) => {
            let (addr, _) = util::load_file(&mut m, f, load)?;
            m.cpu.set_pc(pc.unwrap_or(addr));
        }
        None => {
            // Endless mix of loads, ALU, RMW and branches.
            #[rustfmt::skip]
            let prog = [
                0xA2, 0x00,       // LDX #0
                0xBD, 0x00, 0x10, // LDA $1000,X
                0x69, 0x01,       // ADC #1
                0x9D, 0x00, 0x10, // STA $1000,X
                0xFE, 0x00, 0x11, // INC $1100,X
                0xE8,             // INX
                0xD0, 0xF3,       // BNE -13
                0x4C, 0x00, 0x02, // JMP $0200
            ];
            m.load(0x0200, &prog);
            m.cpu.set_pc(0x0200);
        }
    }
    let t = Instant::now();
    let start = m.cpu.cycles;
    while m.cpu.cycles - start < cycles {
        for _ in 0..10_000 {
            m.tick();
        }
        if m.cpu.is_jammed() {
            return Err("CPU jammed during benchmark".into());
        }
    }
    let secs = t.elapsed().as_secs_f64();
    let done = (m.cpu.cycles - start) as f64;
    let mhz = done / secs / 1e6;
    println!(
        "{done:.0} cycles in {secs:.3} s = {mhz:.1} MHz = {:.1}x PAL realtime (bare CPU)",
        done / secs / PAL_CPU_HZ
    );
    Ok(())
}

struct TestprogsArgs {
    filter: Vec<String>,
    root: PathBuf,
    baseline: PathBuf,
    update_baseline: bool,
    diff_dir: PathBuf,
    unsupported: bool,
    dump_ram: bool,
    dos: String,
    vic: Option<String>,
    verbose: bool,
    jobs: Option<usize>,
    roms: Option<PathBuf>,
}

fn testprogs_cmd(a: &TestprogsArgs) -> Result<(), String> {
    use badline_cli::testprogs::{self as tp, Tag};
    use std::collections::BTreeMap;

    if a.update_baseline && !a.filter.is_empty() {
        return Err("--update-baseline needs the full suite (no filter)".into());
    }
    let mut entries = tp::load_list(&a.root)?;
    if let Some(name) = &a.vic {
        if a.update_baseline {
            return Err("--update-baseline only with the testlist's own chips (no --vic)".into());
        }
        let model = badline_core::c64::vic::VicModel::by_name(name)
            .ok_or_else(|| format!("unknown VIC-II: {name}"))?;
        tp::set_vic_override(&mut entries, &a.root, model);
    }
    let selected: Vec<_> = entries
        .iter()
        .filter(|e| a.filter.is_empty() || a.filter.iter().any(|f| e.id.contains(f.as_str())))
        .collect();
    let (runnable, skipped): (Vec<&tp::Entry>, Vec<&tp::Entry>) = selected
        .into_iter()
        .partition(|e| e.unsupported().is_none());
    if a.unsupported {
        let mut by_reason: BTreeMap<String, usize> = BTreeMap::new();
        for e in &skipped {
            let why = e.unsupported().unwrap();
            println!("SKIP     {} ({why})", e.id);
            *by_reason.entry(why).or_default() += 1;
        }
        println!("unsupported: {by_reason:?}");
    }
    let runnable: Vec<tp::Entry> = runnable.into_iter().cloned().collect();
    let mut baseline = tp::Baseline::load(&a.baseline)?;
    let rom_dir = roms::resolve_dir(a.roms.as_deref());
    let model = roms::DriveModel::by_name(&a.dos)?;
    if a.update_baseline && model != roms::DriveModel::Ii {
        return Err("--update-baseline only with the default DOS ROM (ii)".into());
    }
    let dos = roms::load_dos(&rom_dir, model).ok();
    let booted = tp::boot(roms::load(&rom_dir)?, dos)?;
    let workers = a
        .jobs
        .unwrap_or_else(|| std::thread::available_parallelism().map_or(4, |n| n.get()));
    let t = Instant::now();
    eprintln!(
        "running {} tests ({} unsupported) on {workers} threads…",
        runnable.len(),
        skipped.len()
    );
    let diff_dir = &a.diff_dir;
    let base = &baseline;
    let runs = tp::run_all(&booted, &a.root, &runnable, workers, |e, run| {
        let known = base.entries.get(&e.id);
        let mark = match (run.outcome.passed(), known) {
            (true, Some(_)) => " [now passing]",
            (false, None) => " [REGRESSION]",
            (false, Some((Tag::ViceFails, _))) => " [vice-fails]",
            _ => "",
        };
        if !run.outcome.passed() || known.is_some() || a.verbose {
            println!(
                "{:<8} {}{mark} {} [{:.1}M cycles]",
                run.outcome.label(),
                e.id,
                tp::describe(run),
                run.cycles as f64 / 1e6
            );
        }
        if a.dump_ram {
            let name = e.id.replace(['/', ':', '+', '#', '@'], "_");
            let written = std::fs::create_dir_all(diff_dir)
                .and_then(|_| std::fs::write(diff_dir.join(format!("{name}.ram")), &run.ram));
            if let Err(err) = written {
                eprintln!("    ram dump: {err}");
            }
        }
        if !run.outcome.passed() {
            if let Some((ours, reference)) = &run.frames {
                let name = e.id.replace(['/', ':', '+', '#', '@'], "_");
                let path = diff_dir.join(format!("{name}.png"));
                let written = std::fs::create_dir_all(diff_dir)
                    .map_err(|e| e.to_string())
                    .and_then(|_| tp::diff_png(ours, reference))
                    .and_then(|png| std::fs::write(&path, png).map_err(|e| e.to_string()));
                if let Err(err) = written {
                    eprintln!("    diff png: {err}");
                }
            }
            if a.verbose {
                for line in run.screen.iter().filter(|l| !l.trim().is_empty()) {
                    println!("    | {line}");
                }
            }
        }
    });
    let pass = runs.iter().filter(|r| r.outcome.passed()).count();
    let regressions = runnable
        .iter()
        .zip(&runs)
        .filter(|(e, r)| !r.outcome.passed() && !baseline.entries.contains_key(&e.id))
        .count();
    println!(
        "testprogs: {pass}/{} passed, {} failed ({regressions} not in baseline), {} unsupported, {:.1} s",
        runs.len(),
        runs.len() - pass,
        skipped.len(),
        t.elapsed().as_secs_f64()
    );
    if a.update_baseline {
        let mut next = tp::Baseline::default();
        for (e, r) in runnable.iter().zip(&runs) {
            if !r.outcome.passed() {
                let old = baseline.entries.remove(&e.id);
                let entry = old.unwrap_or_else(|| (Tag::Fail, tp::describe(r).trim().to_string()));
                next.entries.insert(e.id.clone(), entry);
            }
        }
        std::fs::write(&a.baseline, next.render())
            .map_err(|e| format!("{}: {e}", a.baseline.display()))?;
        println!(
            "baseline written: {} ({} entries)",
            a.baseline.display(),
            next.entries.len()
        );
    }
    Ok(())
}

struct DashboardArgs {
    filter: Vec<String>,
    suites: Vec<String>,
    out: PathBuf,
    root: PathBuf,
    baseline: PathBuf,
    spec: Vec<PathBuf>,
    no_history: bool,
    jobs: Option<usize>,
    roms: Option<PathBuf>,
}

fn dashboard_cmd(a: &DashboardArgs) -> Result<(), String> {
    use badline_cli::dashboard::{self as db, Item, Report, Status};
    use badline_cli::{hashtest as ht, testprogs as tp};
    for s in &a.suites {
        if !matches!(s.as_str(), "testprogs" | "hashtests") {
            return Err(format!("unknown suite {s} (testprogs, hashtests)"));
        }
    }
    let wants = |id: &str| a.filter.is_empty() || a.filter.iter().any(|f| id.contains(f.as_str()));
    let rom_dir = roms::resolve_dir(a.roms.as_deref());
    let c64_roms = roms::load(&rom_dir)?;
    let dos = roms::load_dos(&rom_dir, roms::DriveModel::Ii).ok();
    let workers = a
        .jobs
        .unwrap_or_else(|| std::thread::available_parallelism().map_or(4, |n| n.get()));
    let img = a.out.join("img");
    // Images of the previous run must not linger next to the new page.
    let _ = std::fs::remove_dir_all(&img);
    for d in [&img, &a.out.join("good")] {
        std::fs::create_dir_all(d).map_err(|e| format!("{}: {e}", d.display()))?;
    }
    let safe = |id: &str| id.replace(['/', ':', '+', '#', '@', '\\', ' '], "_");
    let t = Instant::now();
    let mut report = Report {
        time: std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs()),
        commit: std::process::Command::new("git")
            .args(["describe", "--always", "--dirty"])
            .output()
            .ok()
            .filter(|o| o.status.success())
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
            .unwrap_or_default(),
        ..Report::default()
    };
    if a.suites.iter().any(|s| s == "testprogs") {
        let suite = "testprogs".to_string();
        match tp::load_list(&a.root) {
            Err(e) => report.items.push(Item {
                suite,
                id: a.root.display().to_string(),
                status: Status::Skipped,
                detail: format!("{e} (cargo xtask fetch)"),
                image: None,
                before: None,
            }),
            Ok(entries) => {
                let runnable: Vec<tp::Entry> = entries
                    .into_iter()
                    .filter(|e| e.unsupported().is_none() && wants(&e.id))
                    .collect();
                let baseline = tp::Baseline::load(&a.baseline)?;
                let booted = tp::boot(c64_roms.clone(), dos.clone())?;
                eprintln!("testprogs: {} tests on {workers} threads…", runnable.len());
                let images = std::sync::Mutex::new(Vec::new());
                let runs = tp::run_all(&booted, &a.root, &runnable, workers, |e, run| {
                    if !run.outcome.passed()
                        && let Some((ours, reference)) = &run.frames
                        && let Ok(png) = tp::diff_png(ours, reference)
                    {
                        let rel = format!("img/testprogs-{}.png", safe(&e.id));
                        if std::fs::write(a.out.join(&rel), png).is_ok() {
                            images.lock().unwrap().push((e.id.clone(), rel));
                        }
                    }
                });
                let images = images.into_inner().unwrap();
                for (e, run) in runnable.iter().zip(&runs) {
                    let known = baseline.entries.get(&e.id);
                    let (status, detail) = match (run.outcome.passed(), known) {
                        (true, Some((_, why))) => (Status::Fixed, format!("baseline: {why}")),
                        (true, None) => (Status::Pass, String::new()),
                        (false, Some((tag, why))) => (
                            Status::Known,
                            format!("{} ({}: {why})", tp::describe(run).trim(), tag.as_str()),
                        ),
                        (false, None) => (
                            Status::Regressed,
                            format!("{} {}", run.outcome.label(), tp::describe(run).trim()),
                        ),
                    };
                    report.items.push(Item {
                        suite: suite.clone(),
                        id: e.id.clone(),
                        status,
                        detail,
                        image: images.iter().find(|i| i.0 == e.id).map(|i| i.1.clone()),
                        before: None,
                    });
                }
            }
        }
    }
    if a.suites.iter().any(|s| s == "hashtests") {
        // All specs' runs in one pool: the long tape runs bound the wall time.
        let mut cases: Vec<(String, String, ht::Case)> = Vec::new();
        for spec in hashtest_specs(&a.spec)? {
            let stem = spec
                .file_stem()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_default();
            for c in ht::load(&spec)?.into_iter().filter(|c| wants(&c.name)) {
                cases.push((format!("frame hashes: {stem}"), stem.clone(), c));
            }
        }
        eprintln!("frame hashes: {} runs…", cases.len());
        let only: Vec<ht::Case> = cases.iter().map(|c| c.2.clone()).collect();
        let results = ht::run_all(&only, &c64_roms, dos.as_ref(), workers);
        for ((suite, stem, c), r) in cases.iter().zip(results) {
            match r {
                Err(e) => report.items.push(Item {
                    suite: suite.clone(),
                    id: c.name.clone(),
                    status: if e.starts_with("missing") {
                        Status::Skipped
                    } else {
                        Status::Regressed
                    },
                    detail: e,
                    image: None,
                    before: None,
                }),
                Ok(shots) => {
                    for s in &shots {
                        let id = format!("{}@{}", c.name, s.cycle);
                        let status = match s.want {
                            _ if s.ok() => Status::Pass,
                            None => Status::New,
                            Some(_) => Status::Regressed,
                        };
                        // Passing shots refresh the "last good" picture a regression is
                        // shown against.
                        let name = format!("{}-{}.png", safe(stem), ht::shot_name(c, s.cycle));
                        let good = format!("good/{name}");
                        let (mut image, mut before) = (None, None);
                        if status == Status::Pass {
                            std::fs::write(a.out.join(&good), ht::png(s)?)
                                .map_err(|e| e.to_string())?;
                        } else {
                            let rel = format!("img/{name}");
                            std::fs::write(a.out.join(&rel), ht::png(s)?)
                                .map_err(|e| e.to_string())?;
                            image = Some(rel);
                            before = a.out.join(&good).exists().then_some(good);
                        }
                        report.items.push(Item {
                            suite: suite.clone(),
                            id,
                            status,
                            detail: match s.want {
                                Some(w) if w != s.hash => {
                                    format!("frame {:016x}, expected {w:016x}", s.hash)
                                }
                                _ => format!("frame {:016x}", s.hash),
                            },
                            image,
                            before,
                        });
                    }
                }
            }
        }
    }
    report.seconds = t.elapsed().as_secs_f64();
    let hist_path = a.out.join("history.jsonl");
    let hist = db::parse_history(&std::fs::read_to_string(&hist_path).unwrap_or_default());
    let page = a.out.join("index.html");
    std::fs::write(&page, db::render_html(&report, &hist)).map_err(|e| e.to_string())?;
    if a.filter.is_empty() && !a.no_history {
        use std::io::Write;
        std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&hist_path)
            .and_then(|mut f| writeln!(f, "{}", report.history_line()))
            .map_err(|e| format!("{}: {e}", hist_path.display()))?;
    }
    for i in report
        .items
        .iter()
        .filter(|i| i.status == Status::Regressed)
    {
        println!("REGRESSED {} {} {}", i.suite, i.id, i.detail);
    }
    for i in report.items.iter().filter(|i| i.status == Status::Fixed) {
        println!("FIXED     {} {}", i.suite, i.id);
    }
    println!(
        "dashboard: {} pass, {} regressed, {} fixed, {} known, {} new, {} skipped, {:.0} s → {}",
        report.count(Status::Pass),
        report.count(Status::Regressed),
        report.count(Status::Fixed),
        report.count(Status::Known),
        report.count(Status::New),
        report.count(Status::Skipped),
        report.seconds,
        page.display()
    );
    match report.count(Status::Regressed) {
        0 => Ok(()),
        n => Err(format!("{n} regressions")),
    }
}

/// Spec files of the frame-hash suite: the given ones or the bundled folder.
fn hashtest_specs(specs: &[PathBuf]) -> Result<Vec<PathBuf>, String> {
    if !specs.is_empty() {
        return Ok(specs.to_vec());
    }
    let dir = Path::new("crates/badline-cli/tests/hashtests");
    let mut v: Vec<PathBuf> = std::fs::read_dir(dir)
        .map_err(|e| format!("{}: {e}", dir.display()))?
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|e| e == "txt"))
        .collect();
    v.sort();
    Ok(v)
}

fn hashtest_cmd(
    specs: &[PathBuf],
    filter: &[String],
    update: bool,
    out: &Path,
    jobs: Option<usize>,
    roms_dir: Option<&Path>,
) -> Result<(), String> {
    use badline_cli::hashtest as ht;
    let rom_dir = roms::resolve_dir(roms_dir);
    let c64_roms = roms::load(&rom_dir)?;
    let dos = roms::load_dos(&rom_dir, roms::DriveModel::Ii).ok();
    let workers =
        jobs.unwrap_or_else(|| std::thread::available_parallelism().map_or(4, |n| n.get()));
    std::fs::create_dir_all(out).map_err(|e| format!("{}: {e}", out.display()))?;
    let t = Instant::now();
    let (mut bad, mut skipped, mut total) = (0, 0, 0);
    for spec in hashtest_specs(specs)? {
        let cases: Vec<ht::Case> = ht::load(&spec)?
            .into_iter()
            .filter(|c| filter.is_empty() || filter.iter().any(|f| c.name.contains(f.as_str())))
            .collect();
        if cases.is_empty() {
            continue;
        }
        println!("{}:", spec.display());
        let results = ht::run_all(&cases, &c64_roms, dos.as_ref(), workers);
        let mut done = Vec::new();
        for (c, r) in cases.iter().zip(&results) {
            match r {
                Err(e) if e.starts_with("missing") => {
                    skipped += 1;
                    println!("  SKIP     {} ({e})", c.name);
                }
                Err(e) => {
                    bad += 1;
                    println!("  ERROR    {}: {e}", c.name);
                }
                Ok(shots) => {
                    for s in shots {
                        total += 1;
                        let label = match s.want {
                            _ if s.ok() => "OK",
                            None => "NEW",
                            Some(_) => {
                                bad += 1;
                                "DIFF"
                            }
                        };
                        println!("  {label:<8} {}@{} {:016x}", c.name, s.cycle, s.hash);
                        if update || !s.ok() {
                            let name = format!("{}.png", ht::shot_name(c, s.cycle));
                            std::fs::write(out.join(name), ht::png(s)?)
                                .map_err(|e| e.to_string())?;
                        }
                    }
                    done.push((c, shots.as_slice()));
                }
            }
        }
        if update && !done.is_empty() {
            let text = std::fs::read_to_string(&spec).map_err(|e| e.to_string())?;
            std::fs::write(&spec, ht::update(&text, &done)).map_err(|e| e.to_string())?;
            println!("  updated {}", spec.display());
        }
    }
    eprintln!(
        "hashtest: {total} shots, {bad} mismatches/errors, {skipped} skipped, {:.1} s",
        t.elapsed().as_secs_f64()
    );
    if bad > 0 && !update {
        return Err(format!(
            "{bad} mismatches/errors (frames in {})",
            out.display()
        ));
    }
    Ok(())
}

fn fastloaders_cmd(
    filter: &[String],
    root: &Path,
    refs: &Path,
    out: &Path,
    roms_dir: Option<&Path>,
) -> Result<(), String> {
    use badline_cli::fastloaders as fl;
    let rom_dir = roms::resolve_dir(roms_dir);
    let c64_roms = roms::load(&rom_dir)?;
    let dos = roms::load_dos(&rom_dir, roms::DriveModel::Ii)?;
    let known: Vec<(String, u64, Option<u64>)> = badline_cli::hashtest::load(refs)?
        .into_iter()
        .flat_map(|c| {
            c.shots
                .iter()
                .map(|s| (c.name.clone(), s.0, s.1))
                .collect::<Vec<_>>()
        })
        .collect();
    let demos: Vec<&fl::Demo> = fl::DEMOS
        .iter()
        .filter(|d| filter.is_empty() || filter.iter().any(|f| d.name.contains(f.as_str())))
        .collect();
    std::fs::create_dir_all(out).map_err(|e| format!("{}: {e}", out.display()))?;
    let t = Instant::now();
    let results: Vec<_> = std::thread::scope(|s| {
        let handles: Vec<_> = demos
            .iter()
            .map(|d| {
                let (r, dos) = (c64_roms.clone(), dos.clone());
                s.spawn(move || fl::run(root, d, r, dos))
            })
            .collect();
        handles.into_iter().map(|h| h.join().unwrap()).collect()
    });
    let mut bad = 0;
    for (d, res) in demos.iter().zip(results) {
        match res {
            Err(e) => {
                bad += 1;
                println!("ERROR    {} ({}): {e}", d.name, d.loader);
            }
            Ok(shots) => {
                for s in shots {
                    let name = fl::shot_name(d, s.cycle);
                    std::fs::write(out.join(format!("{name}.png")), fl::frame_png(&s.frame)?)
                        .map_err(|e| e.to_string())?;
                    let want = known
                        .iter()
                        .find(|(n, c, _)| n == d.name && *c == s.cycle)
                        .and_then(|k| k.2);
                    let label = match want {
                        Some(h) if h == s.hash => "OK",
                        Some(_) => {
                            bad += 1;
                            "DIFF"
                        }
                        None => "NEW",
                    };
                    println!("{label:<8} {name} ({}) {:016x}", d.loader, s.hash);
                }
            }
        }
    }
    eprintln!(
        "{} demos in {:.1} s",
        demos.len(),
        t.elapsed().as_secs_f64()
    );
    if bad > 0 {
        return Err(format!(
            "{bad} mismatches/errors (new references: badline hashtest {} --update)",
            refs.display()
        ));
    }
    Ok(())
}

fn parse_port_device(s: &str) -> Result<PotDevice, String> {
    PotDevice::by_name(s)
        .ok_or_else(|| format!("unknown device {s} (none, paddles, mouse or koala)"))
}

fn parse_board(s: &str) -> Result<Board, String> {
    Board::parse(s).ok_or_else(|| format!("unknown board {s} (auto, 250407, 250469 or off)"))
}

fn parse_vic(s: &str) -> Result<VicModel, String> {
    VicModel::by_name(s).ok_or_else(|| {
        format!(
            "unknown machine {s} (presets c64, c64c, c64c-early, ntsc, ntsc-old, c64c-ntsc or VIC-II chips 6569, 8565, 8565early, 6567R8, 6567R56A, 8562)"
        )
    })
}

/// SID chip setup of `badline c64`: models/board/digiboost, extra chips, port devices.
type SidSetup = (
    (SidModel, Board, bool),
    Vec<(u16, SidModel)>,
    [PotDevice; 2],
);

/// `d420` or `d420:8580`.
fn parse_extra_sid(s: &str) -> Result<(u16, Option<SidModel>), String> {
    let (addr, model) = match s.split_once(':') {
        Some((a, m)) => (a, Some(parse_sid(m)?)),
        None => (s, None),
    };
    let base = badline_core::c64::sids::parse_base(addr).ok_or_else(|| {
        format!("SID address {addr}: use $D420-$D7E0 or $DE00-$DFE0 in steps of $20")
    })?;
    Ok((base, model))
}

fn parse_sid(s: &str) -> Result<SidModel, String> {
    SidModel::parse(s).ok_or_else(|| format!("unknown SID model {s} (6581 or 8580)"))
}

fn run_update(check: bool, dry_run: bool, pretend: Option<&str>) -> Result<(), String> {
    use badline_cli::update;
    let current = pretend.unwrap_or(update::CURRENT);
    let Some(u) = update::check_from(current)? else {
        println!("badline {current} is the newest version");
        return Ok(());
    };
    println!(
        "badline {} is available (running {current}): {}",
        u.tag, u.page
    );
    if check {
        return Ok(());
    }
    // Decide before downloading: a package manager's install only gets the note.
    let exe = if dry_run {
        None
    } else {
        Some(update::replaceable_exe().map_err(|e| format!("not updating: {e}"))?)
    };
    println!("downloading {} …", u.asset);
    let bin = update::download(&u)?;
    println!("verified ({} bytes)", bin.len());
    match exe {
        Some(exe) => {
            update::replace(&exe, &bin)?;
            println!("installed {} at {}", u.tag, exe.display());
        }
        None => println!("dry run: nothing replaced"),
    }
    Ok(())
}

fn run_hvsc(action: &str, words: &[String], dir: Option<PathBuf>) -> Result<(), String> {
    use badline_cli::hvsc;
    let dl = hvsc::download_dir();
    let root = || -> Result<PathBuf, String> {
        let d = dir.clone().unwrap_or_else(|| dl.clone());
        hvsc::find_root(&d).ok_or_else(|| {
            format!(
                "{}: no tune folder (badline hvsc download, or --dir <HVSC folder>)",
                d.display()
            )
        })
    };
    match action {
        "latest" => {
            let (v, url) = hvsc::latest()?;
            println!("HVSC #{v}: {url}");
        }
        "download" => {
            let dest = dir.clone().unwrap_or(dl);
            let (v, root) = hvsc::download(&dest, &mut |msg, frac| {
                match frac {
                    Some(f) => eprint!("\r{msg} ({:.0} %)   ", f * 100.0),
                    None => eprint!("\r{msg}   "),
                }
                true
            })?;
            eprintln!();
            println!("HVSC #{v} in {}", root.display());
        }
        "scan" | "search" => {
            let root = root()?;
            let t0 = std::time::Instant::now();
            let lib = hvsc::Library::scan(&root)?;
            let secs = t0.elapsed().as_secs_f64();
            if action == "scan" {
                let known = lib.tunes.iter().filter(|t| !t.lengths.is_empty()).count();
                let multi = lib.tunes.iter().filter(|t| t.sids > 1).count();
                let songs: u32 = lib.tunes.iter().map(|t| t.songs as u32).sum();
                println!(
                    "{}: {} tunes ({songs} songs) in {} groups, {known} with song lengths \
                     ({} database entries), {multi} multi-SID – {secs:.1} s",
                    root.display(),
                    lib.tunes.len(),
                    lib.groups().len(),
                    lib.songlengths
                );
            } else {
                let q = words.join(" ");
                for i in lib.search(&q, 50) {
                    let t = &lib.tunes[i];
                    let len = t
                        .length(t.start_song)
                        .map(|ms| format!("{}:{:02}", ms / 60_000, ms / 1000 % 60))
                        .unwrap_or_else(|| "?".into());
                    println!(
                        "{}  –  {} / {} ({}), {} song(s), {len}",
                        t.path, t.name, t.author, t.released, t.songs
                    );
                }
            }
        }
        a => {
            return Err(format!(
                "unknown action {a} (scan, search, download, latest)"
            ));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mcp_without_value_leaves_the_file_alone() {
        let c = Cli::try_parse_from(["badline", "--mcp", "game.crt"]).unwrap();
        assert_eq!(c.file.as_deref(), Some(std::path::Path::new("game.crt")));
        assert_eq!(c.gui.mcp.as_deref(), Some("127.0.0.1:6464"));
        let c = Cli::try_parse_from(["badline", "--mcp=127.0.0.1:7000", "game.crt"]).unwrap();
        assert_eq!(c.gui.mcp.as_deref(), Some("127.0.0.1:7000"));
        assert_eq!(c.file.as_deref(), Some(std::path::Path::new("game.crt")));
    }
}
