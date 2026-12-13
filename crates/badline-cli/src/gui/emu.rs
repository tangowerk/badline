//! Emulation thread: owns the C64 and the audio stream, runs at the pace the display
//! sync sets (PAL speed on the wall clock, or locked to the display's VSync – see
//! [`super::sync`]; unthrottled in warp), publishes finished frames and a status
//! snapshot for the render thread, and handles media (drives, images, write-back).

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use super::autoahead::AutoAhead;
use super::autowarp::{self, AutoWarp};
use super::rewind::Rewind;
use badline_core::c64::C64;
use badline_core::c64::debug::{Debugger, Stop};
use badline_core::c64::kernal::ascii_to_petscii;
use badline_core::c64::roms::Roms;
use badline_core::c64::sid::{Board, SidModel};
use badline_core::c64::vic::VicModel;
use badline_core::drive::DosRom;
use badline_core::media::Disk;
use badline_core::vdrive::{Storage, VDrive};

use super::config::DriveMode;
use super::sound::Audio;
use super::states::{self, MediaPaths, Meta, Store, Which};
use super::sync::DisplaySync;
use crate::timing::audio::RateControl;
use crate::timing::wsola::Wsola;
use crate::timing::{Prefs, Target};
use crate::util;

/// Audio latency target (KC: ~20 ms).
pub const AUDIO_LATENCY: Duration = Duration::from_millis(20);
/// Cycles per paced chunk (~1 ms): input latency and pacing granularity.
/// Inspector panel state in the emulation thread (#80/#81).
struct Inspect {
    dbg: Debugger,
    /// RAM bytes held at a value (cheats), written before every chunk.
    freeze: Vec<(u16, u8)>,
    /// Why the debugger stopped the machine.
    stop: Option<String>,
    /// Pause at the end of the running frame.
    frame_step: bool,
}

/// Cycles per debugger slice while a remote monitor client is connected.
const BINMON_SLICE: u64 = 2_000;
const CHUNK: u64 = 985;
/// Falling this far behind the schedule re-bases it instead of racing (s).
const MAX_LAG: f64 = 0.1;
/// Frames published at most this often in warp.
const WARP_FRAME_INTERVAL: Duration = Duration::from_millis(15);
/// Frames kept for the render thread (blending needs two around the display time).
const KEEP_FRAMES: usize = 4;
/// Wall time per rewind step: copies are 10 frames apart, so rewinding runs at 2.5×.
const REWIND_STEP: Duration = Duration::from_millis(80);
/// Status snapshot interval (drive LED brightness is averaged over it).
const STATUS_INTERVAL: Duration = Duration::from_millis(40);
/// Give up a power-on autostart after this many cycles (~10 min PAL).
const AUTOSTART_MAX_CYCLES: u64 = 600_000_000;
/// Give up loading a file from the directory list after ~1 min.
const LOAD_MAX_CYCLES: u64 = 60_000_000;

/// A finished VIC-II frame (color indices; rows rotated per
/// [`geometry::rotation`](super::geometry::rotation) of its model).
pub struct Frame {
    /// Unique per published frame (texture cache key).
    pub seq: u64,
    /// Frame number of the pacing schedule (counts every emulated frame).
    pub n: u64,
    /// Completion time relative to [`Shared::epoch`] (wall clock).
    pub at: Duration,
    /// VIC-II revision that drew it (geometry, crop, aspect).
    pub model: VicModel,
    pub pixels: Box<[u8]>,
    /// Sprite hitboxes (#94) in frame coordinates, when shown.
    pub boxes: Vec<super::hitbox::SpriteBox>,
    /// Layer of every pixel (`vic::layer` codes, rows like `pixels`) while layer
    /// effects (#24) are on.
    pub layers: Option<Box<[u8]>>,
}

impl Frame {
    pub fn width(&self) -> usize {
        self.model.timing().fb_width
    }

    pub fn height(&self) -> usize {
        self.model.timing().lines as usize
    }
}

/// One directory entry for the drive page.
#[derive(Clone, Debug, PartialEq)]
pub struct DirEntry {
    pub blocks: u16,
    /// Raw PETSCII name (for LOAD).
    pub raw: Vec<u8>,
    /// Display name.
    pub name: String,
    pub kind: String,
}

/// Directory of the medium in a drive.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Listing {
    pub title: String,
    /// Raw header of a disk image: name (16 bytes) + ID and DOS type (5 bytes).
    pub header: Option<Vec<u8>>,
    pub entries: Vec<DirEntry>,
    pub free: Option<u16>,
    /// Why there is no listing (no disk, not decodable …).
    pub note: Option<String>,
}

/// Snapshot of one drive slot.
#[derive(Clone, Debug, Default)]
pub struct DriveStatus {
    pub mode: DriveMode,
    /// Image file or host folder.
    pub media: Option<PathBuf>,
    pub has_disk: bool,
    /// Head position in half tracks (track = half / 2 + 1, .5 steps).
    pub half_track: u8,
    pub motor: bool,
    pub rpm: f64,
    /// LED brightness 0..=1 over the last status interval.
    pub led: f32,
    /// Unsaved changes on the disk.
    pub modified: bool,
    pub write_protect: bool,
    /// Virtual drive: storage description and DOS status.
    pub vdrive: Option<(String, String)>,
    pub traps: bool,
    /// Directory (refreshed on media change and on request).
    pub listing: Option<Listing>,
    /// Disk set (#74, drive 8): position of the disk inside and the set's size.
    pub set: Option<(usize, usize)>,
    /// The disk is a real one in a Greaseweazle drive (#70): its progress.
    pub live: Option<crate::gw::live::Status>,
}

impl DriveStatus {
    pub fn track(&self) -> f32 {
        self.half_track as f32 / 2.0 + 1.0
    }
}

/// Snapshot of the emulation for the UI.
#[derive(Clone, Debug, Default)]
pub struct Status {
    /// The C64 sits in the BASIC editor's key wait (READY prompt, nothing typed).
    pub at_prompt: bool,
    /// VIC-II revision (= machine preset) of the running machine.
    pub model: VicModel,
    pub drives: [DriveStatus; 2],
    /// An image written onto the Greaseweazle's disk: running or the last one.
    pub gw_write: Option<crate::gw::write::Progress>,
    pub dos_rom: bool,
    pub has_audio: bool,
    pub audio_rate: u32,
    /// Current host rate after the drift nudge.
    pub rate: u32,
    pub fill: usize,
    pub target: usize,
    /// Pitch-preserving speed adjustment (WSOLA) is on.
    pub keep_pitch: bool,
    pub underruns: u64,
    pub autostart: bool,
    /// The display setup's test machine runs (the user's machine is parked).
    pub setup: bool,
    pub joy: [u8; 2],
    /// Plugged cartridge: (name, hardware type).
    pub cart: Option<(String, String)>,
    /// The cartridge's flash differs from its file (EasyFlash, Retro Replay).
    pub cart_modified: bool,
    /// The cartridge has a freeze button (#67/#135).
    pub cart_freeze: bool,
    /// File the cartridge came from (write-back target).
    pub cart_path: Option<PathBuf>,
    /// Last opened T64 archive and its entry names (pick another entry from it).
    pub t64: Option<(PathBuf, Vec<String>)>,
    /// Datasette (`None` = no tape).
    pub tape: Option<TapeStatus>,
    /// Counts saved states (the States page re-reads the list when it moves).
    pub states_gen: u64,
    /// Name of the running program (window title), see `Emu::program_label`.
    pub program: Option<String>,
    /// Modem (`None` = not attached).
    pub modem: Option<ModemStatus>,
    /// WiC64 (`None` = not plugged in).
    pub wic64: Option<Wic64Status>,
    /// Run-ahead frames in use (automatic or fixed).
    pub run_ahead: u32,
    /// Automatic run-ahead: level measured for the running program (to store).
    pub run_ahead_learned: Option<(String, u32)>,
    /// Video recording running: seconds recorded so far.
    pub recording: Option<f64>,
    /// The medium opened last as auto detection knows it (#132).
    pub medium: Option<MediumInfo>,
    /// Control port pad 1 drives because of that medium (0 = port 1).
    pub pad_port: Option<usize>,
    /// A suggestion waiting for accept / decline.
    pub proposal: Option<super::detect::Proposal>,
    /// SID tune playing (#43; `None` = no tune started since the last open).
    pub tune: Option<TuneStatus>,
    /// SID registers and envelopes now (music visuals, #45).
    pub sid: SidView,
}

/// What the music visuals (#45) look at: per voice frequency, control register and
/// envelope level, the filter and the volume.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct SidView {
    pub freq: [u16; 3],
    pub ctrl: [u8; 3],
    pub env: [u8; 3],
    pub pw: [u16; 3],
    pub fc: u16,
    pub res_filt: u8,
    pub mode_vol: u8,
    /// Chip clock (Hz).
    pub clock: f32,
}

impl SidView {
    pub fn of(sid: &badline_core::c64::sid::Sid) -> SidView {
        let v = &sid.voices;
        SidView {
            freq: [v[0].freq, v[1].freq, v[2].freq],
            ctrl: [v[0].ctrl, v[1].ctrl, v[2].ctrl],
            env: [v[0].env, v[1].env, v[2].env],
            pw: [v[0].pw, v[1].pw, v[2].pw],
            fc: sid.fc,
            res_filt: sid.res_filt,
            mode_vol: sid.mode_vol,
            clock: sid.clock_hz() as f32,
        }
    }
}

/// The SID tune the machine plays (jukebox, #43).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TuneStatus {
    pub path: PathBuf,
    pub name: String,
    pub author: String,
    pub released: String,
    /// 1-based.
    pub song: u16,
    pub songs: u16,
    /// Emulated time since the song started (stands still while paused; `None` =
    /// still starting).
    pub elapsed_ms: Option<u64>,
    /// The chip it plays on.
    pub chip: SidModel,
}

/// MEDIA info card (#132).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct MediumInfo {
    pub name: String,
    pub fingerprint: String,
    /// What is remembered for it, one line each.
    pub lines: Vec<String>,
    /// Remembered answers the GUI applies (paddles port 0/1, light pen).
    pub pots: Option<usize>,
    pub light_pen: bool,
}

/// Where and how to record a video (#57).
#[derive(Clone, Debug)]
pub struct RecordReq {
    pub dir: PathBuf,
    /// Picture area (visible, full, window; smart records the visible area).
    pub crop: String,
    pub palette: String,
    /// Record the window as shown at this size (physical pixels).
    pub window: Option<(usize, usize)>,
}

/// A running recording.
struct Rec {
    r: crate::record::Recorder,
    crop: crate::screenshot::Crop,
    model: VicModel,
    /// SID samples since the last frame.
    audio: Vec<f32>,
    /// Pictures come from the window (`Shared::window_frame`).
    window: bool,
    /// Marks set during the recording (seconds, label), written next to the video.
    marks: Vec<(f64, String)>,
}

/// `badline-<program>-<date>-<time><tag>.mp4` in `dir` (local time).
fn recording_path(dir: &std::path::Path, program: &str, tag: &str) -> PathBuf {
    let name: String = program
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || c == '-' {
                c
            } else {
                '_'
            }
        })
        .take(40)
        .collect();
    let name = name.trim_matches('_');
    let stamp = chrono::Local::now().format("%Y%m%d-%H%M%S");
    let base = if name.is_empty() {
        format!("badline-{stamp}{tag}")
    } else {
        format!("badline-{name}-{stamp}{tag}")
    };
    (0..)
        .map(|n| {
            dir.join(if n == 0 {
                format!("{base}.mp4")
            } else {
                format!("{base}-{n}.mp4")
            })
        })
        .find(|p| !p.exists())
        .unwrap()
}

/// Snapshot of the modem.
#[derive(Clone, Debug, Default)]
pub struct ModemStatus {
    pub iface: &'static str,
    pub baud: u32,
    pub link: crate::modem_net::Link,
    /// Bytes sent / received on this connection.
    pub bytes: (u64, u64),
}

/// Snapshot of the WiC64.
#[derive(Clone, Debug)]
pub struct Wic64Status {
    pub settings: crate::wic64_net::Settings,
    /// A transfer or network request is running.
    pub active: bool,
    /// Host of the last network request.
    pub host: Option<String>,
}

/// Snapshot of the datasette.
#[derive(Clone, Debug, Default)]
pub struct TapeStatus {
    /// File the tape came from or will be saved to.
    pub path: Option<PathBuf>,
    pub button: badline_core::c64::datasette::Button,
    pub motor: bool,
    pub seconds: f64,
    pub length: f64,
    pub counter: u32,
    /// Recorded since insert or the last save.
    pub modified: bool,
}

/// State shared between the emulation and render threads.
pub struct Shared {
    pub epoch: Instant,
    pub frames: Mutex<VecDeque<Arc<Frame>>>,
    /// Signalled when a frame is published.
    pub frame_ready: Condvar,
    /// Display timing between the render and the emulation thread.
    pub sync: Mutex<DisplaySync>,
    pub warp: AtomicBool,
    pub paused: AtomicBool,
    /// Emulation speed in ‰ of PAL realtime (updated twice a second).
    pub speed: AtomicU32,
    /// Share of wall time the emulation thread spent emulating, in ‰ (same
    /// window as `speed`): low with a low speed = something else paces it.
    pub busy: AtomicU32,
    /// Last error or notice (status line / title bar).
    pub message: Mutex<Option<(Instant, String)>>,
    pub status: Mutex<Status>,
    /// Machine state for the inspector panel (#80/#81) while it is open.
    pub debug: Mutex<Option<Arc<super::inspector::Snap>>>,
    /// SID oscilloscope (#39) while it is on: the last [`SCOPE_LEN`] samples of
    /// voices 1-3 and the mixed output.
    pub scope: Mutex<Option<Arc<[Vec<i16>; 4]>>>,
    /// Spectrum bands (#40), 0..1, while the display is on.
    pub spectrum: Mutex<Option<Arc<[f32; super::spectrum::BANDS]>>>,
    /// Window recording: the render thread reads the presented pictures back while
    /// set and leaves the newest here.
    pub window_capture: AtomicBool,
    pub window_frame: Mutex<Option<Arc<crate::record::WinImage>>>,
    /// `gui` MCP tool calls waiting for the window (args, answer).
    pub gui_requests: Mutex<Vec<GuiRequest>>,
}

pub type GuiRequest = (serde_json::Value, Sender<Result<String, String>>);

/// Samples kept per oscilloscope trace (43 ms at 48 kHz; the view picks a
/// triggered window inside).
pub const SCOPE_LEN: usize = 2048;

impl Shared {
    pub fn new() -> Self {
        Shared {
            epoch: Instant::now(),
            frames: Mutex::new(VecDeque::new()),
            frame_ready: Condvar::new(),
            sync: Mutex::new(DisplaySync::new(
                Target::PAL,
                Prefs {
                    mode_switch: false,
                    ..Prefs::default()
                },
                0.0,
            )),
            warp: AtomicBool::new(false),
            paused: AtomicBool::new(false),
            speed: AtomicU32::new(0),
            busy: AtomicU32::new(0),
            message: Mutex::new(None),
            status: Mutex::new(Status::default()),
            debug: Mutex::new(None),
            scope: Mutex::new(None),
            spectrum: Mutex::new(None),
            gui_requests: Mutex::new(Vec::new()),
            window_capture: AtomicBool::new(false),
            window_frame: Mutex::new(None),
        }
    }

    /// Seconds since [`Shared::epoch`] (the display sync's time base).
    pub fn now(&self) -> f64 {
        self.epoch.elapsed().as_secs_f64()
    }

    /// Wait until a frame numbered ≥ `n` is published or `until` (s) passed;
    /// returns the frame `n` if it is there, else the newest.
    pub fn wait_frame(&self, n: u64, until: f64) -> Option<Arc<Frame>> {
        let mut q = self.frames.lock().unwrap();
        loop {
            if q.back().is_some_and(|f| f.n >= n) {
                return q.iter().find(|f| f.n == n).or(q.back()).cloned();
            }
            let left = until - self.now();
            if left <= 0.0 {
                return q.back().cloned();
            }
            q = self
                .frame_ready
                .wait_timeout(q, Duration::from_secs_f64(left))
                .unwrap()
                .0;
        }
    }

    pub fn notice(&self, msg: String) {
        eprintln!("{msg}");
        *self.message.lock().unwrap() = Some((Instant::now(), msg));
    }
}

impl Default for Shared {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Clone, Debug)]
pub enum Cmd {
    /// Keyboard matrix (`[col]` = row bits) and RESTORE.
    Keys([u8; 8], bool),
    /// Pause (true) or resume the emulation.
    Pause(bool),
    /// A 1541 DOS ROM became available (downloaded while running).
    SetDos(DosRom),
    /// Parallel-cable speeder on drive 8 (or none): power-cycles the machine.
    SetSpeeder(Option<crate::roms::DriveRoms>),
    /// Type host text through the keyboard matrix (clipboard paste).
    Paste(String),
    /// Joystick bits for ports 1 and 2.
    Joy([u8; 2]),
    /// Autostart a file (hard reset, then load/run it). Disks in the drives stay.
    Open(PathBuf),
    /// Jukebox (#43): play song `song` (1-based, 0 = the file's start song) of a SID
    /// file, on `chip` when given (the tune's own chip) instead of the chosen one.
    PlayTune {
        path: PathBuf,
        song: u16,
        chip: Option<SidModel>,
    },
    /// Put an image (or, for a virtual drive, a folder) into a drive, no reset.
    Insert(u8, PathBuf),
    /// Insert the real disk from the Greaseweazle drive (#70).
    /// The Greaseweazle's disk as this drive's disk (#70).
    /// Real disk for a drive: pitch, real time (else read completely first).
    InsertLive(u8, crate::gw::live::Pitch, bool),
    /// Write this drive's disk onto the Greaseweazle's disk (#70, M54 S3); true =
    /// 96 TPI drive.
    WriteReal(u8, bool),
    Eject(u8),
    /// Pull the cartridge out (power cycle without it).
    EjectCart,
    /// Press the cartridge's freeze button (#67).
    Freeze,
    /// Write the cartridge's flash back to its CRT file.
    SaveCart,
    /// Forget the cartridge's flash changes (no prompt any more).
    DiscardCart,
    /// Autostart entry `n` of a T64 archive.
    OpenT64(PathBuf, usize),
    /// Autostart the badline terminal (#78) with this phone book.
    Terminal(Vec<crate::modem_net::Entry>),
    /// WiC64 plugged in with these settings, or pulled (`None`).
    Wic64(Option<crate::wic64_net::Settings>),
    /// Plug the WiC64 in, restart and load the portal from its server.
    Wic64Portal(crate::wic64_net::Settings),
    /// Put a TAP image into the datasette (no reset).
    InsertTape(PathBuf),
    /// Insert an empty tape that will be saved as this file.
    BlankTape(PathBuf),
    EjectTape,
    /// Forget the tape's unsaved recording (the write-back prompt's Discard).
    DiscardTape,
    /// Press a datasette key.
    TapeKey(badline_core::c64::datasette::Button),
    /// Wind the tape back to its start at once.
    TapeRewindStart,
    /// Write the tape (with recordings) to its file as TAP v1.
    SaveTape,
    /// Write the drive's disk back to its file (D64 only if clean, else G64 beside it).
    Save(u8),
    /// Forget the drive's changes (no prompt any more).
    Discard(u8),
    SetDrive(u8, DriveMode),
    WriteProtect(u8, bool),
    Traps(bool),
    /// SID chip for the next power cycle.
    Sid(SidModel),
    /// VIC-II revision for the next power cycle.
    Vic(badline_core::c64::vic::VicModel),
    /// Board audio output stage (takes effect at once).
    Board(Board),
    Digiboost(bool),
    /// Second SID chip: address and model (`None` = same as the first); `None` =
    /// none (takes effect at once).
    Sid2(Option<(u16, Option<SidModel>)>),
    /// Extra SIDs in stereo (first left, second right) or summed.
    SidStereo(bool),
    PortDevice(usize, badline_core::c64::input::PotDevice),
    /// Pad 2nd/3rd fire on the POT lines of a port (only while no paddles, mouse
    /// or Koala Pad is plugged in there).
    PotButtons(usize, [bool; 2]),
    /// Captured host mouse (#20): motion in device units and buttons [left, right]
    /// for the device in a port (see `gui::mouse`).
    HostMouse(usize, (i32, i32), [bool; 2]),
    /// Light pen / gun in port 1 on the host mouse (#21, `gui::pen`); `None` = the
    /// pointer is off the picture or no pen is selected.
    LightPen(Option<badline_core::c64::input::LightPen>),
    /// Re-read the directory of a drive.
    List(u8),
    /// `LOAD"<name>",<dev>,1` + RUN at the BASIC prompt.
    LoadFile(u8, Vec<u8>),
    /// Output volume 0..=1 (0 = mute).
    Volume(f32),
    /// Modem interface (`None` = off), phone book, sounds.
    Modem(
        Option<badline_core::c64::modem::Interface>,
        Vec<crate::modem_net::Entry>,
        bool,
    ),
    /// An MCP request (POST body) on the running machine (`badline --mcp`); the
    /// response goes back through `reply`.
    Mcp(String, Sender<crate::mcp::HttpResponse>),
    /// Remote monitor (#82): a client connected, sent a request or left.
    Binmon(crate::binmon::Event),
    /// Inspector panel (#80/#81) open (the machine runs under its debugger) or closed.
    Inspector(bool),
    /// A request of the inspector panel.
    Debug(super::inspector::DebugCmd),
    /// Keep the pitch when the speed follows the display (WSOLA time stretch
    /// instead of rate adjustment).
    KeepPitch(bool),
    /// Display setup: park the running machine and start the test program, poke
    /// its control bytes/status text, or go back to the parked machine.
    Setup(SetupCmd),
    /// Save the machine as a new entry of the state list.
    SaveState,
    /// Snapshot cartridge (#58): the machine as a startable EasyFlash CRT in this
    /// folder.
    SnapCart(PathBuf),
    /// The same snapshot as a startable program (.prg, LOAD + RUN) in this folder.
    SnapPrg(PathBuf),
    /// Run-ahead frames (#35, 0 = off).
    /// Run-ahead frames; `None` = automatic (#148).
    RunAhead(Option<u32>),
    /// Rewind buffer length in seconds (#49, 0 = off).
    RewindBuffer(u32),
    /// Rewind key held (true) or released.
    Rewind(bool),
    /// Instant replay buffer length in seconds (#56, 0 = off).
    ReplayBuffer(u32),
    /// Interlace blender (#26) on / off.
    Interlace(bool),
    /// Layer effects (#24) on / off: frames carry the VIC's layer map.
    LayerFx(bool),
    /// Sprite hitboxes (#94) on / off.
    Hitboxes(bool),
    /// Auto detection switches (#132).
    Detect(super::detect::DetectConfig),
    /// Where pad 1 goes without a medium's port (0 = port 1), and whether a light pen
    /// is selected (the light pen proposal is pointless then).
    PadPort(usize, bool),
    /// Answer to the waiting proposal.
    Answer(super::detect::Proposal, bool),
    /// Joystick port chosen by hand for the running medium (0 = port 1).
    ManualPort(usize),
    /// Forget what is remembered about the running medium.
    ForgetMedium,
    /// SID oscilloscope (#39) on / off.
    Scope(bool),
    /// Voice mixer (#40): mute/solo, panorama.
    Mixer(badline_core::c64::sid::Mixer),
    /// Spectrum display (#40) on / off.
    Spectrum(bool),
    /// The CRT degauss sound (#29), mixed into the C64's sound.
    DegaussSound,
    /// Save the instant replay as a video (folder, picture area, palette), or as
    /// an animated GIF (true).
    SaveReplay(RecordReq, bool),
    /// Rip graphics and music (#92) into a new folder below this one (on a copy of
    /// the machine, in a background thread).
    Rip(PathBuf),
    /// Video recording (#57) on / off: start one into the folder with this picture
    /// area and palette, or stop the running one.
    Record(RecordReq),
    /// A mark at the current recording time (label), saved next to the video.
    RecordMark(String),
    /// Replace the machine with a saved state.
    LoadState(Which),
    /// Save on quit / continue at the next start (setting).
    Resume(bool),
    /// Auto-warp while loading on/off (#36).
    AutoWarp(bool),
    /// Real disks in real time (M54 S6) – for the next one put in.
    GwRealtime(bool),
    /// Disk sets (#74): change the disk when the program asks for another one.
    AutoDiskSwap(bool),
    /// Disk sets: put the next disk of drive 8's set in.
    NextDisk,
    /// Reset button (RAM kept).
    Reset,
    /// Power cycle (disks stay in the drives).
    HardReset,
    Warp(bool),
    Quit,
}

/// Display setup commands (see [`Cmd::Setup`]).
#[derive(Clone, Debug)]
pub enum SetupCmd {
    Enter,
    /// RAM writes into the test machine (control bytes, status rows).
    Poke(Vec<(u16, u8)>),
    Leave,
}

/// The user's machine while the display setup's test machine runs.
struct Parked {
    c64: Box<C64>,
    autostart: Option<Autostart>,
    user_warp: bool,
}

impl Setup {
    /// The C64 ROMs, with the speeder's KERNAL when one is set.
    pub fn machine_roms(&self) -> Roms {
        let mut r = self.roms.clone();
        if let Some(k) = self.speeder.as_ref().and_then(|s| s.kernal.as_ref())
            && k.len() == r.kernal.len()
        {
            r.kernal.copy_from_slice(k);
        }
        r
    }
}

/// Drive setup the emulation starts with.
#[derive(Clone)]
pub struct Setup {
    pub roms: Roms,
    pub dos: Option<DosRom>,
    /// Parallel-cable speeder on drive 8 (KERNAL, DOS, expansion), M54 S4.
    pub speeder: Option<crate::roms::DriveRoms>,
    pub modes: [DriveMode; 2],
    pub traps: bool,
    pub volume: f32,
    pub sid: SidModel,
    pub vic: badline_core::c64::vic::VicModel,
    pub board: Board,
    pub digiboost: bool,
    /// Second SID chip (address, model; `None` model = same as the first).
    pub sid2: Option<(u16, Option<SidModel>)>,
    /// Extra SIDs in stereo.
    pub sid_stereo: bool,
    pub ports: [badline_core::c64::input::PotDevice; 2],
    /// Pitch-preserving speed adjustment (WSOLA).
    pub keep_pitch: bool,
    /// ROM folder (the MCP tool `machine_reset` loads from it).
    pub roms_dir: PathBuf,
    /// Saved states (list + resume state).
    pub states_dir: PathBuf,
    /// Save the machine on quit; continue from it when started without a file.
    pub resume: bool,
    /// Warp while a program loads (#36).
    pub auto_warp: bool,
    /// Real disks in real time (M54 S6), else read completely first.
    pub gw_realtime: bool,
    /// Disk sets (#74): put in the disk the program asks for.
    pub auto_disk_swap: bool,
    /// Auto detection (#132).
    pub detect: super::detect::DetectConfig,
    /// Run-ahead frames (#35, 0 = off) when not automatic.
    pub run_ahead: u32,
    /// Automatic run-ahead (#148): measured per title.
    pub run_ahead_auto: bool,
    /// Levels measured earlier, by program name.
    pub run_ahead_titles: std::collections::BTreeMap<String, u32>,
    /// Rewind buffer in seconds (#49, 0 = off).
    pub rewind_seconds: u32,
    /// Instant replay buffer in seconds (#56, 0 = off).
    pub replay_seconds: u32,
    /// Modem (#77) and its phone book / sounds (#78).
    pub modem: Option<badline_core::c64::modem::Interface>,
    pub phonebook: Vec<crate::modem_net::Entry>,
    pub modem_sound: bool,
    /// WiC64 (#61) settings when plugged in.
    pub wic64: Option<crate::wic64_net::Settings>,
}

/// What sits in a drive slot, carried across power cycles.
enum Media {
    None,
    Disk(Disk),
    Storage(Storage),
}

pub struct Emu {
    c64: Box<C64>,
    setup: Setup,
    audio: Audio,
    rc: RateControl,
    rate: u32,
    /// Emulation speed of the pacing schedule (audio follows it).
    speed: f64,
    /// Time stretch for `Setup::keep_pitch`.
    wsola: Wsola,
    /// Embedded MCP server state and a spare machine to swap in while the real
    /// one is lent to it.
    mcp: Option<(crate::mcp::State, Box<C64>)>,
    /// Remote monitor client (#82): protocol state and its outgoing channel. While
    /// connected the machine runs under its debugger.
    binmon: Option<(crate::binmon::Session, Sender<Vec<u8>>)>,
    /// Inspector panel open (#80/#81): its debugger, frozen bytes, last stop.
    inspect: Option<Inspect>,
    debug_seq: u64,
    stretched: Vec<f32>,
    shared: Arc<Shared>,
    /// Frame being emulated (pacing schedule number) and the cycle it started at.
    frame_no: u64,
    frame_start: u64,
    /// Model the pacing is set up for, its cycles per frame and clock (Hz).
    model: VicModel,
    frame_cycles: f64,
    clock_hz: f64,
    /// Preset forced by the last opened file (NTSC-only PSID tune, a medium's
    /// PAL/NTSC hint) instead of `setup.vic`, until another file is opened.
    model_override: Option<VicModel>,
    /// SID chip the jukebox asked for (the tune's own) instead of `setup.sid`, until
    /// another file is opened.
    sid_override: Option<SidModel>,
    /// Song the next SID autostart plays (0 = the file's start song).
    tune_song: u16,
    /// The tune started last and the cycle its song started at.
    tune: Option<(TuneStatus, Option<u64>)>,
    /// Auto detection (#132): the medium opened last, how to open it again, the
    /// remembered settings and the probe sampling its run.
    ident: Option<super::detect::Session>,
    ident_src: Option<(PathBuf, Option<usize>)>,
    media_store: super::detect::Store,
    detect_probe: badline_core::c64::detect::Probe,
    /// Pad 1's port from the GUI's settings and whether a light pen is selected.
    pad_port: (usize, bool),
    /// Frame of the last screen-text check (PAL/NTSC hints on screen).
    screen_check: u64,
    /// Effective warp (user's F10, a running autostart or auto-warp).
    warp: bool,
    user_warp: bool,
    /// Warp while a program loads (#36).
    auto: AutoWarp,
    /// Per-frame measurements for `auto`.
    probe: autowarp::Probe,
    /// A key or joystick direction was pressed since the last frame end.
    input_seen: bool,
    autostart: Option<Autostart>,
    seen_frame: u64,
    seq: u64,
    published_at: Duration,
    last_sample: f32,
    keys: ([u8; 8], bool),
    joy: [u8; 2],
    /// File behind each drive's medium (image or host folder).
    media: [Option<PathBuf>; 2],
    /// Real disks in a Greaseweazle drive (#70) per slot.
    live: [Option<crate::gw::live::LiveDisk>; 2],
    /// A real disk in real time is in: no warp meanwhile.
    streaming: bool,
    /// Real disks in real time (M54 S6), else read completely first.
    gw_realtime: bool,
    /// Real-disk write problems already told (per drive).
    live_told: [usize; 2],
    /// A released real disk still writing back (the next one waits for it).
    live_finish: Option<std::thread::JoinHandle<()>>,
    /// An image being written onto the Greaseweazle's disk (#70, M54 S3).
    gw_write: Option<std::sync::Arc<std::sync::Mutex<crate::gw::write::Progress>>>,
    gw_write_told: bool,
    /// Drive mechanics before a real disk went in: the phase lock changes speed
    /// and wobble while it is in, an image inserted afterwards gets these back.
    live_mech: [Option<badline_core::drive::MechConfig>; 2],
    /// Disk set of drive 8 (#74): its images in order (empty = no set).
    disk_set: Vec<PathBuf>,
    set_watch: crate::diskset::Watcher,
    /// Light pen from the host mouse (#21): kept on whatever machine runs (power
    /// cycles, states and rewind replace it).
    pen: Option<badline_core::c64::input::LightPen>,
    /// CRT file of the plugged cartridge.
    cart_path: Option<PathBuf>,
    /// TAP file of the tape in the datasette.
    tape_path: Option<PathBuf>,
    /// LED-on drive cycles and drive cycles at the last status snapshot.
    led_mark: [(u64, u64); 2],
    listings: [Option<Listing>; 2],
    status_t: Instant,
    t64: Option<(PathBuf, Vec<String>)>,
    parked: Option<Box<Parked>>,
    /// Name of the program started last (state metadata).
    program: Option<String>,
    states: Store,
    states_gen: u64,
    run_ahead: u32,
    ahead_auto: bool,
    auto_ahead: AutoAhead,
    ahead_titles: std::collections::BTreeMap<String, u32>,
    /// Time the frame-end work takes (pacing finishes the frame that much earlier).
    end_cost: EndCost,
    /// Real-time pacing of the next chunk: when its first cycle is due (s since
    /// [`Shared::epoch`]) and the speed factor – real disks lock to it (None in warp).
    sched: Option<(f64, f64)>,
    rewind: Rewind<C64>,
    /// Video recording (#57).
    rec: Option<Rec>,
    /// Instant replay (#56): the last seconds as frames + sound, and the sound of
    /// the frame being made.
    replay: crate::replay::Replay,
    replay_audio: Vec<f32>,
    /// Interlace blender (#26), when on.
    interlace: Option<super::interlace::Interlace>,
    /// Sprite hitboxes (#94): the VIC keeps its layer map.
    hitboxes: bool,
    /// Layer effects (#24): frames carry the layer map.
    layer_fx: bool,
    /// SID oscilloscope (#39): traces being collected, publish counter.
    scope: Option<[VecDeque<i16>; 4]>,
    scope_tick: u32,
    /// Voice mixer (#40), applied to whichever machine runs.
    mixer: badline_core::c64::sid::Mixer,
    /// Spectrum display (#40): the last samples and the shown (decaying) bands.
    spectrum: Option<(VecDeque<f32>, [f32; super::spectrum::BANDS])>,
    spectrum_tick: u32,
    /// Network side of the modem and its pending sound samples.
    net: crate::modem_net::NetModem,
    /// WiC64 host side (#61).
    wic: crate::wic64_net::NetWic64,
    /// Portal download running (Start portal).
    portal: Option<std::sync::mpsc::Receiver<Result<Vec<u8>, String>>>,
    modem_sfx: std::collections::VecDeque<f32>,
    rewinding: bool,
    rewind_t: Instant,
}

impl Emu {
    /// Append this chunk to the oscilloscope traces and publish them about once a
    /// frame. A replaced machine (state load, power cycle) gets the tap switched on
    /// again here.
    fn feed_scope(&mut self, samples: &[f32]) {
        if !self.c64.bus.sid.scope.on {
            self.c64.set_scope(true);
        }
        let voices = self.c64.take_scope();
        let Some(tr) = &mut self.scope else { return };
        for (t, v) in tr.iter_mut().zip(&voices) {
            t.extend(v.iter().copied());
        }
        tr[3].extend(
            samples
                .iter()
                .map(|&x| (x * 32767.0).clamp(-32768.0, 32767.0) as i16),
        );
        for t in tr.iter_mut() {
            let n = t.len().saturating_sub(SCOPE_LEN);
            t.drain(..n);
        }
        self.scope_tick += 1;
        if self.scope_tick >= 16 {
            self.scope_tick = 0;
            let snap = tr.clone().map(Vec::from);
            *self.shared.scope.lock().unwrap() = Some(Arc::new(snap));
        }
    }

    /// Keep the last samples for the spectrum and publish its bands about 25 times
    /// a second (peaks fall off smoothly).
    fn feed_spectrum(&mut self, samples: &[f32]) {
        use super::spectrum;
        let Some((buf, shown)) = &mut self.spectrum else {
            return;
        };
        buf.extend(samples.iter().copied());
        let n = buf.len().saturating_sub(spectrum::N);
        buf.drain(..n);
        self.spectrum_tick += 1;
        if self.spectrum_tick < 8 {
            return;
        }
        self.spectrum_tick = 0;
        let now = spectrum::bands(buf.make_contiguous(), self.audio.rate);
        for (s, n) in shown.iter_mut().zip(now) {
            *s = n.max(*s - 0.04);
        }
        *self.shared.spectrum.lock().unwrap() = Some(Arc::new(*shown));
    }

    pub fn new(setup: Setup, shared: Arc<Shared>) -> Emu {
        let setup_states_dir = setup.states_dir.clone();
        let auto_warp = setup.auto_warp;
        let gw_realtime = setup.gw_realtime;
        let (run_ahead, rewind_seconds) = (setup.run_ahead, setup.rewind_seconds);
        let replay_seconds = setup.replay_seconds;
        let (ahead_auto, ahead_titles) = (setup.run_ahead_auto, setup.run_ahead_titles.clone());
        let phonebook = setup.phonebook.clone();
        let wic64 = setup.wic64.clone();
        let latency = latency_samples(super::sound::PREFERRED_RATE);
        let audio = Audio::open(latency);
        let rate = audio.rate;
        let target = latency_samples(rate);
        let mut emu = Emu {
            c64: {
                let mut c = C64::new(setup.machine_roms());
                c.set_sid_model(setup.sid);
                c.set_vic_model(setup.vic);
                c.set_sid_board(setup.board);
                c.set_sid_digiboost(setup.digiboost);
                c.set_extra_sids(&extra_sids(&setup, setup.sid)).ok();
                c.sid_stereo = setup.sid_stereo;
                for (i, d) in setup.ports.into_iter().enumerate() {
                    c.set_port_device(i, d);
                }
                Box::new(c)
            },
            setup,
            rc: RateControl::new(rate, target),
            speed: 1.0,
            wsola: Wsola::new(),
            mcp: None,
            binmon: None,
            inspect: None,
            debug_seq: 0,
            stretched: Vec::new(),
            audio,
            rate,
            shared,
            frame_no: 0,
            frame_start: 0,
            model: VicModel::Mos6569,
            frame_cycles: 312.0 * 63.0,
            clock_hz: badline_core::PAL_CPU_HZ,
            model_override: None,
            sid_override: None,
            tune_song: 0,
            tune: None,
            ident: None,
            ident_src: None,
            media_store: super::detect::Store::load(&super::detect::Store::path()),
            detect_probe: Default::default(),
            pad_port: (1, false),
            screen_check: 0,
            warp: false,
            user_warp: false,
            auto: AutoWarp::new(auto_warp),
            gw_realtime,
            probe: autowarp::Probe::default(),
            input_seen: false,
            autostart: None,
            seen_frame: 0,
            seq: 0,
            published_at: Duration::ZERO,
            last_sample: 0.0,
            keys: ([0; 8], false),
            joy: [0; 2],
            media: [None, None],
            live: [None, None],
            streaming: false,
            live_told: [0; 2],
            live_finish: None,
            gw_write: None,
            gw_write_told: false,
            live_mech: [None, None],
            disk_set: Vec::new(),
            set_watch: Default::default(),
            pen: None,
            cart_path: None,
            tape_path: None,
            led_mark: [(0, 0); 2],
            listings: [None, None],
            status_t: Instant::now(),
            t64: None,
            parked: None,
            program: None,
            states: Store::new(setup_states_dir),
            states_gen: 0,
            run_ahead: run_ahead.min(4),
            ahead_auto,
            auto_ahead: AutoAhead::default(),
            ahead_titles,
            end_cost: EndCost::default(),
            sched: None,
            rewind: Rewind::new(rewind_seconds, 50.0),
            rec: None,
            replay: crate::replay::Replay::new(replay_seconds, 50.0),
            replay_audio: Vec::new(),
            interlace: None,
            hitboxes: false,
            layer_fx: false,
            scope: None,
            scope_tick: 0,
            mixer: Default::default(),
            spectrum: None,
            spectrum_tick: 0,
            net: crate::modem_net::NetModem::new(phonebook),
            wic: crate::wic64_net::NetWic64::new(
                wic64.unwrap_or_else(crate::wic64_net::Settings::generate),
            ),
            portal: None,
            modem_sfx: std::collections::VecDeque::new(),
            rewinding: false,
            rewind_t: Instant::now(),
        };
        emu.power_cycle();
        emu.check_model();
        emu.rebase();
        emu
    }

    /// Machine model as it should be powered on (setup or a file's override).
    fn wanted_model(&self) -> VicModel {
        self.model_override.unwrap_or(self.setup.vic)
    }

    /// Follow a model change of the running machine (power cycle with another
    /// preset, state load, display setup, MCP): pacing frame length, speed clock and
    /// the display sync's target.
    fn check_model(&mut self) {
        let model = self.c64.bus.vic.model;
        if model == self.model {
            return;
        }
        self.model = model;
        let t = model.timing();
        self.frame_cycles = t.lines as f64 * t.cycles as f64;
        self.clock_hz = if model.is_ntsc() {
            badline_core::NTSC_CPU_HZ
        } else {
            badline_core::PAL_CPU_HZ
        };
        let now = self.shared.now();
        self.shared
            .sync
            .lock()
            .unwrap()
            .set_target(crate::timing::Target::of(model), now);
        self.frame_start = self.c64.cpu.cycles;
        self.rebase();
    }

    /// Run until `Cmd::Quit` or the sender is gone.
    pub fn run(mut self, rx: Receiver<Cmd>) {
        self.run_loop(&rx);
        self.leave_setup();
        // Host-folder writes still pending reach the disk, and so do tracks written
        // to a real disk (#70).
        self.apply_host_changes();
        for dev in 8..=9 {
            if self.live[(dev - 8) as usize].is_some() {
                self.release_live(dev, true);
                // Not into the resume state: the disk belongs to the real drive.
                self.c64.attach_disk(dev, None);
            }
        }
        if let Some(t) = self.live_finish.take() {
            let _ = t.join();
        }
        if self.setup.resume {
            if let Err(e) = self.save_state(true) {
                eprintln!("resume state: {e}");
            }
        } else {
            // A stale resume state must not come back when the option is switched on.
            self.states.remove_resume();
        }
    }

    /// Continue from the resume state (start without a file). Returns whether it did.
    fn resume(&mut self) -> bool {
        if !self.setup.resume || !self.states.has_resume() {
            return false;
        }
        match self.load_state(&Which::Resume) {
            Ok(program) => {
                self.shared
                    .notice(format!("resumed {program} – power cycle for a fresh start"));
                true
            }
            Err(e) => {
                self.shared.notice(format!("resume failed: {e}"));
                false
            }
        }
    }

    /// Program name for the state metadata: the program started last, else the
    /// cartridge, the disk in drive 8 or the tape.
    fn program_name(&self) -> String {
        self.program_label().unwrap_or_else(|| "BASIC".into())
    }

    /// The running program's name, if anything was started or inserted (window title).
    fn program_label(&self) -> Option<String> {
        let stem = |p: &Option<PathBuf>| {
            p.as_ref()
                .and_then(|p| p.file_stem())
                .map(|s| s.to_string_lossy().into_owned())
        };
        self.program
            .clone()
            .or_else(|| self.c64.bus.cart.as_ref().map(|c| c.name.clone()))
            .filter(|n| !n.trim().is_empty())
            .or_else(|| stem(&self.media[0]))
            .or_else(|| stem(&self.tape_path))
    }

    /// Save the machine with preview and metadata: a new list entry, or the resume
    /// state. Saving never changes the running machine.
    fn save_state(&mut self, resume: bool) -> Result<String, String> {
        let data = self.c64.save_state();
        let t = self.c64.bus.vic.timing();
        let crop = crate::screenshot::Crop::for_timing("visible", t)?;
        let preview = crate::screenshot::png_of(&self.c64.bus.vic.last_frame[..], t, crop, 1)?;
        let meta = Meta {
            program: self.program_name(),
            saved_ms: states::now_ms(),
            cycles: self.c64.cpu.cycles,
            machine: self.c64.bus.vic.model.preset().into(),
            note: String::new(),
            media: MediaPaths {
                drive8: abs(&self.media[0]),
                drive9: abs(&self.media[1]),
                cart: abs(&self.cart_path),
                tape: abs(&self.tape_path),
            },
            badline: env!("CARGO_PKG_VERSION").into(),
        };
        if resume {
            self.states.save_resume(&data, &preview, &meta)?;
            return Ok(meta.program);
        }
        self.states.save(&data, &preview, &meta)?;
        self.states_gen += 1;
        Ok(meta.program)
    }

    /// Replace the machine with a saved state; returns its program name. The state
    /// brings its own disks, cartridge and tape; their files are only remembered
    /// for the write-back prompt, never written here.
    fn load_state(&mut self, which: &Which) -> Result<String, String> {
        let (_, data, meta) = self.states.load(which)?;
        let m = C64::from_state(&data).map_err(|e| e.to_string())?;
        // The old machine's host-folder writes go out before it is replaced.
        self.apply_host_changes();
        *self.c64 = m;
        self.auto_ahead.cancel();
        self.rewind.clear();
        self.autostart = None;
        self.shared.message.lock().unwrap().take();
        for (i, dev) in [8u8, 9].into_iter().enumerate() {
            self.setup.modes[i] = if self.c64.drive(dev).is_some() {
                DriveMode::True1541
            } else if self.c64.vdrive(dev).is_some() {
                DriveMode::Virtual
            } else {
                DriveMode::Off
            };
        }
        let m = &meta.media;
        self.media = [m.drive8.clone(), m.drive9.clone()];
        self.cart_path = m.cart.clone().filter(|_| self.c64.bus.cart.is_some());
        self.tape_path = m.tape.clone().filter(|_| self.c64.bus.tape.inserted());
        self.t64 = None;
        self.program = Some(meta.program.clone()).filter(|p| !p.is_empty());
        // The SID chips fitted are the user's hardware setup, like the board.
        self.apply_extra_sids().ok();
        self.c64
            .set_audio_rate(if self.warp { 0 } else { self.audio.rate });
        self.rate = self.audio.rate;
        self.c64.bus.input.joy1 = self.joy[0];
        self.c64.bus.input.joy2 = self.joy[1];
        self.c64.bus.input.matrix = self.keys.0;
        self.c64.bus.input.restore = self.keys.1;
        self.seen_frame = self.c64.bus.vic.frame;
        self.frame_start = self.c64.cpu.cycles;
        self.led_mark = [(0, 0); 2];
        self.listings = [None, None];
        for dev in [8u8, 9] {
            self.list(dev);
        }
        self.update_warp();
        self.rebase();
        Ok(meta.program)
    }

    /// Fit the configured extra SID chips to the machine (keeps chips already there).
    fn apply_extra_sids(&mut self) -> Result<(), String> {
        let first = self.c64.bus.sid.model();
        self.c64.sid_stereo = self.setup.sid_stereo;
        self.c64.set_extra_sids(&extra_sids(&self.setup, first))
    }

    /// Frames per second of the machine's video standard.
    fn fps(&self) -> f64 {
        self.clock_hz / self.frame_cycles
    }

    /// Show the next older rewind copy and continue from it (#49).
    fn rewind_step(&mut self) {
        let Some(m) = self.rewind.back() else {
            return;
        };
        // Host-folder writes of the machine being replaced go out first.
        self.apply_host_changes();
        *self.c64 = *m;
        self.auto_ahead.cancel();
        // Host-folder writes still pending in the copy went out from the live machine
        // already (it carried them on): don't write them twice.
        for dev in 8..=9u8 {
            self.c64.take_host_changes(dev);
        }
        self.c64
            .set_audio_rate(if self.warp { 0 } else { self.audio.rate });
        self.c64.take_audio();
        self.rate = self.audio.rate;
        self.c64.bus.input.joy1 = self.joy[0];
        self.c64.bus.input.joy2 = self.joy[1];
        self.c64.bus.input.matrix = self.keys.0;
        self.c64.bus.input.restore = self.keys.1;
        self.seen_frame = self.c64.bus.vic.frame;
        self.frame_start = self.c64.cpu.cycles;
        self.publish();
    }

    fn run_loop(&mut self, rx: &Receiver<Cmd>) {
        // BADLINE_GUI_STATS=1: speed, audio fill, rate and device underruns (they also
        // count while warp/autostart mutes the SID) twice a second on stderr.
        let stats = std::env::var_os("BADLINE_GUI_STATS").is_some();
        let mut stat_t = Instant::now();
        let mut stat_cycles = self.c64.cpu.cycles;
        let mut work = Duration::ZERO;
        loop {
            // Paused (or held by the remote monitor): sleep until a command arrives
            // (no busy loop, no catch-up after).
            while self.shared.paused.load(Ordering::Relaxed)
                || self.binmon.as_ref().is_some_and(|b| b.0.stopped())
            {
                match rx.recv() {
                    Ok(Cmd::Quit) | Err(_) => return,
                    Ok(cmd) => self.handle(cmd),
                }
            }
            loop {
                match rx.try_recv() {
                    Ok(Cmd::Quit) => return,
                    Ok(cmd) => self.handle(cmd),
                    Err(std::sync::mpsc::TryRecvError::Empty) => break,
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => return,
                }
            }
            self.check_model();
            if self.rewinding {
                if self.rewind_t.elapsed() >= REWIND_STEP {
                    self.rewind_t = Instant::now();
                    self.rewind_step();
                }
                match rx.recv_timeout(Duration::from_millis(2)) {
                    Ok(Cmd::Quit) | Err(RecvTimeoutError::Disconnected) => return,
                    Ok(cmd) => self.handle(cmd),
                    Err(RecvTimeoutError::Timeout) => {}
                }
                continue;
            }
            if !self.warp {
                let frac = (self.c64.cpu.cycles.saturating_sub(self.frame_start) as f64
                    / self.frame_cycles)
                    .min(1.0);
                let (due, speed) = {
                    let s = self.shared.sync.lock().unwrap();
                    // Finish the frame early by what its end costs (run-ahead copy,
                    // rewind and lag-probe copies), so the picture is ready by the
                    // deadline even with a slowly clocked CPU.
                    (
                        s.due_at(self.frame_no, frac) - self.end_cost.get(),
                        s.speed(),
                    )
                };
                self.sched = Some((due + self.end_cost.get(), speed));
                if speed != self.speed {
                    self.speed = speed;
                    self.apply_speed();
                }
                let now = self.shared.now();
                if now < due {
                    // Sleep until due, but wake for input at once.
                    let wait = Duration::from_secs_f64((due - now).min(0.002));
                    match rx.recv_timeout(wait) {
                        Ok(Cmd::Quit) | Err(RecvTimeoutError::Disconnected) => return,
                        Ok(cmd) => self.handle(cmd),
                        Err(RecvTimeoutError::Timeout) => {}
                    }
                    continue;
                }
                if now - due > MAX_LAG {
                    self.rebase();
                }
            }
            if self.warp {
                self.sched = None;
            }
            let t0 = Instant::now();
            self.run_chunk(if self.warp { u64::MAX } else { CHUNK });
            self.step_autostart();
            self.step_detect();
            work += t0.elapsed();
            if self.status_t.elapsed() >= STATUS_INTERVAL {
                self.publish_status();
            }
            let dt = stat_t.elapsed();
            if dt >= Duration::from_millis(500) {
                // Rewind, a state load or a power cycle puts the cycle counter back:
                // the speed is how fast emulated time moves, either way (it once
                // wrapped to 429496729 % while rewinding).
                let cycles = self.c64.cpu.cycles.abs_diff(stat_cycles);
                let permille = cycles as f64 / self.clock_hz / dt.as_secs_f64() * 1000.0;
                let permille = if self.c64.cpu.cycles < stat_cycles && !self.rewinding {
                    // A jump (load, power cycle): no meaningful rate this time.
                    self.shared.speed.load(Ordering::Relaxed) as f64
                } else {
                    permille.min(u32::MAX as f64)
                };
                self.shared.speed.store(permille as u32, Ordering::Relaxed);
                let busy = work.as_secs_f64() / dt.as_secs_f64() * 1000.0;
                self.shared.busy.store(busy as u32, Ordering::Relaxed);
                work = Duration::ZERO;
                if stats {
                    eprintln!(
                        "speed {:.1} % fill {} rate {} underruns {}",
                        permille / 10.0,
                        self.audio.fill(),
                        self.rate,
                        self.audio.underruns()
                    );
                }
                self.apply_host_changes();
                (stat_t, stat_cycles) = (Instant::now(), self.c64.cpu.cycles);
            }
        }
    }

    /// Run up to `max` cycles, stopping early at the end of a frame.
    fn run_chunk(&mut self, max: u64) {
        self.pump_live();
        if self.c64.lightpen() != self.pen {
            self.c64.set_lightpen(self.pen);
        }
        let frame = self.c64.bus.vic.frame;
        let mut n = 0;
        if let Some((s, out)) = &mut self.binmon {
            // Under the remote monitor's debugger, in slices (breakpoints stop it).
            while n < max && self.c64.bus.vic.frame == frame && !s.stopped() {
                let before = self.c64.cpu.cycles;
                s.run(&mut self.c64, BINMON_SLICE.min(max - n));
                n += self.c64.cpu.cycles - before;
            }
            let o = s.take_output();
            if !o.is_empty() {
                let _ = out.send(o);
            }
        } else if let Some(ins) = &mut self.inspect {
            // Under the inspector's debugger: breakpoints pause the machine.
            for &(a, v) in &ins.freeze {
                self.c64.bus.ram[a as usize] = v;
            }
            let mut stop = None;
            while n < max && self.c64.bus.vic.frame == frame {
                let before = self.c64.cpu.cycles;
                let st = ins.dbg.run(&mut self.c64, BINMON_SLICE.min(max - n));
                n += self.c64.cpu.cycles - before;
                if !matches!(st, Stop::Limit | Stop::Trap(_)) {
                    stop = Some(st.describe());
                    break;
                }
            }
            let frame_done = self.c64.bus.vic.frame != frame;
            if ins.frame_step && frame_done && stop.is_none() {
                ins.frame_step = false;
                stop = Some("frame done".into());
            }
            if let Some(why) = stop {
                ins.frame_step = false;
                ins.stop = Some(why.clone());
                self.shared.paused.store(true, Ordering::Relaxed);
                if why != "step done" && why != "frame done" {
                    self.shared.notice(why);
                }
                self.publish_debug();
            }
        } else if self.sampling(frame) {
            self.detect_probe.run(&mut self.c64, max);
        } else {
            while n < max && self.c64.bus.vic.frame == frame {
                self.c64.tick();
                n += 1;
            }
        }
        self.c64.sync_drives();
        // (Not while the display setup's test machine runs: the call stays up.)
        if self.c64.modem().is_some()
            || (self.parked.is_none() && self.net.link != crate::modem_net::Link::Idle)
        {
            for n in self.net.pump(&mut self.c64) {
                self.shared.notice(n);
            }
            if let Some(cue) = self.net.cue.take()
                && self.setup.modem_sound
                && !self.warp
            {
                self.modem_sfx
                    .extend(crate::modem_net::cue_sound(&cue, self.audio.rate));
            }
        }
        if self.c64.bus.wic64.is_some() || self.wic.busy() {
            for e in self.wic.pump(&mut self.c64) {
                if e == crate::wic64_net::Event::Settings {
                    self.setup.wic64 = Some(self.wic.settings.clone());
                }
            }
        }
        if let Some(rx) = &self.portal {
            match rx.try_recv() {
                Ok(Ok(prg)) => {
                    self.portal = None;
                    self.start_prg("WiC64 portal", prg);
                }
                Ok(Err(e)) => {
                    self.portal = None;
                    self.shared.notice(format!("WiC64 portal: {e}"));
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {}
                Err(_) => self.portal = None,
            }
        }
        if self.warp {
            self.modem_sfx.clear();
        }
        if !self.warp {
            if self.c64.bus.sid.mixer() != self.mixer {
                self.c64.set_mixer(self.mixer);
            }
            let (mut samples, mut side) = self.c64.take_audio_stereo();
            if self.scope.is_some() {
                self.feed_scope(&samples);
            }
            if self.spectrum.is_some() {
                self.feed_spectrum(&samples);
            }
            if !self.modem_sfx.is_empty() {
                for s in &mut samples {
                    *s += self.modem_sfx.pop_front().unwrap_or(0.0);
                }
            }
            if let Some(r) = &mut self.rec {
                r.audio.extend_from_slice(&samples);
            }
            if self.replay.enabled() {
                self.replay_audio.extend_from_slice(&samples);
            }
            if let Some(&s) = samples.last() {
                self.last_sample = s;
            }
            if self.setup.volume != 1.0 {
                for s in samples.iter_mut().chain(&mut side) {
                    *s *= self.setup.volume;
                }
                self.last_sample *= self.setup.volume;
            }
            // Panorama: stereo frames (the pitch-keeping stretch is mono only).
            if side.len() == samples.len() && !self.setup.keep_pitch {
                self.audio.push_stereo(&samples, &side);
            } else if self.setup.keep_pitch {
                self.stretched.clear();
                self.wsola.process(&samples, &mut self.stretched);
                self.audio.push(&self.stretched);
            } else {
                self.audio.push(&samples);
            }
            if self.audio.has_device() {
                let mut fill = self.audio.fill();
                let target = self.rc.target as usize;
                if fill > 3 * target {
                    self.audio.trim(target);
                    self.rc.reset();
                    self.wsola.reset();
                    fill = target;
                }
                let r = self.rc.update(fill);
                if r != self.rate {
                    self.rate = r;
                    self.c64.retune_audio_rate(r);
                }
            }
        }
        if self.c64.bus.vic.frame != self.seen_frame {
            self.seen_frame = self.c64.bus.vic.frame;
            let n = self.frame_no;
            self.frame_no += 1;
            self.frame_start = self.c64.cpu.cycles;
            let t_end = self.shared.now();
            self.auto_warp_frame();
            if !self.warp && self.parked.is_none() {
                self.rewind.frame(&self.c64);
            }
            self.record_frame();
            self.replay_frame();
            if !self.lag_measurable() {
                self.auto_ahead.cancel();
            } else if let Some(n) = self.auto_ahead.frame(&self.c64) {
                self.shared.notice(match n {
                    0 => "run-ahead auto: not needed (reacts at once)".to_string(),
                    n => format!("run-ahead auto: {}", frames_text(n)),
                });
            }
            // In warp the display can't show more than its refresh rate anyway.
            let since = self
                .shared
                .epoch
                .elapsed()
                .saturating_sub(self.published_at);
            if !self.warp || since >= WARP_FRAME_INTERVAL {
                self.publish();
            }
            // Report the frame done once it is published: the run-ahead copy (#35)
            // takes up to a few ms, and the pacing must see that time, or the
            // picture misses its VSync (lock lost, audio underruns).
            if !self.warp {
                let t = self.shared.now();
                self.shared.sync.lock().unwrap().completed(n, t);
                self.end_cost.add(t - t_end);
            }
        }
    }

    fn start_recording(&mut self, req: &RecordReq) -> Result<(), String> {
        let model = self.c64.bus.vic.model;
        let t = self.c64.bus.vic.timing();
        let name = if matches!(req.crop.as_str(), "full" | "window") {
            req.crop.as_str()
        } else {
            "visible"
        };
        let crop = crate::screenshot::Crop::for_timing(name, t)?;
        let palette = badline_core::c64::palette::for_machine(&req.palette, model.is_ntsc())
            .or_else(|| badline_core::c64::palette::for_machine("colodore", model.is_ntsc()))
            .ok_or("no palette")?;
        let path = recording_path(&req.dir, &self.program_name(), "");
        let spec = match req.window {
            Some(size) => crate::record::Spec::for_window(size, t),
            None => crate::record::Spec::for_timing(t, crop, palette),
        };
        let r = crate::record::Recorder::start(&path, spec)?;
        if req.window.is_some() {
            *self.shared.window_frame.lock().unwrap() = None;
            self.shared.window_capture.store(true, Ordering::Relaxed);
        }
        self.shared.notice(format!(
            "recording video: {} (stop: same key)",
            super::show_path(&path)
        ));
        self.rec = Some(Rec {
            r,
            crop,
            model,
            audio: Vec::new(),
            window: req.window.is_some(),
            marks: Vec::new(),
        });
        Ok(())
    }

    /// Close a recording in the background (encoding the queue and writing the
    /// index can take a moment); `why` explains an automatic stop.
    fn stop_recording(&mut self, rec: Rec, why: Option<&str>) {
        let shared = self.shared.clone();
        if rec.window {
            shared.window_capture.store(false, Ordering::Relaxed);
            *shared.window_frame.lock().unwrap() = None;
        }
        if !rec.marks.is_empty() {
            let text: String = rec
                .marks
                .iter()
                .map(|(s, l)| format!("{}:{:06.3} {l}\n", *s as u64 / 60, s % 60.0))
                .collect();
            let p = rec.r.path().with_extension("marks.txt");
            if let Err(e) = std::fs::write(&p, text) {
                shared.notice(format!("video marks: {}: {e}", super::show_path(&p)));
            }
        }
        let why = why.map(|w| format!(" ({w})")).unwrap_or_default();
        std::thread::spawn(move || {
            shared.notice(match rec.r.finish() {
                Ok(s) => format!(
                    "video saved{why}: {} – {}:{:02}, {:.1} MB{}",
                    super::show_path(&s.path),
                    s.seconds as u64 / 60,
                    s.seconds as u64 % 60,
                    s.bytes as f64 / 1e6,
                    if s.dropped > 0 {
                        format!(", {} frames dropped (computer too slow)", s.dropped)
                    } else {
                        String::new()
                    }
                ),
                Err(e) => format!("video failed: {e}"),
            });
        });
    }

    /// Hand the finished frame and its sound to the recording. Warp, the display
    /// setup and paused time are left out (the video jumps there).
    fn record_frame(&mut self) {
        let Some(rec) = &mut self.rec else {
            return;
        };
        if self.warp || self.parked.is_some() {
            rec.audio.clear();
            return;
        }
        if rec.window {
            let img = self.shared.window_frame.lock().unwrap().clone();
            let audio = std::mem::take(&mut rec.audio);
            if !rec.r.frame_window(img, audio) {
                let rec = self.rec.take().unwrap();
                self.stop_recording(rec, Some("the encoder stopped"));
            }
            return;
        }
        if self.c64.bus.vic.model != rec.model {
            let rec = self.rec.take().unwrap();
            self.stop_recording(rec, Some("the VIC model changed"));
            return;
        }
        let t = self.c64.bus.vic.timing();
        let px = crate::record::crop_pixels(&self.c64.bus.vic.last_frame[..], t.fb_width, rec.crop);
        let audio = std::mem::take(&mut rec.audio);
        if !rec.r.frame(px, audio) {
            let rec = self.rec.take().unwrap();
            self.stop_recording(rec, Some("the encoder stopped"));
        }
    }

    /// Keep the finished frame for the instant replay (#56); warp and the display
    /// setup are left out like in a recording.
    fn replay_frame(&mut self) {
        let audio = std::mem::take(&mut self.replay_audio);
        if !self.replay.enabled() || self.warp || self.parked.is_some() {
            return;
        }
        let vic = &self.c64.bus.vic;
        self.replay.push(vic.model, &vic.last_frame[..], audio);
    }

    /// Save the instant replay as a video (or a GIF) in the background.
    fn save_replay(&mut self, req: &RecordReq, gif: bool) -> Result<(), String> {
        if !self.replay.enabled() {
            return Err("instant replay is off (VIDEO tab)".into());
        }
        let frames = self.replay.snapshot();
        if frames.is_empty() {
            return Err("instant replay: nothing to save yet".into());
        }
        let mut path = recording_path(&req.dir, &self.program_name(), "-replay");
        if gif {
            path.set_extension("gif");
        }
        let crop = if matches!(req.crop.as_str(), "full" | "window") {
            req.crop.clone()
        } else {
            "visible".into()
        };
        let palette = req.palette.clone();
        let shared = self.shared.clone();
        self.shared.notice(format!(
            "saving the instant replay: {}",
            super::show_path(&path)
        ));
        std::thread::Builder::new()
            .name("replay".into())
            .spawn(move || {
                let res = if gif {
                    crate::replay::save_gif(&frames, &path, &crop, &palette)
                        .map(|s| (s.seconds, s.bytes))
                } else {
                    crate::replay::save(&frames, &path, &crop, &palette)
                        .map(|s| (s.seconds, s.bytes))
                };
                shared.notice(match res {
                    Ok((secs, bytes)) => format!(
                        "instant replay saved: {} – {}:{:02}, {:.1} MB",
                        super::show_path(&path),
                        secs as u64 / 60,
                        secs as u64 % 60,
                        bytes as f64 / 1e6
                    ),
                    Err(e) => format!("instant replay failed: {e}"),
                });
            })
            .map_err(|e| e.to_string())?;
        Ok(())
    }

    /// Feed auto-warp one finished frame: serial bus or tape activity, picture
    /// change in the display window, BASIC prompt, user input.
    fn auto_warp_frame(&mut self) {
        let input = std::mem::take(&mut self.input_seen);
        if !self.auto.enabled || self.parked.is_some() {
            return;
        }
        let was = self.auto.on();
        let sample = self.probe.sample(&self.c64, input);
        let on = self.auto.frame(sample);
        if on != was {
            self.update_warp();
        }
    }

    /// Run-ahead frames in use: measured for the program (#148) or fixed.
    fn ahead_frames(&self) -> u32 {
        if self.ahead_auto {
            self.auto_ahead.level()
        } else {
            self.run_ahead
        }
    }

    /// The input is about to change: measure the program's reaction (automatic
    /// run-ahead), unless the machine isn't the one being played right now.
    fn probe_lag(&mut self, set_input: impl FnOnce(&mut C64)) {
        if self.lag_measurable() {
            self.auto_ahead.input_changed(&self.c64, set_input);
        }
    }

    /// The machine is the one being played at normal speed.
    fn lag_measurable(&self) -> bool {
        self.ahead_auto
            && !self.warp
            && !self.rewinding
            && self.autostart.is_none()
            && self.parked.is_none()
    }

    /// Automatic run-ahead is kept per program: start over when another one runs.
    fn track_title(&mut self) {
        let title = self.program_label();
        if self.auto_ahead.title() != title.as_deref() {
            let known = title
                .as_ref()
                .and_then(|t| self.ahead_titles.get(t).copied());
            self.auto_ahead.set_title(title, known);
        }
        if let Some((t, n)) = self.auto_ahead.learned() {
            self.ahead_titles.insert(t, n);
        }
    }

    /// Layer map on while hitboxes or layer effects need it (switching it on again
    /// would reset the map).
    fn want_layers(&mut self) {
        let want = self.hitboxes || self.layer_fx;
        if self.c64.bus.vic.last_layers().is_some() != want {
            self.c64.bus.vic.set_layers(want);
        }
    }

    fn publish(&mut self) {
        self.seq += 1;
        self.published_at = self.shared.epoch.elapsed();
        let want_layers = self.hitboxes || self.layer_fx;
        if want_layers && self.c64.bus.vic.last_layers().is_none() {
            // A new machine (state load, rewind copy from before): ask again.
            self.c64.bus.vic.set_layers(true);
        }
        self.publish_debug();
        let (hitboxes, layer_fx) = (self.hitboxes, self.layer_fx);
        let (seq, n, at) = (self.seq, self.frame_no - 1, self.shared.epoch.elapsed());
        let make = |vic: &badline_core::c64::vic::Vic, model| {
            let t = vic.timing();
            let layers = vic
                .last_layers()
                .map(|l| super::geometry::frame_pixels(l, t));
            Frame {
                seq,
                n,
                at,
                model,
                pixels: super::geometry::frame_pixels(&vic.last_frame[..], t),
                boxes: match (&layers, hitboxes) {
                    (Some(l), true) => super::hitbox::boxes(l, t.fb_width),
                    _ => Vec::new(),
                },
                layers: layers.filter(|_| layer_fx),
            }
        };
        let mut frame = if self.ahead_frames() > 0
            && self.inspect.is_none()
            && !self.warp
            && !self.rewinding
            && self.parked.is_none()
            && self.autostart.is_none()
        {
            let ahead = self.c64.run_ahead(self.ahead_frames());
            make(&ahead.bus.vic, self.c64.bus.vic.model)
        } else {
            make(&self.c64.bus.vic, self.c64.bus.vic.model)
        };
        if let Some(il) = &mut self.interlace {
            il.apply(&mut frame.pixels);
        }
        let frame = Arc::new(frame);
        let mut q = self.shared.frames.lock().unwrap();
        q.push_back(frame);
        while q.len() > KEEP_FRAMES {
            q.pop_front();
        }
        drop(q);
        self.shared.frame_ready.notify_all();
    }

    /// The tune playing: its song starts counting once the autostart is done.
    fn tune_status(&mut self) -> Option<TuneStatus> {
        let now = self.c64.cpu.cycles;
        let starting = self.autostart.is_some();
        let hz = self.c64.clock_hz() as u64;
        let (t, start) = self.tune.as_mut()?;
        if start.is_none() && !starting {
            *start = Some(now);
        }
        let mut t = t.clone();
        t.elapsed_ms = start.map(|s| now.saturating_sub(s) * 1000 / hz.max(1));
        Some(t)
    }

    fn publish_status(&mut self) {
        self.status_t = Instant::now();
        if self.parked.is_some() {
            // Media, drives and cartridge belong to the parked machine: keep their
            // last status, only the audio numbers move on.
            let mut st = self.shared.status.lock().unwrap();
            st.setup = true;
            st.rate = self.rate;
            st.fill = self.audio.fill();
            st.underruns = self.audio.underruns();
            return;
        }
        self.track_title();
        self.watch_disk_set();
        let gw_write = self.gw_write_status();
        let mut s = Status {
            gw_write,
            at_prompt: (0xE5CD..=0xE5D6).contains(&self.c64.cpu.pc) && self.c64.bus.ram[0xC6] == 0,
            model: self.c64.bus.vic.model,
            dos_rom: self.setup.dos.is_some(),
            has_audio: self.audio.has_device(),
            audio_rate: self.audio.rate,
            rate: self.rate,
            fill: self.audio.fill(),
            keep_pitch: self.setup.keep_pitch,
            target: self.rc.target as usize,
            underruns: self.audio.underruns(),
            autostart: self.autostart.is_some(),
            joy: self.joy,
            cart: self
                .c64
                .bus
                .cart
                .as_ref()
                .map(|c| (c.name.clone(), c.kind.name().to_string())),
            cart_modified: self.c64.bus.cart.as_ref().is_some_and(|c| c.dirty()),
            cart_freeze: self.c64.bus.cart.as_ref().is_some_and(|c| c.can_freeze()),
            cart_path: self.cart_path.clone(),
            t64: self.t64.clone(),
            tape: self.c64.bus.tape.inserted().then(|| {
                let t = &self.c64.bus.tape;
                TapeStatus {
                    path: self.tape_path.clone(),
                    button: t.button(),
                    motor: t.motor_running(),
                    seconds: t.seconds(),
                    length: t.length_seconds(),
                    counter: t.counter(),
                    modified: t.unsaved(),
                }
            }),
            states_gen: self.states_gen,
            program: self.program_label(),
            run_ahead: self.ahead_frames(),
            run_ahead_learned: self.auto_ahead.learned(),
            recording: self.rec.as_ref().map(|r| r.r.seconds()),
            medium: self.ident.as_ref().map(|i| MediumInfo {
                name: i.medium.name.clone(),
                fingerprint: i.medium.fingerprint.clone(),
                lines: i.mem.lines(),
                pots: (i.mem.pots == Some(true))
                    .then(|| i.mem.pots_port.map(|p| p as usize - 1))
                    .flatten(),
                light_pen: i.mem.light_pen == Some(true),
            }),
            pad_port: self
                .ident
                .as_ref()
                .filter(|_| self.setup.detect.on && self.setup.detect.joystick)
                .and_then(|i| i.port),
            proposal: self.ident.as_ref().and_then(|i| i.pending.map(|p| p.0)),
            tune: self.tune_status(),
            sid: SidView::of(&self.c64.bus.sid),
            wic64: self.c64.bus.wic64.as_ref().map(|w| Wic64Status {
                settings: self.wic.settings.clone(),
                active: w.active() || self.wic.busy(),
                host: self.wic.host.clone(),
            }),
            modem: self.c64.modem().map(|m| ModemStatus {
                iface: m.iface.name(),
                baud: m.baud,
                link: self.net.link.clone(),
                bytes: self.net.bytes,
            }),
            ..Status::default()
        };
        for i in 0..2 {
            let dev = 8 + i as u8;
            let d = &mut s.drives[i];
            d.mode = self.setup.modes[i];
            d.media = self.media[i].clone();
            d.listing = self.listings[i].clone();
            if let Some(drv) = self.c64.drive(dev) {
                let (led, cyc) = (drv.bus.led_cycles, drv.cpu.cycles);
                let (led0, cyc0) = self.led_mark[i];
                if cyc > cyc0 && led >= led0 {
                    d.led = ((led - led0) as f64 / (cyc - cyc0) as f64).min(1.0) as f32;
                } else {
                    d.led = drv.led() as u8 as f32;
                }
                self.led_mark[i] = (led, cyc);
                d.has_disk = drv.bus.mech.disk.is_some();
                d.half_track = drv.bus.mech.half_track;
                d.motor = drv.motor();
                d.rpm = drv.bus.mech.rpm();
                d.modified = drv.bus.mech.modified();
                d.write_protect = drv.bus.mech.disk.as_ref().is_some_and(|d| d.write_protect);
                if let Some(l) = &self.live[i] {
                    // Writes go to the real disk by themselves.
                    d.live = Some(l.status());
                    d.modified = false;
                }
            } else if let Some(v) = self.c64.vdrive(dev) {
                d.vdrive = Some((v.dos.storage.describe(), v.dos.status_text()));
                d.traps = v.traps;
                match &v.dos.storage {
                    Storage::Empty => {}
                    Storage::Image {
                        dirty,
                        write_protect,
                        ..
                    } => {
                        d.has_disk = true;
                        d.modified = *dirty;
                        d.write_protect = *write_protect;
                    }
                    Storage::Host(_) => d.has_disk = true,
                }
            }
        }
        if self.disk_set.len() > 1 {
            s.drives[0].set = Some((self.set_pos(), self.disk_set.len()));
        }
        *self.shared.status.lock().unwrap() = s;
    }

    /// Publish the machine state for the inspector panel (when it is open).
    fn publish_debug(&mut self) {
        let Some(ins) = &self.inspect else {
            return;
        };
        self.debug_seq += 1;
        let c = &self.c64;
        let mem: Box<[u8]> = (0..=0xFFFFu16).map(|a| c.bus.peek(a)).collect();
        let mut vic = [0u8; 0x2F];
        for (i, v) in vic.iter_mut().enumerate() {
            *v = c.bus.io_peek(0xD000 + i as u16);
        }
        let len = ins.dbg.history().len();
        let snap = super::inspector::Snap {
            seq: self.debug_seq,
            cpu: c.cpu,
            line: c.bus.vic.line,
            cycle: c.bus.vic.cycle,
            mem,
            ram: c.bus.ram[..].into(),
            color: (0..0x400u16)
                .map(|i| c.bus.io_peek(0xD800 + i) & 0x0F)
                .collect(),
            chargen: c.bus.roms.chargen[..].into(),
            vic,
            bank: c.bus.vic_bank(),
            history: ins
                .dbg
                .history()
                .skip(len.saturating_sub(64))
                .copied()
                .collect(),
            breaks: ins
                .dbg
                .breaks()
                .iter()
                .map(|b| super::inspector::BreakInfo {
                    id: b.id,
                    kind: b.kind,
                    from: b.from,
                    to: b.to,
                    enabled: b.enabled,
                    text: b.describe(),
                })
                .collect(),
            stopped: ins.stop.clone(),
            remote: self.binmon.is_some(),
            frozen: ins.freeze.clone(),
        };
        *self.shared.debug.lock().unwrap() = Some(Arc::new(snap));
    }

    /// Inspector panel requests (#80/#81).
    fn debug_cmd(&mut self, c: super::inspector::DebugCmd) {
        use super::inspector::DebugCmd as D;
        let remote = self.binmon.is_some();
        let Some(ins) = &mut self.inspect else {
            return;
        };
        let paused = self.shared.paused.load(Ordering::Relaxed);
        // Let the machine run (a step that ends by itself, or on).
        let mut go = false;
        match c {
            D::Continue | D::Pause | D::StepInto | D::StepOver | D::StepOut | D::Frame
                if remote => {}
            D::Continue => go = true,
            D::Pause => self.shared.paused.store(true, Ordering::Relaxed),
            D::StepInto => {
                self.shared.paused.store(true, Ordering::Relaxed);
                let st = ins.dbg.step_into(&mut self.c64, 1);
                ins.stop = (st != Stop::Step).then(|| st.describe());
            }
            D::StepOver => {
                ins.dbg.begin_advance(1, true);
                go = true;
            }
            D::StepOut => {
                ins.dbg.begin_step_out(&self.c64);
                go = true;
            }
            D::Frame => {
                ins.frame_step = true;
                go = true;
            }
            D::AddBreak(text) => match super::inspector::parse_break(&text)
                .and_then(|(k, from, to, cond)| ins.dbg.add(k, from, to, cond.as_deref()))
            {
                Ok(_) => {}
                Err(e) => self.shared.notice(format!("breakpoint: {e}")),
            },
            D::Toggle(id) => {
                if let Some(b) = ins.dbg.get_mut(id) {
                    b.enabled = !b.enabled;
                }
            }
            D::Remove(id) => {
                ins.dbg.remove(id);
            }
            D::Poke { addr, value, ram } => {
                if ram {
                    self.c64.bus.ram[addr as usize] = value;
                } else {
                    use badline_core::machine::Machine;
                    self.c64.poke(addr, value);
                }
            }
            D::Freeze(addr, value) => {
                ins.freeze.retain(|f| f.0 != addr);
                if let Some(v) = value {
                    ins.freeze.push((addr, v));
                    self.c64.bus.ram[addr as usize] = v;
                }
            }
        }
        if go {
            ins.stop = None;
            if paused {
                self.shared.paused.store(false, Ordering::Relaxed);
                self.rebase();
            }
        }
        self.publish_debug();
    }

    /// Remote monitor (#82) traffic.
    fn binmon_event(&mut self, ev: crate::binmon::Event) {
        use crate::binmon::{Action, Event, Session};
        match ev {
            Event::Connected(out) => {
                let ntsc = self.c64.bus.vic.timing().mains_hz == 60;
                let palette =
                    badline_core::c64::palette::for_machine("colodore", ntsc).expect("built in");
                let mut s = Session::new(palette);
                s.warp = self.user_warp;
                self.binmon = Some((s, out));
                self.shared
                    .notice("Remote monitor: debugger connected".into());
            }
            Event::Disconnected => {
                if self.binmon.take().is_some_and(|b| b.0.stopped()) {
                    self.rebase();
                }
                self.shared.notice("Remote monitor: debugger left".into());
            }
            Event::Request(req) => {
                let Some((s, out)) = &mut self.binmon else {
                    return;
                };
                let was = s.stopped();
                let action = s.command(&mut self.c64, &req);
                let now = s.stopped();
                let _ = out.send(s.take_output());
                if !was && now {
                    self.shared.notice(format!(
                        "Remote monitor: stopped at ${:04X}",
                        self.c64.cpu.pc
                    ));
                    self.publish();
                }
                match action {
                    Action::None => {}
                    Action::Autostart { path, .. } => self.handle(Cmd::Open(path)),
                    Action::PowerCycle => self.handle(Cmd::HardReset),
                    Action::Quit => super::quit_signal::request(),
                    Action::Joy { port, value } => {
                        self.joy[port] = value;
                        self.c64.bus.input.joy1 = self.joy[0];
                        self.c64.bus.input.joy2 = self.joy[1];
                    }
                    Action::Warp(on) => self.handle(Cmd::Warp(on)),
                    Action::Replace(m) => {
                        self.auto_ahead.cancel();
                        self.c64 = m;
                        self.c64.set_audio_rate(self.audio.rate);
                        self.c64.retune_audio_rate(self.rate);
                        self.rebase();
                        self.publish();
                    }
                }
                if was && !now {
                    self.rebase();
                }
            }
        }
    }

    /// Answer an MCP request on the running machine: lend it to the MCP state,
    /// take it back (a tool may have replaced it), re-apply the GUI's audio setup
    /// and restart the pacing (the call took real time).
    /// A SwiftLink on the cartridge's I/O page is silent (the cartridge wins, like
    /// on a real C64 with one expansion port): say so.
    fn note_io_conflict(&self) {
        if let Some(page) = self.c64.io_conflict() {
            let cart = self
                .c64
                .bus
                .cart
                .as_ref()
                .map_or("the cartridge", |c| c.kind.name());
            self.shared.notice(format!(
                "SwiftLink ${page:04X} silent: {cart} uses that I/O page (MACHINE → Modem: \
                 off or SwiftLink ${:04X})",
                page ^ 0x0100
            ));
        }
    }

    /// The embedded MCP state (made on first use).
    fn ensure_mcp(&mut self) {
        if self.mcp.is_none() {
            let shared = Arc::clone(&self.shared);
            let roms = self.setup.roms_dir.clone();
            let telemetry: crate::mcp::TelemetryFn = Box::new(move || {
                let st = shared.status.lock().unwrap().clone();
                let mut j = shared.sync.lock().unwrap().telemetry(st.fill).to_json();
                j["keep_pitch"] = st.keep_pitch.into();
                j["paused"] = shared.paused.load(Ordering::Relaxed).into();
                j["warp"] = shared.warp.load(Ordering::Relaxed).into();
                j
            });
            let shared = Arc::clone(&self.shared);
            let gui: crate::mcp::GuiFn = Box::new(move |args| {
                let (tx, rx) = std::sync::mpsc::channel();
                shared.gui_requests.lock().unwrap().push((args, tx));
                rx.recv_timeout(Duration::from_secs(5))
                    .map_err(|_| "gui: the window did not answer".to_string())?
            });
            let mut state = crate::mcp::State::embedded(roms, telemetry);
            state.set_gui(gui);
            self.mcp = Some((state, Box::new(C64::new(self.setup.roms.clone()))));
        }
    }

    fn mcp_call(&mut self, body: &str) -> crate::mcp::HttpResponse {
        // MCP tools may change or replace the machine.
        self.auto_ahead.cancel();
        self.ensure_mcp();
        // A call that puts another disk in, takes one out or replaces the machine
        // ends the real disk's link first (writes go back, mechanics restored) – like
        // the drive page does.
        let changed = mcp_drops_real_disk(body);
        for &dev in &changed {
            self.release_live(dev, false);
        }
        let (mut state, spare) = self.mcp.take().expect("made");
        state.realtime_guard = self.live.iter().flatten().any(|l| l.streaming()).then(|| {
            "a real disk is in in real time: the real drive only follows the emulation \
                 while the window runs it, so calls that run the machine inside the call \
                 (run, type_text without realtime, autoload, screenshot frames, audio …) \
                 are refused. Use type_text realtime=true, wait, then screen_text or \
                 screenshot."
                .to_string()
        });
        let real = std::mem::replace(&mut self.c64, spare);
        state.lend(real);
        let resp = state.handle_http(body);
        let back = state.give_back().expect("the GUI's machine stays a C64");
        let spare = std::mem::replace(&mut self.c64, back);
        let real = state.take_real_disk_requests();
        self.mcp = Some((state, spare));
        // The drive page shows the new disk's name and contents.
        for dev in changed {
            let i = (dev - 8) as usize;
            self.media[i] = mcp_disk_path(body);
            self.list(dev);
        }
        for dev in real {
            if let Err(e) = self.insert_live(dev, crate::gw::live::Pitch::Detect, self.gw_realtime)
            {
                self.shared.notice(format!("drive {dev}: {e}"));
            }
        }
        self.c64.set_audio_rate(self.audio.rate);
        self.c64.retune_audio_rate(self.rate);
        self.rebase();
        resp
    }

    /// The SID rate follows the speed (pitch shifts with it) – or, keeping the
    /// pitch, the SID runs at its nominal rate and WSOLA stretches the stream.
    fn apply_speed(&mut self) {
        if self.setup.keep_pitch {
            self.rc.set_speed(1.0);
            self.wsola.set_speed(self.speed);
        } else {
            self.rc.set_speed(self.speed);
        }
    }

    /// Restart the pacing schedule from now, with a refilled audio buffer.
    fn rebase(&mut self) {
        let now = self.shared.now();
        self.shared.sync.lock().unwrap().rebase(now, self.frame_no);
        self.rc.reset();
        self.wsola.reset();
        self.audio
            .refill(latency_samples(self.audio.rate), self.last_sample);
    }

    fn handle(&mut self, cmd: Cmd) {
        // Anything that works on the user's machine ends the display setup first.
        if self.parked.is_some()
            && !matches!(
                cmd,
                Cmd::Keys(..)
                    | Cmd::Joy(_)
                    | Cmd::PotButtons(..)
                    | Cmd::LightPen(_)
                    | Cmd::Pause(_)
                    | Cmd::SetDos(_)
                    | Cmd::Volume(_)
                    | Cmd::KeepPitch(_)
                    | Cmd::RunAhead(_)
                    | Cmd::RewindBuffer(_)
                    | Cmd::ReplayBuffer(_)
                    | Cmd::Interlace(_)
                    | Cmd::Hitboxes(_)
                    | Cmd::LayerFx(_)
                    | Cmd::Scope(_)
                    | Cmd::Mixer(_)
                    | Cmd::Spectrum(_)
                    | Cmd::DegaussSound
                    | Cmd::SaveReplay(..)
                    | Cmd::Setup(_)
                    | Cmd::Quit
            )
        {
            self.leave_setup();
        }
        // Starting something new or resetting ends a pause.
        if matches!(
            cmd,
            Cmd::Open(_)
                | Cmd::OpenT64(..)
                | Cmd::Terminal(_)
                | Cmd::LoadState(_)
                | Cmd::Reset
                | Cmd::HardReset
        ) && self.shared.paused.load(Ordering::Relaxed)
        {
            self.rebase();
            self.shared.paused.store(false, Ordering::Relaxed);
        }
        let result = match cmd {
            Cmd::Keys(matrix, restore) => {
                let pressed =
                    (0..8).any(|c| matrix[c] & !self.keys.0[c] != 0) || (restore && !self.keys.1);
                if pressed {
                    self.input_seen = true;
                }
                if (matrix, restore) != self.keys
                    && self.autostart.is_none()
                    && self.c64.typer.is_none()
                {
                    self.probe_lag(|c| {
                        c.bus.input.matrix = matrix;
                        c.bus.input.restore = restore;
                    });
                }
                self.keys = (matrix, restore);
                // An autostart types into the keyboard buffer and a paste owns the
                // matrix until it is done; held keys wait. The setup's test machine
                // gets no keys.
                if self.autostart.is_none() && self.c64.typer.is_none() && self.parked.is_none() {
                    self.c64.bus.input.matrix = matrix;
                    self.c64.bus.input.restore = restore;
                }
                Ok(())
            }
            Cmd::Pause(on) => {
                if !on && self.shared.paused.load(Ordering::Relaxed) {
                    // Wall clock and audio queue restart from here.
                    self.rebase();
                }
                self.shared.paused.store(on, Ordering::Relaxed);
                Ok(())
            }
            Cmd::SetSpeeder(s) => {
                self.setup.speeder = s;
                self.power_cycle();
                self.note_user_port();
                Ok(())
            }
            Cmd::SetDos(dos) => {
                for dev in [8u8, 9] {
                    if let Some(v) = self.c64.vdrive_mut(dev) {
                        v.dos.set_rom(Some(dos.clone()));
                    }
                }
                self.setup.dos = Some(dos);
                Ok(())
            }
            Cmd::Paste(text) => {
                let n = self.c64.paste_text(&text);
                self.shared.notice(format!("pasting {n} keys"));
                Ok(())
            }
            Cmd::Joy(joy) => {
                let pressed = (0..2).any(|p| joy[p] & !self.joy[p] != 0);
                if pressed {
                    self.input_seen = true;
                }
                if joy != self.joy {
                    self.probe_lag(|c| {
                        c.bus.input.joy1 = joy[0];
                        c.bus.input.joy2 = joy[1];
                    });
                }
                self.joy = joy;
                self.c64.bus.input.joy1 = joy[0];
                self.c64.bus.input.joy2 = joy[1];
                Ok(())
            }
            Cmd::Open(path) => {
                self.sid_override = None;
                self.open(&path)
                    .map_err(|e| format!("{}: {e}", super::show_path(&path)))
            }
            Cmd::PlayTune { path, song, chip } => {
                // A cartridge would start instead of BASIC (no READY for the player).
                if self.c64.bus.cart.is_some() {
                    self.cart_path = None;
                    self.c64.bus.set_cartridge(None);
                    self.shared
                        .notice("cartridge removed to play the tune".into());
                }
                self.sid_override = chip;
                self.tune_song = song;
                let r = self
                    .open(&path)
                    .map_err(|e| format!("{}: {e}", super::show_path(&path)));
                self.tune_song = 0;
                r
            }
            Cmd::Terminal(book) => {
                self.start_prg("badline terminal", crate::terminal::prg(&book));
                Ok(())
            }
            Cmd::Insert(dev, path) => self
                .insert(dev, &path)
                .map_err(|e| format!("{}: {e}", super::show_path(&path))),
            Cmd::InsertLive(dev, pitch, realtime) => self
                .insert_live(dev, pitch, realtime)
                .map_err(|e| format!("real disk: {e}")),
            Cmd::WriteReal(dev, tpi96) => self
                .write_real(dev, tpi96)
                .map_err(|e| format!("write to real disk: {e}")),
            Cmd::Eject(dev) => {
                self.eject(dev);
                Ok(())
            }
            Cmd::SaveCart => self
                .cart_path
                .clone()
                .ok_or_else(|| "cartridge has no file".to_string())
                .and_then(|path| util::save_cart(&mut self.c64, &path))
                .map(|out| self.shared.notice(out.trim_end().to_string())),
            Cmd::DiscardCart => {
                if let Some(c) = self.c64.bus.cart.as_deref_mut() {
                    c.mark_saved();
                }
                Ok(())
            }
            Cmd::Freeze => {
                if self.c64.bus.freeze_cart() {
                    self.shared.notice("freeze".into());
                    if self.shared.paused.load(Ordering::Relaxed) {
                        self.shared.paused.store(false, Ordering::Relaxed);
                        self.rebase();
                    }
                } else if self.c64.bus.cart.as_ref().is_some_and(|c| c.can_freeze()) {
                    self.shared
                        .notice("freeze is switched off on the cartridge (NoFreeze)".into());
                } else {
                    self.shared.notice("no freeze cartridge plugged in".into());
                }
                Ok(())
            }
            Cmd::EjectCart => {
                self.cart_path = None;
                self.c64.bus.set_cartridge(None);
                self.autostart = None;
                self.power_cycle();
                self.update_warp();
                Ok(())
            }
            Cmd::OpenT64(path, n) => self
                .open_t64(&path, n)
                .map_err(|e| format!("{}: {e}", super::show_path(&path))),
            Cmd::InsertTape(path) => std::fs::read(&path)
                .map_err(|e| e.to_string())
                .and_then(|d| badline_core::media::tap::Tap::parse(&d))
                .map(|tap| {
                    self.c64.insert_tape(Some(&tap));
                    self.tape_path = Some(path.clone());
                })
                .map_err(|e| format!("{}: {e}", super::show_path(&path))),
            Cmd::BlankTape(path) => {
                self.c64
                    .insert_tape(Some(&badline_core::media::tap::Tap::blank()));
                self.tape_path = Some(path);
                Ok(())
            }
            Cmd::EjectTape => {
                self.c64.insert_tape(None);
                self.tape_path = None;
                Ok(())
            }
            Cmd::TapeKey(b) => {
                self.c64.tape_press(b);
                Ok(())
            }
            Cmd::TapeRewindStart => {
                self.c64.tape_rewind_to_start();
                Ok(())
            }
            Cmd::SaveTape => self.save_tape(),
            Cmd::DiscardTape => {
                self.c64.bus.tape.modified = false;
                Ok(())
            }
            Cmd::Save(dev) => self.save(dev),
            Cmd::Discard(dev) => {
                self.discard(dev);
                Ok(())
            }
            Cmd::SetDrive(dev, mode) => self.set_drive_mode(dev, mode),
            Cmd::WriteProtect(dev, on) => {
                if self.c64.drive(dev).is_some() {
                    self.c64.set_write_protect(dev, on);
                } else if let Some(Storage::Image { write_protect, .. }) =
                    self.c64.vdrive_mut(dev).map(|v| &mut v.dos.storage)
                {
                    *write_protect = on;
                }
                Ok(())
            }
            Cmd::Sid(model) => {
                self.setup.sid = model;
                self.sid_override = None;
                Ok(())
            }
            Cmd::Vic(model) => {
                self.setup.vic = model;
                self.model_override = None;
                Ok(())
            }
            Cmd::Board(board) => {
                self.setup.board = board;
                self.c64.set_sid_board(board);
                Ok(())
            }
            Cmd::PortDevice(port, dev) => {
                self.setup.ports[port] = dev;
                self.c64.set_port_device(port, dev);
                Ok(())
            }
            Cmd::PotButtons(port, pressed) => {
                use badline_core::c64::input::PotDevice;
                if matches!(
                    self.c64.port_device(port),
                    PotDevice::None | PotDevice::Buttons { .. }
                ) {
                    let dev = if pressed == [false; 2] {
                        PotDevice::None
                    } else {
                        PotDevice::Buttons { pressed }
                    };
                    self.c64.set_port_device(port, dev);
                }
                Ok(())
            }
            Cmd::LightPen(pen) => {
                self.pen = pen;
                self.c64.set_lightpen(pen);
                Ok(())
            }
            Cmd::HostMouse(port, motion, buttons) => {
                let dev = super::mouse::apply(self.c64.port_device(port), motion, buttons);
                self.setup.ports[port] = dev;
                self.c64.set_port_device(port, dev);
                Ok(())
            }
            Cmd::Digiboost(on) => {
                self.setup.digiboost = on;
                self.c64.set_sid_digiboost(on);
                Ok(())
            }
            Cmd::Sid2(chip) => {
                self.setup.sid2 = chip;
                self.apply_extra_sids()
            }
            Cmd::SidStereo(on) => {
                self.setup.sid_stereo = on;
                self.c64.sid_stereo = on;
                Ok(())
            }
            Cmd::Traps(on) => {
                self.setup.traps = on;
                for dev in 8..=9 {
                    if let Some(v) = self.c64.vdrive_mut(dev) {
                        v.traps = on;
                    }
                }
                Ok(())
            }
            Cmd::List(dev) => {
                self.list(dev);
                Ok(())
            }
            Cmd::LoadFile(dev, name) => self.load_file(dev, &name),
            Cmd::Volume(v) => {
                self.setup.volume = v.clamp(0.0, 1.0);
                Ok(())
            }
            Cmd::Modem(iface, book, sound) => {
                self.setup.modem_sound = sound;
                self.net.phonebook = book.clone();
                self.setup.phonebook = book;
                if iface != self.setup.modem {
                    self.setup.modem = iface;
                    self.c64.set_modem(self.user_modem());
                    self.note_user_port();
                    self.net.reset();
                    self.modem_sfx.clear();
                    self.note_io_conflict();
                }
                Ok(())
            }
            Cmd::Binmon(ev) => {
                self.binmon_event(ev);
                Ok(())
            }
            Cmd::Wic64(s) => {
                let was = self.setup.wic64.is_some();
                if let Some(s) = &s {
                    self.wic.settings = s.clone();
                }
                self.setup.wic64 = s;
                if was != self.setup.wic64.is_some() {
                    self.c64.set_wic64(!was && !self.cable());
                    self.wic.reset();
                    self.note_user_port();
                }
                Ok(())
            }
            Cmd::Wic64Portal(s) => {
                self.wic.settings = s.clone();
                self.setup.wic64 = Some(s);
                // The real loader fetches menue.prg over the WiC64 and runs it;
                // badline fetches it on the host and starts it on a fresh C64.
                let url = "http://x.wic64.net/menue.prg".to_string();
                let (tx, rx) = std::sync::mpsc::channel();
                std::thread::spawn(move || {
                    let r = ureq::get(&url)
                        .call()
                        .map_err(|e| e.to_string())
                        .and_then(|mut r| r.body_mut().read_to_vec().map_err(|e| e.to_string()));
                    let _ = tx.send(r);
                });
                self.portal = Some(rx);
                self.shared.notice("WiC64: loading the portal".to_string());
                Ok(())
            }
            Cmd::Inspector(on) => {
                if on && self.inspect.is_none() {
                    let mut dbg = Debugger::new();
                    dbg.stop_on_trap = false;
                    dbg.history_len = 1000;
                    self.inspect = Some(Inspect {
                        dbg,
                        freeze: Vec::new(),
                        stop: None,
                        frame_step: false,
                    });
                    self.publish_debug();
                } else if !on {
                    self.inspect = None;
                    *self.shared.debug.lock().unwrap() = None;
                }
                Ok(())
            }
            Cmd::Debug(c) => {
                self.debug_cmd(c);
                Ok(())
            }
            Cmd::Mcp(body, reply) => {
                {
                    let resp = self.mcp_call(&body);
                    // A medium loaded over MCP is identified like one opened here.
                    if let Some((path, entry)) = crate::mcp::load_file_call(&body)
                        && let Ok(data) = std::fs::read(&path)
                    {
                        self.identify(&path, &data, entry);
                        self.tune = None;
                        let sid = path
                            .extension()
                            .is_some_and(|e| e.eq_ignore_ascii_case("sid"));
                        // A tune started over MCP shows in MUSIC, the mini player and
                        // the visuals like one picked there.
                        if sid && let Ok(tune) = badline_core::c64::psid::SidTune::parse(&data) {
                            let song = match crate::mcp::load_file_song(&body) {
                                0 => tune.start_song,
                                s => s.min(tune.songs),
                            }
                            .max(1);
                            self.tune = Some((
                                TuneStatus {
                                    path: path.clone(),
                                    name: tune.name.clone(),
                                    author: tune.author.clone(),
                                    released: tune.released.clone(),
                                    song,
                                    songs: tune.songs,
                                    elapsed_ms: None,
                                    chip: self.c64.bus.sid.model(),
                                },
                                None,
                            ));
                        }
                    }
                    let _ = reply.send(resp);
                }
                Ok(())
            }
            Cmd::KeepPitch(on) => {
                self.setup.keep_pitch = on;
                self.wsola.reset();
                self.apply_speed();
                Ok(())
            }
            Cmd::Setup(SetupCmd::Enter) => self.enter_setup(),
            Cmd::Setup(SetupCmd::Poke(pokes)) => {
                if self.parked.is_some() {
                    for (a, v) in pokes {
                        self.c64.bus.ram[a as usize] = v;
                    }
                }
                Ok(())
            }
            Cmd::Setup(SetupCmd::Leave) => {
                self.leave_setup();
                Ok(())
            }
            Cmd::RecordMark(label) => match &mut self.rec {
                Some(r) => {
                    r.marks.push((r.r.seconds(), label));
                    Ok(())
                }
                None => Err("mark: no recording runs".into()),
            },
            Cmd::Record(req) => match self.rec.take() {
                Some(r) => {
                    self.stop_recording(r, None);
                    Ok(())
                }
                None => self
                    .start_recording(&req)
                    .map_err(|e| format!("recording: {e}")),
            },
            Cmd::Rip(base) => {
                let m = (*self.c64).clone();
                let name = self.program.clone().unwrap_or_default();
                let shared = self.shared.clone();
                let frames = 10 * m.bus.vic.timing().mains_hz;
                std::thread::spawn(move || {
                    let dir = crate::rip::next_dir(&base, &name);
                    let opts = badline_core::c64::rip::RipOptions {
                        frames,
                        name,
                        ..Default::default()
                    };
                    shared.notice(match crate::rip::rip_to_dir(&m, &opts, &dir) {
                        Ok((r, files)) => format!(
                            "rip: {} charsets, {} bitmaps, {} sprites{} – {} files in {}",
                            r.charsets.iter().filter(|c| !c.rom).count(),
                            r.bitmaps.len(),
                            r.sprites.len(),
                            if r.sid.is_some() { ", music" } else { "" },
                            files.len(),
                            super::show_path(&dir)
                        ),
                        Err(e) => format!("rip failed: {e}"),
                    });
                });
                self.shared
                    .notice("ripping: watching the next 10 s of the program…".to_string());
                Ok(())
            }
            Cmd::SnapCart(dir) => {
                // A copy settles at an instruction boundary; the running machine
                // stays untouched.
                let mut m = self.c64.clone();
                crate::snapcart::settle(&mut m);
                let path = recording_path(&dir, &self.program_name(), "").with_extension("crt");
                crate::snapcart::build(&m, &self.program_name())
                    .and_then(|crt| {
                        std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
                        std::fs::write(&path, crt)
                            .map_err(|e| format!("{}: {e}", super::show_path(&path)))
                    })
                    .map(|()| {
                        self.shared
                            .notice(format!("cartridge saved: {}", super::show_path(&path)));
                    })
            }
            Cmd::SnapPrg(dir) => {
                let mut m = self.c64.clone();
                crate::snapcart::settle(&mut m);
                let path = recording_path(&dir, &self.program_name(), "").with_extension("prg");
                crate::snapcart::build_prg(&m)
                    .and_then(|prg| {
                        std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
                        std::fs::write(&path, prg)
                            .map_err(|e| format!("{}: {e}", super::show_path(&path)))
                    })
                    .map(|()| {
                        self.shared
                            .notice(format!("program saved: {}", super::show_path(&path)));
                    })
            }
            Cmd::SaveState => self.save_state(false).map(|p| {
                self.shared.notice(format!("state saved: {p}"));
            }),
            Cmd::LoadState(which) => {
                let n = match &which {
                    Which::Nth(n) => format!(" #{n}"),
                    _ => String::new(),
                };
                self.load_state(&which)
                    .map(|p| self.shared.notice(format!("state{n} loaded: {p}")))
            }
            Cmd::RunAhead(n) => {
                self.ahead_auto = n.is_none();
                self.run_ahead = n.unwrap_or(0).min(4);
                self.auto_ahead.cancel();
                Ok(())
            }
            Cmd::RewindBuffer(secs) => {
                self.rewind.set_seconds(secs, self.fps());
                Ok(())
            }
            Cmd::ReplayBuffer(secs) => {
                self.replay.set_seconds(secs, self.fps());
                if secs == 0 {
                    self.replay_audio = Vec::new();
                }
                Ok(())
            }
            Cmd::SaveReplay(req, gif) => self.save_replay(&req, gif),
            Cmd::DegaussSound => {
                if !self.warp {
                    self.modem_sfx
                        .extend(super::crt::degauss_sound(self.audio.rate));
                }
                Ok(())
            }
            Cmd::Mixer(m) => {
                self.mixer = m;
                Ok(())
            }
            Cmd::Spectrum(on) => {
                if on != self.spectrum.is_some() {
                    self.spectrum = on.then(|| (VecDeque::new(), [0.0; super::spectrum::BANDS]));
                    if !on {
                        *self.shared.spectrum.lock().unwrap() = None;
                    }
                }
                Ok(())
            }
            Cmd::Scope(on) => {
                if on != self.scope.is_some() {
                    self.scope = on.then(Default::default);
                    self.c64.set_scope(on);
                    if !on {
                        *self.shared.scope.lock().unwrap() = None;
                    }
                }
                Ok(())
            }
            Cmd::Hitboxes(on) => {
                self.hitboxes = on;
                self.want_layers();
                Ok(())
            }
            Cmd::LayerFx(on) => {
                self.layer_fx = on;
                self.want_layers();
                Ok(())
            }
            Cmd::Interlace(on) => {
                if on != self.interlace.is_some() {
                    self.interlace = on.then(Default::default);
                }
                Ok(())
            }
            Cmd::Rewind(on) => {
                if on && !self.rewinding {
                    if self.rewind.enabled() && self.parked.is_none() {
                        self.rewinding = true;
                        // First step at once.
                        self.rewind_t = Instant::now() - REWIND_STEP;
                    } else if !self.rewind.enabled() {
                        self.shared
                            .notice("rewind is off (MACHINE tab)".to_string());
                    }
                } else if !on && self.rewinding {
                    self.rewinding = false;
                    self.rebase();
                }
                Ok(())
            }
            Cmd::AutoDiskSwap(on) => {
                self.setup.auto_disk_swap = on;
                Ok(())
            }
            Cmd::Detect(cfg) => {
                self.setup.detect = cfg;
                Ok(())
            }
            Cmd::PadPort(port, pen) => {
                self.pad_port = (port, pen);
                Ok(())
            }
            Cmd::Answer(p, yes) => self.answer(p, yes),
            Cmd::ManualPort(port) => {
                if let Some(i) = &mut self.ident {
                    i.manual_port(port);
                    self.remember();
                }
                Ok(())
            }
            Cmd::ForgetMedium => {
                if let Some(i) = &mut self.ident {
                    self.media_store.media.remove(&i.medium.fingerprint);
                    *i = super::detect::Session::new(i.medium.clone(), Default::default());
                    let _ = self.media_store.save(&super::detect::Store::path());
                    self.shared
                        .notice(format!("forgot what was learned about {}", i.medium.name));
                }
                Ok(())
            }
            Cmd::NextDisk => {
                let n = self.disk_set.len();
                if n < 2 {
                    Err("this disk has no set (disk 1/disk 2 … next to it)".to_string())
                } else {
                    let next = (self.set_pos() + 1) % n;
                    let lines = self.c64.screen_text();
                    self.set_watch.mute(&lines);
                    self.swap_set_disk(next, "")
                }
            }
            Cmd::GwRealtime(on) => {
                self.gw_realtime = on;
                Ok(())
            }
            Cmd::AutoWarp(on) => {
                self.auto.enabled = on;
                self.auto.reset();
                self.update_warp();
                Ok(())
            }
            Cmd::Resume(on) => {
                self.setup.resume = on;
                Ok(())
            }
            Cmd::Reset => {
                self.c64.reset();
                self.auto_ahead.cancel();
                self.shared.notice("reset".into());
                Ok(())
            }
            Cmd::HardReset => {
                self.autostart = None;
                self.power_cycle();
                self.update_warp();
                self.rebase();
                self.shared.notice("power cycle".into());
                Ok(())
            }
            Cmd::Warp(on) => {
                self.user_warp = on;
                self.update_warp();
                Ok(())
            }
            Cmd::Quit => Ok(()),
        };
        if let Err(e) = result {
            self.shared.notice(e);
        }
        self.publish_status();
    }

    /// Park the user's machine and run the display test program on a fresh one.
    fn enter_setup(&mut self) -> Result<(), String> {
        if self.parked.is_some() {
            return Ok(());
        }
        let mut c = C64::new(self.setup.roms.clone());
        c.set_sid_model(self.setup.sid);
        // The test machine runs at the user's machine's frame rate.
        c.set_vic_model(self.c64.bus.vic.model);
        c.set_sid_board(self.setup.board);
        c.set_sid_digiboost(self.setup.digiboost);
        if !c.run_until_ready(6_000_000) {
            return Err("display setup: test machine did not boot".into());
        }
        let (start, _) = c.load_prg(super::setup::TEST_PRG)?;
        // Past the BASIC stub (`SYS 2061`).
        c.cpu.set_pc(start + 12);
        for (a, v) in super::setup::initial_pokes() {
            c.bus.ram[a as usize] = v;
        }
        c.set_audio_rate(self.audio.rate);
        c.retune_audio_rate(self.rate);
        let user = std::mem::replace(&mut self.c64, Box::new(c));
        self.parked = Some(Box::new(Parked {
            c64: user,
            autostart: self.autostart.take(),
            user_warp: self.user_warp,
        }));
        self.user_warp = false;
        self.swapped();
        Ok(())
    }

    /// Back to the user's machine exactly where it was parked.
    fn leave_setup(&mut self) {
        let Some(p) = self.parked.take() else {
            return;
        };
        let p = *p;
        self.c64 = p.c64;
        self.auto_ahead.cancel();
        self.autostart = p.autostart;
        self.user_warp = p.user_warp;
        if self.autostart.is_none() && self.c64.typer.is_none() {
            self.c64.bus.input.matrix = self.keys.0;
            self.c64.bus.input.restore = self.keys.1;
        }
        self.c64.retune_audio_rate(self.rate);
        self.swapped();
        self.shared.status.lock().unwrap().setup = false;
    }

    /// The machine was swapped: frame bookkeeping, warp and the schedule start over.
    fn swapped(&mut self) {
        self.auto.reset();
        self.probe.reset(&self.c64);
        self.seen_frame = self.c64.bus.vic.frame;
        self.frame_start = self.c64.cpu.cycles;
        self.update_warp();
        if self.warp {
            self.c64.set_audio_rate(0);
        }
        self.rebase();
    }

    /// Warp = the user's choice or a running autostart. Audio is off while warping.
    fn update_warp(&mut self) {
        // A real disk still streaming in can't be read faster than it turns.
        let on = (self.user_warp || self.autostart.is_some() || self.auto.on()) && !self.streaming;
        if on != self.warp {
            self.warp = on;
            self.shared.warp.store(on, Ordering::Relaxed);
            self.c64
                .set_audio_rate(if on { 0 } else { self.audio.rate });
            self.rate = self.audio.rate;
            if !on {
                self.rebase();
            }
        }
    }

    /// Take a drive slot's medium out of the machine (without a disk-change sequence).
    fn take_media(&mut self, dev: u8) -> Media {
        let i = (dev - 8) as usize;
        self.c64.sync_drives();
        if let Some(d) = self.c64.bus.iec.drives[i].as_deref_mut() {
            return d.attach(None).map_or(Media::None, Media::Disk);
        }
        match self.c64.vdrive_mut(dev) {
            Some(v) => Media::Storage(std::mem::take(&mut v.dos.storage)),
            None => Media::None,
        }
    }

    /// Power cycle and autostart a program badline brings along (terminal, portal).
    fn start_prg(&mut self, name: &str, prg: Vec<u8>) {
        self.program = Some(name.into());
        self.model_override = None;
        self.sid_override = None;
        self.tune = None;
        self.shared.message.lock().unwrap().take();
        self.autostart = Some(Autostart {
            file: Some(AutoFile::Prg(prg)),
            load_cmd: None,
            typing: Vec::new(),
            deadline: AUTOSTART_MAX_CYCLES,
            tape: TapeStage::None,
        });
        self.power_cycle();
        self.c64.bus.input.release_all();
        self.c64.bus.input.restore = false;
        self.update_warp();
    }

    /// The speeder's parallel cable is plugged into the user port (drive 8 is a true
    /// 1541 with a speeder set).
    fn cable(&self) -> bool {
        self.setup.speeder.is_some() && self.setup.modes[0] == DriveMode::True1541
    }

    /// The modem interface the machine gets: a user-port modem gives way to the cable.
    fn user_modem(&self) -> Option<badline_core::c64::modem::Interface> {
        use badline_core::c64::modem::Interface;
        self.setup
            .modem
            .filter(|&m| !(m == Interface::Userport && self.cable()))
    }

    /// Tell the user when the parallel cable keeps the WiC64 or modem off the port.
    fn note_user_port(&self) {
        use badline_core::c64::modem::Interface;
        if !self.cable() {
            return;
        }
        let what = match (
            self.setup.wic64.is_some(),
            self.setup.modem == Some(Interface::Userport),
        ) {
            (true, true) => "WiC64 and the user-port modem are",
            (true, false) => "WiC64 is",
            (false, true) => "user-port modem is",
            (false, false) => return,
        };
        self.shared.notice(format!(
            "the speeder's parallel cable is on the user port – the {what} unplugged"
        ));
    }

    /// Fresh machine with the configured drives; disks stay where they were.
    fn power_cycle(&mut self) {
        self.rewind.clear();
        let media = [self.take_media(8), self.take_media(9)];
        // The cartridge stays plugged in (with its state, e.g. flash contents).
        let cart = self.c64.bus.cart.take();
        // So does the datasette with its tape and keys.
        let tape = self.c64.take_tape();
        // And the modem with its connection. The WiC64 is powered by the user port:
        // it restarts with the C64.
        let modem = self.c64.take_modem();
        self.c64.set_wic64(false);
        self.wic.reset();
        *self.c64 = C64::new(self.setup.machine_roms());
        self.auto_ahead.cancel();
        self.c64.put_tape(tape);
        // The parallel cable takes the user port: no WiC64 or user-port modem then.
        let want = self.user_modem();
        if modem.as_ref().map(|m| m.iface) == want {
            self.c64.put_modem(modem);
        } else {
            self.c64.set_modem(want);
            self.net.reset();
        }
        if self.setup.wic64.is_some() && !self.cable() {
            self.c64.set_wic64(true);
        }
        if let Some(mut c) = cart {
            c.reset(0);
            self.c64.bus.set_cartridge(Some(*c));
            self.note_io_conflict();
        }
        self.c64
            .set_sid_model(self.sid_override.unwrap_or(self.setup.sid));
        self.c64.set_vic_model(self.wanted_model());
        self.c64.set_sid_board(self.setup.board);
        self.c64.set_sid_digiboost(self.setup.digiboost);
        self.apply_extra_sids().ok();
        for (i, d) in self.setup.ports.into_iter().enumerate() {
            self.c64.set_port_device(i, d);
        }
        for (i, m) in media.into_iter().enumerate() {
            let dev = 8 + i as u8;
            self.attach_slot(dev);
            match m {
                Media::Disk(d) => {
                    self.c64.attach_disk(dev, Some(d));
                }
                Media::Storage(s) => {
                    if let Some(v) = self.c64.vdrive_mut(dev) {
                        v.dos.storage = s;
                    }
                }
                Media::None => {}
            }
        }
        self.c64.set_audio_rate(self.audio.rate);
        self.rate = self.audio.rate;
        self.c64.bus.input.joy1 = self.joy[0];
        self.c64.bus.input.joy2 = self.joy[1];
        if self.autostart.is_none() {
            self.c64.bus.input.matrix = self.keys.0;
            self.c64.bus.input.restore = self.keys.1;
        }
        if self.warp {
            self.c64.set_audio_rate(0);
        }
        self.seen_frame = 0;
        self.frame_start = 0;
        self.led_mark = [(0, 0); 2];
    }

    /// Put the configured device (true 1541, virtual drive or nothing) into a slot.
    fn attach_slot(&mut self, dev: u8) {
        let i = (dev - 8) as usize;
        self.c64.set_drive(dev, None);
        self.c64.set_vdrive(dev, None);
        if dev == 8 {
            self.c64.set_parallel(None);
        }
        match self.setup.modes[i] {
            DriveMode::Off => {}
            DriveMode::True1541 => {
                if dev == 8
                    && let Some(s) = &self.setup.speeder
                {
                    // The speeder's DOS (+ expansion) and the user-port cable.
                    self.c64
                        .set_drive_expanded(dev, Some(s.dos.clone()), s.exp.clone());
                    self.c64.set_parallel(Some(dev));
                } else if let Some(dos) = &self.setup.dos {
                    // Realistic mechanics (MechConfig::default()).
                    self.c64.set_drive(dev, Some(dos.clone()));
                }
            }
            DriveMode::Virtual => {
                let mut v = VDrive::new(dev);
                v.traps = self.setup.traps;
                // M-R of the ROM area (drive detection) reads the real DOS ROM.
                v.dos.set_rom(self.setup.dos.clone());
                self.c64.set_vdrive(dev, Some(v));
            }
        }
    }

    fn set_drive_mode(&mut self, dev: u8, mode: DriveMode) -> Result<(), String> {
        let i = (dev - 8) as usize;
        if mode == DriveMode::True1541 && self.setup.dos.is_none() {
            return Err("no 1541 DOS ROM – run `badline roms fetch`".into());
        }
        if self.setup.modes[i] == mode {
            return Ok(());
        }
        self.apply_host_changes();
        self.setup.modes[i] = mode;
        self.attach_slot(dev);
        if dev == 8 {
            // The cable comes and goes with the true drive: the user port follows.
            let wic = self.setup.wic64.is_some() && !self.cable();
            if wic != self.c64.bus.wic64.is_some() {
                self.c64.set_wic64(wic);
                self.wic.reset();
            }
            let want = self.user_modem();
            if self.c64.bus.modem.as_ref().map(|m| m.iface) != want {
                self.c64.set_modem(want);
                self.net.reset();
            }
        }
        self.media[i] = None;
        self.listings[i] = None;
        self.led_mark[i] = (0, 0);
        Ok(())
    }

    fn insert(&mut self, dev: u8, path: &Path) -> Result<(), String> {
        let i = (dev - 8) as usize;
        self.release_live(dev, false);
        if self.c64.vdrive(dev).is_some() {
            self.apply_host_changes();
            let storage = util::vdrive_storage(path, false)?;
            if let Some(v) = self.c64.vdrive_mut(dev) {
                v.dos.storage = storage;
            }
        } else if self.c64.drive(dev).is_some() {
            if path.is_dir() {
                return Err("a folder needs a virtual drive".into());
            }
            let data = std::fs::read(path).map_err(|e| e.to_string())?;
            let disk = Disk::from_image(&data)?;
            self.c64.insert_disk(dev, Some(disk));
        } else {
            return Err(format!("no drive {dev} attached"));
        }
        self.media[i] = Some(path.to_path_buf());
        if dev == 8 {
            self.note_set(path);
        }
        self.list(dev);
        Ok(())
    }

    /// Drive 8 got `path`: keep the set it belongs to, or find the new one.
    fn note_set(&mut self, path: &Path) {
        if !self.disk_set.iter().any(|p| p == path) {
            let set = crate::diskset::discover(path);
            self.disk_set = if set.len() > 1 { set } else { Vec::new() };
            self.set_watch = Default::default();
        }
    }

    /// Position of drive 8's disk in its set.
    fn set_pos(&self) -> usize {
        let cur = self.media[0].as_deref();
        self.disk_set
            .iter()
            .position(|p| Some(p.as_path()) == cur)
            .unwrap_or(0)
    }

    /// Put disk `i` of the set into drive 8 (timed like a hand change). Refused while
    /// the disk in the drive has unsaved changes – those would be lost.
    fn swap_set_disk(&mut self, i: usize, why: &str) -> Result<(), String> {
        let modified = self
            .c64
            .drive(8)
            .map(|d| d.bus.mech.modified())
            .or_else(|| {
                self.c64
                    .vdrive(8)
                    .map(|v| matches!(v.dos.storage, Storage::Image { dirty: true, .. }))
            })
            .unwrap_or(false);
        let n = self.disk_set.len();
        if modified {
            return Err(format!(
                "disk {} of {n}{why}: the disk in drive 8 has unsaved changes – save or \
                 change it on the Drives page",
                i + 1
            ));
        }
        let path = self.disk_set[i].clone();
        self.insert(8, &path)?;
        self.shared.notice(format!(
            "disk {} of {n} in drive 8{why}: {}",
            i + 1,
            path.file_name().unwrap_or_default().to_string_lossy()
        ));
        Ok(())
    }

    /// Disk sets: the screen asks for another disk of the set → put it in.
    fn watch_disk_set(&mut self) {
        if self.disk_set.len() < 2 || !self.setup.auto_disk_swap || self.autostart.is_some() {
            return;
        }
        let lines = self.c64.screen_text();
        let cur = self.set_pos();
        if let Some(want) = self.set_watch.check(&lines, cur, self.disk_set.len())
            && let Err(e) = self.swap_set_disk(want, " (the program asked for it)")
        {
            self.shared.notice(e);
        }
    }

    /// The real disk from the Greaseweazle drive for the true drive `dev` (#70).
    /// The worker reads all of it while the emulation runs on; `pump_live` puts it
    /// into the drive once it is complete, so the emulation never waits for the
    /// real drive.
    fn insert_live(
        &mut self,
        dev: u8,
        pitch: crate::gw::live::Pitch,
        realtime: bool,
    ) -> Result<(), String> {
        let i = (dev - 8) as usize;
        if self.c64.drive(dev).is_none() {
            return Err(format!("drive {dev} must be the 1541-II (true drive)"));
        }
        self.release_live(dev, false);
        if self.live.iter().any(|l| l.is_some()) {
            return Err("the Greaseweazle already serves the other drive".into());
        }
        if self.gw_write_busy() {
            return Err("the Greaseweazle is still writing an image".into());
        }
        if self
            .c64
            .drive(dev)
            .is_some_and(|d| d.bus.mech.disk.is_some())
        {
            self.c64.insert_disk(dev, None);
        }
        self.live_mech[i] = self.c64.drive(dev).map(|d| d.bus.mech.config());
        let sel = crate::gw::DriveSel::parse("A")?;
        self.live_told[i] = 0;
        self.live[i] = Some(crate::gw::live::LiveDisk::open(
            None,
            sel,
            pitch,
            self.live_finish.take(),
            realtime,
        ));
        self.media[i] = None;
        self.listings[i] = Some(Listing {
            note: Some("reading the real disk …".into()),
            ..Listing::default()
        });
        Ok(())
    }

    /// Real disks: into the drive once read completely, written tracks to their
    /// writers. Never waits for the real drive.
    fn pump_live(&mut self) {
        const LIVE_OUT: &str = "no disk (real disk taken out)";
        const READING: &str = "reading the real disk …";
        const REALTIME: &str = "real time: read as the drive reads it (no listing here)";
        let mut streaming = false;
        for i in 0..2 {
            let dev = 8 + i as u8;
            let Some(live) = &self.live[i] else { continue };
            if let Some(e) = live.status().error.filter(|_| true) {
                self.shared.notice(format!("drive {dev}: real disk – {e}"));
                self.release_live(dev, false);
                self.listings[i] = None;
                continue;
            }
            if let Some((t, speed)) = self.sched {
                live.set_clock(
                    self.shared.epoch + Duration::from_secs_f64(t.max(0.0)),
                    speed,
                );
            }
            let change = live.pump(&mut self.c64, dev);
            streaming |= live.streaming();
            // Write problems loudly (verify failures, half tracks, write protect).
            let errs = live.status().write_errors;
            if errs.len() > self.live_told[i] {
                for e in &errs[self.live_told[i]..] {
                    self.shared.notice(format!("drive {dev}: real disk – {e}"));
                }
                self.live_told[i] = errs.len();
            }
            let note = |l: &Option<Listing>| l.as_ref().and_then(|l| l.note.clone());
            match change {
                Some(crate::gw::live::Change::Inserted) => {
                    let st = live.status();
                    self.shared.notice(format!(
                        "drive {dev}: real disk in ({} TPI drive{})",
                        if st.tpi96 == Some(true) { 96 } else { 48 },
                        if st.write_protect {
                            ", write protected"
                        } else {
                            ""
                        }
                    ));
                    if st.live {
                        self.listings[i] = Some(Listing {
                            note: Some(REALTIME.into()),
                            ..Listing::default()
                        });
                    } else if st.read < st.total {
                        self.listings[i] = Some(Listing {
                            note: Some(READING.into()),
                            ..Listing::default()
                        });
                    } else {
                        self.list(dev);
                    }
                }
                Some(crate::gw::live::Change::Removed) => {
                    self.shared
                        .notice(format!("drive {dev}: real disk taken out"));
                    self.listings[i] = Some(Listing {
                        note: Some(LIVE_OUT.into()),
                        ..Listing::default()
                    });
                }
                None => {
                    let n = note(&self.listings[i]);
                    if n.as_deref() == Some(LIVE_OUT) && live.status().present {
                        // A new disk went into the real drive: it is being read.
                        self.listings[i] = Some(Listing {
                            note: Some(READING.into()),
                            ..Listing::default()
                        });
                    } else if n.as_deref() == Some(READING) && !live.streaming() {
                        let st = live.status();
                        if st.inserted && st.read == st.total {
                            self.list(dev);
                        }
                    }
                }
            }
        }
        if streaming != self.streaming {
            self.streaming = streaming;
            self.update_warp();
        }
    }

    /// Write drive `dev`'s disk onto the disk in the Greaseweazle drive, in the
    /// background (the emulation runs on; a live disk opened later waits for it).
    fn write_real(&mut self, dev: u8, tpi96: bool) -> Result<(), String> {
        let i = (dev - 8) as usize;
        if self.live.iter().any(|l| l.is_some()) {
            return Err("the Greaseweazle serves a drive as its real disk – eject it first".into());
        }
        if self.gw_write_busy() {
            return Err("already writing".into());
        }
        let disk = self
            .c64
            .disk_mut(dev)
            .map(|d| d.clone())
            .ok_or("no disk in the drive")?;
        let name = self.media[i]
            .as_ref()
            .and_then(|p| p.file_name())
            .map_or("the disk".into(), |n| n.to_string_lossy().into_owned());
        let sel = crate::gw::DriveSel::parse("A")?;
        let (p, t) =
            crate::gw::write::spawn(disk, name.clone(), sel, tpi96, self.live_finish.take());
        self.live_finish = t;
        self.gw_write = Some(p);
        self.gw_write_told = false;
        self.shared
            .notice(format!("writing {name} onto the real disk …"));
        Ok(())
    }

    /// The write's progress; once it ended, tell the result (once).
    fn gw_write_status(&mut self) -> Option<crate::gw::write::Progress> {
        let p = self
            .gw_write
            .as_ref()?
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        if p.finished && !self.gw_write_told {
            self.gw_write_told = true;
            self.shared.notice(match (&p.error, p.failed.len()) {
                (Some(e), _) => format!("real disk not written: {e}"),
                (None, 0) => format!("{} written onto the real disk and verified", p.name),
                (None, n) => format!("{}: {n} tracks did not read back", p.name),
            });
        }
        Some(p)
    }

    fn gw_write_busy(&self) -> bool {
        self.gw_write
            .as_ref()
            .is_some_and(|p| !p.lock().unwrap_or_else(|e| e.into_inner()).finished)
    }

    /// Take a real disk's link away (eject, other disk, quit). Everything written
    /// goes to the disk: in the background (`wait` false – the emulation runs on),
    /// or right here (quit).
    fn release_live(&mut self, dev: u8, wait: bool) {
        let i = (dev - 8) as usize;
        let Some(live) = self.live[i].take() else {
            return;
        };
        let n = if live.status().inserted {
            live.collect(&mut self.c64, dev, true)
        } else {
            0
        };
        if let Some(mut cfg) = self.live_mech[i].take() {
            // The emulated 1541 keeps the real drive's speed – one motor for every
            // disk, like a real drive: a single-drive copier measures a track on
            // the source and writes it with the same speed onto the target (0.2 %
            // difference let one moved its sector 0 behind the wrong header).
            if let Some(rpm) = live.rpm() {
                cfg.rpm_centi = (rpm * 100.0).round() as u32;
            }
            self.c64.set_drive_config(dev, cfg);
        }
        if wait {
            if let Some(t) = self.live_finish.take() {
                let _ = t.join();
            }
            live.flush();
            let st = live.status();
            if let Some(e) = st.write_errors.last().or(st.error.as_ref()) {
                eprintln!("drive {dev}: real disk – {e}");
            }
            return;
        }
        if n > 0 || live.status().writes_pending > 0 {
            self.shared.notice(format!(
                "drive {dev}: real disk out – writing back in the background"
            ));
        } else {
            // Never silently: the C64 would only see DRIVE NOT READY.
            self.shared.notice(format!(
                "drive {dev}: real disk out (Greaseweazle released)"
            ));
        }
        let prev = self.live_finish.take();
        self.live_finish = std::thread::Builder::new()
            .name("greaseweazle-release".into())
            .spawn(move || {
                if let Some(t) = prev {
                    let _ = t.join();
                }
                if let Some(t) = live.finish_in_background() {
                    let _ = t.join();
                }
            })
            .ok();
    }

    fn eject(&mut self, dev: u8) {
        let i = (dev - 8) as usize;
        self.release_live(dev, false);
        if self.c64.drive(dev).is_some() {
            self.c64.insert_disk(dev, None);
        } else if self.c64.vdrive(dev).is_some() {
            self.apply_host_changes();
            if let Some(v) = self.c64.vdrive_mut(dev) {
                v.dos.storage = Storage::Empty;
            }
        }
        self.media[i] = None;
        self.listings[i] = None;
    }

    /// Write the disk back to its file. A D64 that no longer converts cleanly (copy
    /// protection, half tracks, bad GCR) is saved as a G64 next to it.
    fn save(&mut self, dev: u8) -> Result<(), String> {
        let i = (dev - 8) as usize;
        if self.live[i].is_some() {
            return Err(format!(
                "drive {dev}: a real disk is written as the C64 writes"
            ));
        }
        let path = self.media[i]
            .clone()
            .ok_or(format!("drive {dev}: no file to save to"))?;
        let ext = path
            .extension()
            .map(|e| e.to_string_lossy().to_ascii_lowercase())
            .unwrap_or_default();
        if self.c64.vdrive(dev).is_some() {
            let msg = util::save_vdrive_disk(&mut self.c64, dev, &path)?;
            self.shared.notice(msg.trim().to_string());
            return Ok(());
        }
        let disk = self
            .c64
            .disk_mut(dev)
            .ok_or(format!("no disk in drive {dev}"))?;
        let (target, image) = match disk.to_image(&ext) {
            Ok(img) => (path.clone(), img),
            Err(e) if ext == "d64" => {
                let g64 = path.with_extension("g64");
                eprintln!(
                    "{}: not a clean D64 any more ({e}), saving G64",
                    super::show_path(&path)
                );
                (g64, disk.to_image("g64")?)
            }
            Err(e) => return Err(e),
        };
        std::fs::write(&target, image)
            .map_err(|e| format!("{}: {e}", super::show_path(&target)))?;
        disk.dirty = false;
        self.shared
            .notice(format!("drive {dev}: saved {}", super::show_path(&target)));
        self.media[i] = Some(target);
        Ok(())
    }

    fn discard(&mut self, dev: u8) {
        if let Some(d) = self.c64.disk_mut(dev) {
            d.dirty = false;
        } else if let Some(Storage::Image { dirty, .. }) =
            self.c64.vdrive_mut(dev).map(|v| &mut v.dos.storage)
        {
            *dirty = false;
        }
    }

    /// Write changes a program made to a host folder back to the folder.
    fn apply_host_changes(&mut self) {
        for dev in 8..=9u8 {
            let i = (dev - 8) as usize;
            let Some(dir) = self.media[i].clone().filter(|p| p.is_dir()) else {
                continue;
            };
            match util::apply_host_changes(&mut self.c64, dev, &dir) {
                Err(e) => self.shared.notice(e),
                // A changed folder changes the listing.
                Ok(out) if !out.is_empty() => self.list(dev),
                Ok(_) => {}
            }
        }
    }

    /// Read the directory of the medium in `dev` into the listing cache.
    fn list(&mut self, dev: u8) {
        let i = (dev - 8) as usize;
        let listing = if self.c64.drive(dev).is_some() {
            match self.c64.disk_mut(dev) {
                None => Listing {
                    note: Some("no disk".into()),
                    ..Listing::default()
                },
                Some(disk) => match badline_core::media::d64::write(disk)
                    .and_then(|d| badline_core::vdrive::fs::Image::from_d64(&d))
                {
                    Ok(img) => image_listing(&img),
                    Err(e) => Listing {
                        note: Some(format!("no CBM directory readable ({e})")),
                        ..Listing::default()
                    },
                },
            }
        } else if let Some(v) = self.c64.vdrive(dev) {
            match &v.dos.storage {
                Storage::Empty => Listing {
                    note: Some("no disk".into()),
                    ..Listing::default()
                },
                Storage::Image { img, .. } => image_listing(img),
                Storage::Host(h) => Listing {
                    title: h.title.clone(),
                    header: None,
                    entries: h
                        .files
                        .iter()
                        .map(|f| DirEntry {
                            blocks: f.data.len().div_ceil(254) as u16,
                            raw: f.name.clone(),
                            name: petscii_display(&f.name),
                            kind: file_kind(f.ftype).into(),
                        })
                        .collect(),
                    free: None,
                    note: None,
                },
            }
        } else {
            Listing {
                note: Some("drive off".into()),
                ..Listing::default()
            }
        };
        self.listings[i] = Some(listing);
    }

    /// Load a file from the directory list: needs BASIC at its prompt.
    fn load_file(&mut self, dev: u8, name: &[u8]) -> Result<(), String> {
        if self.autostart.is_some() {
            return Err("an autostart is still running".into());
        }
        let m = &self.c64;
        if m.bus.ram[0xC6] != 0 || !m.screen_contains("READY.") || !basic_idle(m) {
            return Err("the C64 is not waiting at the BASIC prompt".into());
        }
        let shown = petscii_name(name);
        let cmd = format!("LOAD\"{shown}\",{dev},1");
        // Clear the screen first so no earlier READY. counts as the load's end.
        let mut typing = vec![0x93];
        typing.extend(name_typing(&cmd, name));
        typing.push(b'\r');
        self.autostart = Some(Autostart {
            file: None,
            load_cmd: Some(cmd),
            typing,
            deadline: self.c64.cpu.cycles + LOAD_MAX_CYCLES,
            tape: TapeStage::None,
        });
        self.c64.bus.input.release_all();
        self.c64.bus.input.restore = false;
        self.update_warp();
        Ok(())
    }

    /// Autostart: power cycle, then (in warp, the picture keeps running) boot to
    /// READY, load and run the file – see [`Emu::step_autostart`].
    fn open(&mut self, path: &Path) -> Result<(), String> {
        // A disk list (#74): start with its first disk, the rest is the set.
        if path
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("m3u"))
        {
            let set = crate::diskset::discover(path);
            let first = set.first().ok_or("the list names no disk images")?.clone();
            self.open(&first)?;
            if set.len() > 1 {
                self.disk_set = set;
                self.set_watch = Default::default();
            }
            return Ok(());
        }
        let data = std::fs::read(path).map_err(|e| e.to_string())?;
        self.program = path.file_stem().map(|s| s.to_string_lossy().into_owned());
        self.model_override = None;
        self.tune = None;
        self.identify(path, &data, None);
        let ext = path
            .extension()
            .map(|e| e.to_string_lossy().to_ascii_lowercase())
            .unwrap_or_default();
        let file = match ext.as_str() {
            "prg" => AutoFile::Prg(data),
            // Pictures (#6): PNG → Koala, shown by a small viewer.
            "png" => AutoFile::Prg(crate::koala::viewer_prg(&crate::koala::png_to_koala(
                &data,
            )?)?),
            "koa" | "kla" => AutoFile::Prg(crate::koala::viewer_prg(&data)?),
            "t64" => return self.open_t64(path, 0),
            "crt" => {
                let crt = badline_core::media::crt::Crt::parse(&data)?;
                let cart = badline_core::c64::cart::Cartridge::from_crt(&crt)?;
                self.c64.bus.set_cartridge(Some(cart));
                self.cart_path = Some(path.to_path_buf());
                self.shared.message.lock().unwrap().take();
                self.autostart = None;
                self.power_cycle();
                self.c64.bus.input.release_all();
                self.c64.bus.input.restore = false;
                self.update_warp();
                return Ok(());
            }
            "d64" | "g64" | "scp" | "p64" | "nib" | "nbz" => {
                let disk = Disk::from_image(&data)?;
                if self.c64.drive(8).is_none() && self.c64.vdrive(8).is_none() {
                    // Autostart needs a drive #8: a true 1541 if possible.
                    let mode = if self.setup.dos.is_some() {
                        DriveMode::True1541
                    } else {
                        DriveMode::Virtual
                    };
                    self.set_drive_mode(8, mode)?;
                }
                if self.c64.vdrive(8).is_some() {
                    let storage = Storage::from_image(&data, false)?;
                    AutoFile::Storage(storage)
                } else {
                    AutoFile::Disk(disk)
                }
            }
            "sid" => {
                let tune = badline_core::c64::psid::SidTune::parse(&data)?;
                // NTSC-only tunes run on the NTSC preset (#141 S2), the others on
                // the chosen one.
                if tune.ntsc_only() && !self.setup.vic.is_ntsc() {
                    self.model_override = Some(VicModel::Mos6567R8);
                }
                let song = match self.tune_song {
                    0 => tune.start_song,
                    s => s.min(tune.songs),
                }
                .max(1);
                self.tune = Some((
                    TuneStatus {
                        path: path.to_path_buf(),
                        name: tune.name.clone(),
                        author: tune.author.clone(),
                        released: tune.released.clone(),
                        song,
                        songs: tune.songs,
                        elapsed_ms: None,
                        chip: self.sid_override.unwrap_or(self.setup.sid),
                    },
                    None,
                ));
                AutoFile::Sid(tune, song)
            }
            "tap" => {
                let tap = badline_core::media::tap::Tap::parse(&data)?;
                self.tape_path = Some(path.to_path_buf());
                AutoFile::Tape(tap)
            }
            e => return Err(format!("unknown file type .{e}")),
        };
        if matches!(file, AutoFile::Disk(_) | AutoFile::Storage(_)) {
            self.eject(8);
            self.media[0] = Some(path.to_path_buf());
            self.note_set(path);
        }
        self.shared.message.lock().unwrap().take();
        if let Some(m) = self
            .model_override
            .filter(|_| matches!(file, AutoFile::Sid(..)))
        {
            self.shared.notice(format!(
                "NTSC-only tune – runs on the {} preset",
                m.preset_label()
            ));
        }
        self.autostart = Some(Autostart {
            file: Some(file),
            load_cmd: None,
            typing: Vec::new(),
            deadline: AUTOSTART_MAX_CYCLES,
            tape: TapeStage::None,
        });
        self.power_cycle();
        self.c64.bus.input.release_all();
        self.c64.bus.input.restore = false;
        self.update_warp();
        Ok(())
    }

    /// Auto detection (#132): who the opened medium is, and what is remembered about
    /// it applied before the power cycle (PAL/NTSC, real 1541). Other files (SID,
    /// pictures) end the previous medium's session.
    fn identify(&mut self, path: &Path, data: &[u8], entry: Option<usize>) {
        use super::detect::{Session, twin, video_name};
        const MEDIA: [&str; 10] = [
            "d64", "g64", "scp", "p64", "nib", "nbz", "tap", "t64", "crt", "prg",
        ];
        self.detect_probe = Default::default();
        let ext = path
            .extension()
            .map(|e| e.to_string_lossy().to_ascii_lowercase())
            .unwrap_or_default();
        if !MEDIA.contains(&ext.as_str()) {
            self.ident = None;
            self.ident_src = None;
            return;
        }
        let file = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let m = crate::medium::identify(&file, data, entry);
        let mem = self
            .media_store
            .media
            .get(&m.fingerprint)
            .cloned()
            .unwrap_or_default();
        let s = Session::new(m, mem);
        let mut notes = Vec::new();
        let cfg = self.setup.detect.clone();
        if cfg.on
            && cfg.video
            && let Some(v) = s.video()
        {
            let want = twin(self.setup.vic, v);
            if want != self.setup.vic {
                self.model_override = Some(want);
                notes.push(format!("{} machine", video_name(v).to_ascii_uppercase()));
            }
        }
        if cfg.on
            && cfg.drive
            && s.mem.true_drive == Some(true)
            && self.setup.dos.is_some()
            && self.c64.vdrive(8).is_some()
            && self.set_drive_mode(8, DriveMode::True1541).is_ok()
        {
            notes.push("real 1541".into());
        }
        if cfg.on
            && cfg.joystick
            && let Some(p) = s.port
        {
            notes.push(format!("joystick in port {}", p + 1));
        }
        let stem = path.file_stem().map(|s| s.to_string_lossy().into_owned());
        if !notes.is_empty() || stem.as_deref() != Some(s.medium.name.as_str()) {
            let mut t = s.medium.name.clone();
            for n in &notes {
                t.push_str(" · ");
                t.push_str(n);
            }
            self.shared.notice(t);
        }
        self.program = Some(s.medium.name.clone());
        self.ident = Some(s);
        self.ident_src = Some((path.to_path_buf(), entry));
    }

    /// Sample this frame with the detection probe: a medium runs (autostart done),
    /// detection is on, every `DETECT_EVERY`th frame.
    fn sampling(&self, frame: u64) -> bool {
        self.ident.is_some()
            && self.setup.detect.on
            && self.autostart.is_none()
            && self.parked.is_none()
            && frame.is_multiple_of(DETECT_EVERY)
    }

    /// Decisions from the probe's windows, the virtual drive and the screen (#132).
    fn step_detect(&mut self) {
        use super::detect::{Event, Proposal};
        use crate::medium::Video;
        let Some(i) = &mut self.ident else {
            return;
        };
        let frame = self.c64.bus.vic.frame;
        i.expire(frame);
        let cfg = self.setup.detect.clone();
        if !cfg.on || self.autostart.is_some() || self.parked.is_some() {
            return;
        }
        let mut events = Vec::new();
        if let Some(u) = self.detect_probe.take_window() {
            use badline_core::c64::input::PotDevice;
            let pad = i.port.unwrap_or(self.pad_port.0);
            let free = [0, 1].map(|p| {
                matches!(
                    self.c64.port_device(p),
                    PotDevice::None | PotDevice::Buttons { .. }
                )
            });
            events = i.window(&u, &cfg, pad, free, !self.pad_port.1, frame);
        }
        // Drive code sent to the virtual drive: only a real 1541 can run it.
        if self.setup.dos.is_some()
            && self.c64.vdrive(8).is_some_and(|v| v.dos.code.execs > 0)
            && let Some(e) = i.propose(Proposal::TrueDrive, &cfg, frame)
        {
            events.push(e);
        }
        // The screen names the other video standard (only one of them).
        if frame >= self.screen_check + 100 {
            self.screen_check = frame;
            let text = self.c64.screen_text().join(" ").to_ascii_uppercase();
            let words: Vec<&str> = text.split(|c: char| !c.is_ascii_alphanumeric()).collect();
            let (ntsc, pal) = (words.contains(&"NTSC"), words.contains(&"PAL"));
            let is_ntsc = self.c64.bus.vic.model.is_ntsc();
            let want = match (ntsc, pal) {
                (true, false) if !is_ntsc => Some(Video::Ntsc),
                (false, true) if is_ntsc => Some(Video::Pal),
                _ => None,
            };
            if let Some(v) = want
                && let Some(e) = i.propose(Proposal::Video(v), &cfg, frame)
            {
                events.push(e);
            }
        }
        let mut changed = false;
        for e in events {
            match e {
                Event::Port(p) => {
                    self.shared
                        .notice(format!("joystick → port {} (the program reads it)", p + 1));
                    changed = true;
                }
                Event::Propose(_) => {}
            }
        }
        if changed || self.ident.as_ref().is_some_and(|i| i.mem.port.is_some()) {
            self.remember();
        }
    }

    /// Store what the session learned (file only written when it changed).
    fn remember(&mut self) {
        let Some(i) = &mut self.ident else {
            return;
        };
        i.mem.name = i.medium.name.clone();
        let key = i.medium.fingerprint.clone();
        let old = self.media_store.media.get(&key);
        if old == Some(&i.mem) || (old.is_none() && i.mem.is_empty()) {
            return;
        }
        if i.mem.is_empty() {
            self.media_store.media.remove(&key);
        } else {
            self.media_store.media.insert(key, i.mem.clone());
        }
        if let Err(e) = self.media_store.save(&super::detect::Store::path()) {
            self.shared.notice(format!("media.toml: {e}"));
        }
    }

    /// The user answered a proposal: remember it; restarts happen here, device
    /// changes in the GUI (they are its settings).
    fn answer(&mut self, p: super::detect::Proposal, yes: bool) -> Result<(), String> {
        use super::detect::Proposal;
        let Some(i) = &mut self.ident else {
            return Ok(());
        };
        i.answer(p, yes);
        self.remember();
        if !yes {
            return Ok(());
        }
        match p {
            Proposal::TrueDrive => {
                self.set_drive_mode(8, DriveMode::True1541)?;
                self.reopen()
            }
            Proposal::Video(_) => self.reopen(),
            _ => Ok(()),
        }
    }

    /// Start the medium again (after a machine or drive change).
    fn reopen(&mut self) -> Result<(), String> {
        let Some((path, entry)) = self.ident_src.clone() else {
            return Ok(());
        };
        match entry {
            Some(n) => self.open_t64(&path, n),
            None => self.open(&path),
        }
    }

    /// Autostart entry `n` of a T64 archive (injected like a PRG).
    fn open_t64(&mut self, path: &Path, n: usize) -> Result<(), String> {
        self.model_override = None;
        self.sid_override = None;
        self.tune = None;
        let data = std::fs::read(path).map_err(|e| e.to_string())?;
        let t = badline_core::media::t64::T64::parse(&data)?;
        let e = t
            .entries
            .get(n)
            .ok_or(format!("T64 has no entry {}", n + 1))?;
        self.program = Some(e.display_name().trim().to_string());
        self.identify(path, &data, Some(n));
        self.t64 = Some((
            path.to_path_buf(),
            t.entries.iter().map(|e| e.display_name()).collect(),
        ));
        self.shared.message.lock().unwrap().take();
        self.autostart = Some(Autostart {
            file: Some(AutoFile::Prg(e.to_prg())),
            load_cmd: None,
            typing: Vec::new(),
            deadline: AUTOSTART_MAX_CYCLES,
            tape: TapeStage::None,
        });
        self.power_cycle();
        self.c64.bus.input.release_all();
        self.c64.bus.input.restore = false;
        self.update_warp();
        Ok(())
    }

    /// Write the tape to its file (TAP v1).
    fn save_tape(&mut self) -> Result<(), String> {
        let path = self.tape_path.clone().ok_or("tape has no file")?;
        let tap = self.c64.tape_image().ok_or("no tape")?;
        std::fs::write(&path, tap.to_bytes())
            .map_err(|e| format!("{}: {e}", super::show_path(&path)))?;
        self.c64.bus.tape.modified = false;
        self.shared
            .notice(format!("tape saved: {}", super::show_path(&path)));
        Ok(())
    }

    /// Advance a running autostart (called between chunks).
    fn step_autostart(&mut self) {
        let Some(a) = &mut self.autostart else {
            return;
        };
        let m = &mut self.c64;
        if !a.typing.is_empty() {
            let n = m.queue_keys(&a.typing);
            a.typing.drain(..n);
            return;
        }
        let mut listed = false;
        let result: Result<bool, String> = (|| {
            if m.cpu.cycles > a.deadline {
                return Err("autostart timed out".into());
            }
            // Tape: PLAY at the KERNAL prompt, then warp until the program runs (turbo
            // loaders never show READY.): the motor stands for 1 s at the end of the
            // tape, or for 20 s with the CPU in RAM (a multi-load game waiting at its
            // title; the KERNAL's FOUND wait alone stops the motor for ~13 s).
            match a.tape {
                TapeStage::WaitPrompt => {
                    if m.screen_contains("PRESS PLAY ON TAPE") {
                        m.tape_press(badline_core::c64::datasette::Button::Play);
                        a.tape = TapeStage::Loading(None);
                    }
                    return Ok(false);
                }
                TapeStage::Loading(since) => {
                    if m.bus.tape.motor_running() {
                        a.tape = TapeStage::Loading(None);
                        return Ok(false);
                    }
                    let t0 = since.unwrap_or(m.cpu.cycles);
                    a.tape = TapeStage::Loading(Some(t0));
                    let off = (m.cpu.cycles - t0) as f64 / m.clock_hz() as f64;
                    // A plain KERNAL tape ends at READY. below the LOAD line: RUN.
                    if basic_idle(m) && m.bus.ram[0xC6] == 0 && off > 0.5 {
                        let screen = m.screen_text();
                        if let Some(i) = screen.iter().rposition(|l| l.trim_end() == "LOAD") {
                            let after = &screen[i + 1..];
                            if after.iter().any(|l| l.starts_with("READY.")) {
                                if let Some(err) = after.iter().find(|l| l.starts_with('?')) {
                                    return Err(err.trim().to_string());
                                }
                                a.load_cmd = None;
                                a.typing = ascii_to_petscii("RUN\r");
                                return Ok(true);
                            }
                        }
                    }
                    let pc = m.cpu.pc;
                    let in_ram = pc < 0xA000 || (0xC000..0xD000).contains(&pc);
                    if (m.bus.tape.at_end() && off > 1.0) || (in_ram && off > 20.0) {
                        a.load_cmd = None;
                        return Ok(true);
                    }
                    return Ok(false);
                }
                TapeStage::None => {}
            }
            // Only look at the screen once BASIC idles (keyboard buffer empty).
            if m.bus.ram[0xC6] != 0 || !m.screen_contains("READY.") {
                return Ok(false);
            }
            if let Some(cmd) = &a.load_cmd {
                // LOAD finished when a READY. follows the LOAD line.
                let screen = m.screen_text();
                let Some(i) = screen.iter().rposition(|l| l.starts_with(cmd.as_str())) else {
                    return Ok(false);
                };
                let after = &screen[i + 1..];
                if !after.iter().any(|l| l.starts_with("READY.")) {
                    return Ok(false);
                }
                if let Some(err) = after.iter().find(|l| l.starts_with('?')) {
                    return Err(err.trim().to_string());
                }
                a.load_cmd = None;
                a.typing = ascii_to_petscii("RUN\r");
                return Ok(true);
            }
            match a.file.take() {
                Some(AutoFile::Prg(data)) => {
                    let (start, _) = m.load_prg(&data)?;
                    let cmd = if start == 0x0801 {
                        "RUN\r".to_string()
                    } else {
                        format!("SYS{start}\r")
                    };
                    a.typing = ascii_to_petscii(&cmd);
                    Ok(true)
                }
                Some(f @ (AutoFile::Disk(_) | AutoFile::Storage(_))) => {
                    match f {
                        AutoFile::Disk(disk) => {
                            m.attach_disk(8, Some(disk));
                        }
                        AutoFile::Storage(s) => {
                            if let Some(v) = m.vdrive_mut(8) {
                                v.dos.storage = s;
                            }
                        }
                        _ => unreachable!(),
                    }
                    listed = true;
                    let cmd = "LOAD\"*\",8,1".to_string();
                    a.typing = ascii_to_petscii(&format!("{cmd}\r"));
                    a.load_cmd = Some(cmd);
                    Ok(false)
                }
                Some(AutoFile::Sid(tune, song)) => {
                    m.start_sid_tune(&tune, song)?;
                    Ok(true)
                }
                Some(AutoFile::Tape(tap)) => {
                    m.insert_tape(Some(&tap));
                    a.typing = ascii_to_petscii("LOAD\r");
                    a.tape = TapeStage::WaitPrompt;
                    Ok(false)
                }
                None => Ok(true),
            }
        })();
        if listed {
            self.list(8);
        }
        let finish = match result {
            Ok(done) => done,
            Err(e) => {
                self.shared.notice(format!("autostart: {e}"));
                true
            }
        };
        if finish {
            // Typing the final RUN still happens via `typing`; warp ends now.
            let typing = std::mem::take(&mut self.autostart.as_mut().unwrap().typing);
            self.autostart = None;
            self.c64.queue_keys(&typing);
            self.c64.bus.input.matrix = self.keys.0;
            self.c64.bus.input.restore = self.keys.1;
            self.update_warp();
        }
    }
}

/// BASIC's editor waits for a key (PC in the KERNAL GETIN loop).
/// Absolute form of a media path (states are loaded from any working folder).
fn abs(p: &Option<PathBuf>) -> Option<PathBuf> {
    p.as_ref()
        .map(|p| std::path::absolute(p).unwrap_or_else(|_| p.clone()))
}

fn basic_idle(m: &C64) -> bool {
    (0xE5CD..=0xE5D6).contains(&m.cpu.pc)
}

/// PETSCII keystrokes for `LOAD"<name>",…` – the name goes in raw, so names with
/// shifted or odd characters load exactly.
fn name_typing(cmd: &str, raw: &[u8]) -> Vec<u8> {
    let q = cmd.find('"').unwrap_or(0) + 1;
    let end = cmd.rfind('"').unwrap_or(cmd.len());
    let mut out = ascii_to_petscii(&cmd[..q]);
    out.extend_from_slice(raw);
    out.extend(ascii_to_petscii(&cmd[end..]));
    out
}

fn image_listing(img: &badline_core::vdrive::fs::Image) -> Listing {
    let h = img.header();
    let title = format!(
        "{} {}",
        petscii_display(&h[..16]).trim_end(),
        petscii_display(&h[18..23])
    );
    Listing {
        title,
        header: Some([&h[..16], &h[18..23]].concat()),
        entries: img
            .entries()
            .iter()
            .map(|e| DirEntry {
                blocks: e.blocks,
                raw: e.name.clone(),
                name: petscii_display(&e.name),
                kind: format!(
                    "{}{}{}",
                    if e.closed() { "" } else { "*" },
                    file_kind(e.ftype()),
                    if e.locked() { "<" } else { "" }
                ),
            })
            .collect(),
        free: Some(img.blocks_free()),
        note: None,
    }
}

fn file_kind(t: u8) -> &'static str {
    ["DEL", "SEQ", "PRG", "USR", "REL"]
        .get(t as usize)
        .copied()
        .unwrap_or("???")
}

/// Screen code the C64 shows for a PETSCII byte printed in quote mode (LIST of a
/// directory): control codes appear reversed.
pub fn petscii_screen(b: u8) -> u8 {
    match b {
        0x00..=0x1F => b | 0x80,
        0x20..=0x3F => b,
        0x40..=0x5F => b - 0x40,
        0x60..=0x7F => b - 0x20,
        0x80..=0x9F => b + 0x40,
        0xA0..=0xBF => b - 0x40,
        0xC0..=0xFE => b - 0x80,
        0xFF => 0x5E,
    }
}

fn screen_text(s: &str) -> impl Iterator<Item = u8> + '_ {
    s.bytes().map(|b| petscii_screen(b.to_ascii_uppercase()))
}

/// Header line of a LIST in screen codes: `0 "NAME" ID 2A`, reversed from the
/// first quote like on the C64.
pub fn header_line(h: &[u8]) -> Vec<u8> {
    let mut out: Vec<u8> = screen_text("0 ").collect();
    let mut rev = vec![b'"'];
    rev.extend_from_slice(&h[..16.min(h.len())]);
    rev.extend_from_slice(b"\" ");
    rev.extend_from_slice(h.get(16..).unwrap_or_default());
    out.extend(rev.iter().map(|&b| petscii_screen(b) | 0x80));
    out
}

/// One directory line in screen codes, laid out like the 1541's LIST:
/// blocks, the quoted name (up to its first $A0; the rest of the 16-byte field
/// follows the closing quote, padding as spaces), splat, type, lock.
pub fn list_line(e: &DirEntry) -> Vec<u8> {
    let blocks = e.blocks.to_string();
    let mut out: Vec<u8> = screen_text(&blocks).collect();
    out.extend(std::iter::repeat_n(
        0x20,
        5usize.saturating_sub(blocks.len()).max(1),
    ));
    let mut field = e.raw.clone();
    field.resize(16.max(field.len()), 0xA0);
    let end = field.iter().position(|&b| b == 0xA0).unwrap_or(field.len());
    out.push(0x22);
    out.extend(field[..end].iter().map(|&b| petscii_screen(b)));
    out.push(0x22);
    out.extend(
        field[end..]
            .iter()
            .map(|&b| if b == 0xA0 { 0x20 } else { petscii_screen(b) }),
    );
    let splat = e.kind.starts_with('*');
    let lock = e.kind.ends_with('<');
    let kind = e.kind.trim_start_matches('*').trim_end_matches('<');
    out.push(if splat { 0x2A } else { 0x20 });
    out.extend(screen_text(kind));
    if lock {
        out.push(0x3C);
    }
    out
}

/// `664 BLOCKS FREE.` in screen codes.
pub fn free_line(n: u16) -> Vec<u8> {
    screen_text(&format!("{n} BLOCKS FREE.")).collect()
}

/// PETSCII (uppercase/graphics set) → readable text; $A0 padding becomes a space.
pub fn petscii_name(raw: &[u8]) -> String {
    raw.iter()
        .map(|&b| match b {
            0x20..=0x5F => b as char,
            0xC1..=0xDA => (b - 0x80) as char,
            0xA0 => ' ',
            _ => '?',
        })
        .collect()
}

/// PETSCII graphics $A0-$BF as the C64 shows them in its start-up (upper case /
/// graphics) set; $E0-$FE repeat them.
const PETSCII_A0: [char; 32] = [
    ' ',
    '▌',
    '▄',
    '▔',
    '▁',
    '▏',
    '▒',
    '▕',
    '\u{1FB8F}',
    '◤',
    '\u{1FB87}',
    '├',
    '▗',
    '└',
    '┐',
    '▂',
    '┌',
    '┴',
    '┬',
    '┤',
    '▎',
    '▍',
    '\u{1FB88}',
    '\u{1FB82}',
    '\u{1FB83}',
    '▃',
    '\u{1FB7F}',
    '▖',
    '▝',
    '┘',
    '▘',
    '▚',
];
/// PETSCII $C0-$DF (= $60-$7F) in the upper case / graphics set.
const PETSCII_C0: [char; 32] = [
    '─',
    '♠',
    '│',
    '\u{1FB78}',
    '\u{1FB77}',
    '\u{1FB76}',
    '\u{1FB7A}',
    '\u{1FB71}',
    '\u{1FB74}',
    '╮',
    '╰',
    '╯',
    '\u{1FB7C}',
    '╲',
    '╱',
    '\u{1FB7D}',
    '\u{1FB7E}',
    '●',
    '\u{1FB7B}',
    '♥',
    '\u{1FB70}',
    '╭',
    '╳',
    '○',
    '♣',
    '\u{1FB75}',
    '♦',
    '┼',
    '\u{1FB8C}',
    '│',
    'π',
    '◥',
];

/// PETSCII → text as a directory listing shows it on the C64 (upper case /
/// graphics set, with the graphics characters as Unicode – the menu font has
/// them all). Control codes, which LIST shows reversed, become `·`.
pub fn petscii_display(raw: &[u8]) -> String {
    raw.iter()
        .map(|&b| match b {
            0x5C => '£',
            0x5E => '↑',
            0x5F => '←',
            0x20..=0x5F => b as char,
            0x60..=0x7F => PETSCII_C0[b as usize - 0x60],
            0xA0..=0xBF => PETSCII_A0[b as usize - 0xA0],
            0xC0..=0xDF => PETSCII_C0[b as usize - 0xC0],
            0xE0..=0xFE => PETSCII_A0[b as usize - 0xE0],
            0xFF => 'π',
            _ => '·',
        })
        .collect()
}

enum AutoFile {
    Prg(Vec<u8>),
    Disk(Disk),
    Storage(Storage),
    Sid(badline_core::c64::psid::SidTune, u16),
    Tape(badline_core::media::tap::Tap),
}

/// Tape autostart progress.
#[derive(Clone, Copy, PartialEq)]
enum TapeStage {
    None,
    /// `LOAD` typed, waiting for PRESS PLAY ON TAPE.
    WaitPrompt,
    /// PLAY pressed; cycle since which the motor stands.
    Loading(Option<u64>),
}

struct Autostart {
    file: Option<AutoFile>,
    /// The LOAD command typed, while waiting for the load to finish.
    load_cmd: Option<String>,
    /// PETSCII still to feed into the keyboard buffer.
    typing: Vec<u8>,
    /// Give up at this cycle count.
    deadline: u64,
    tape: TapeStage,
}

fn latency_samples(rate: u32) -> usize {
    (rate as f64 * AUDIO_LATENCY.as_secs_f64()) as usize
}

/// Every n-th frame runs under the detection probe (#132).
const DETECT_EVERY: u64 = 8;

/// Start the emulation thread.
pub fn spawn(
    setup: Setup,
    shared: Arc<Shared>,
    file: Option<PathBuf>,
) -> (Sender<Cmd>, std::thread::JoinHandle<()>) {
    let (tx, rx) = std::sync::mpsc::channel();
    let fresh = file.is_none();
    if let Some(f) = file {
        let _ = tx.send(Cmd::Open(f));
    }
    let handle = std::thread::Builder::new()
        .name("emulation".into())
        .spawn(move || {
            let mut emu = Emu::new(setup, shared);
            if fresh {
                emu.resume();
            }
            emu.run(rx)
        })
        .expect("spawn emulation thread");
    (tx, handle)
}

/// Recent peak of the frame-end cost (s): jumps up at once, decays over ~2 s, capped
/// at 8 ms so a single stall can't pull the whole schedule forward.
#[derive(Default)]
struct EndCost(f64);

impl EndCost {
    const DECAY: f64 = 0.99;
    const MAX: f64 = 0.008;

    fn add(&mut self, dt: f64) {
        self.0 = (self.0 * Self::DECAY).max(dt.clamp(0.0, Self::MAX));
    }

    fn get(&self) -> f64 {
        self.0
    }
}

/// "1 frame" / "2 frames" / "off".
pub fn frames_text(n: u32) -> String {
    match n {
        0 => "off".into(),
        1 => "1 frame".into(),
        n => format!("{n} frames"),
    }
}

/// The extra SID chips of a setup: the second SID, its model defaulting to `first`.
fn extra_sids(setup: &Setup, first: SidModel) -> Vec<(u16, SidModel)> {
    setup
        .sid2
        .map(|(a, m)| (a, m.unwrap_or(first)))
        .into_iter()
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn end_cost_follows_peaks_and_decays() {
        let mut c = EndCost::default();
        c.add(0.003);
        assert_eq!(c.get(), 0.003);
        c.add(0.001);
        assert!(c.get() > 0.0029, "a peak holds a while");
        for _ in 0..500 {
            c.add(0.001);
        }
        assert!((c.get() - 0.001).abs() < 1e-9, "decays to the current cost");
        c.add(1.0);
        assert_eq!(c.get(), EndCost::MAX, "stalls are capped");
    }

    #[test]
    fn petscii_names_and_load_typing() {
        assert_eq!(petscii_name(b"HELLO WORLD"), "HELLO WORLD");
        assert_eq!(petscii_name(&[0xC1, 0x42, 0xA0, 0x05]), "AB ?");
        // LIST layout in screen codes
        let e = DirEntry {
            blocks: 103,
            raw: b"GAME\xa0\xa0X".to_vec(),
            name: String::new(),
            kind: "*PRG<".into(),
        };
        let line = list_line(&e);
        assert_eq!(line.len(), 5 + 18 + 5);
        assert_eq!(&line[..6], &[0x31, 0x30, 0x33, 0x20, 0x20, 0x22]);
        assert_eq!(&line[6..11], &[0x07, 0x01, 0x0D, 0x05, 0x22]);
        assert_eq!(line[13], 0x18, "bytes after the first $A0 follow the quote");
        assert_eq!(&line[23..], &[0x2A, 0x10, 0x12, 0x07, 0x3C]);
        assert_eq!(petscii_screen(0xB0), 0x70);
        assert_eq!(petscii_screen(0xC1), 0x41);
        assert_eq!(petscii_screen(0x12), 0x92, "RVS ON shows as reversed R");
        assert_eq!(
            header_line(b"DISK\xa0\xa0\xa0\xa0\xa0\xa0\xa0\xa0\xa0\xa0\xa0\xa0AB\xa02A")[2],
            0xA2
        );
        assert_eq!(free_line(664)[..3], [0x36, 0x36, 0x34]);
        assert_eq!(
            petscii_display(&[0x41, 0xC1, 0xA0, 0xB0, 0xC0, 0xAE, 0x5C, 0x12, 0xFF]),
            "A♠ ┌─┐£·π"
        );
        // The raw name sits between the quotes untouched.
        let t = name_typing("LOAD\"A?B\",8,1", &[0x41, 0xC1, 0x42]);
        assert_eq!(&t[..5], &ascii_to_petscii("LOAD\"")[..]);
        assert_eq!(&t[5..8], &[0x41, 0xC1, 0x42]);
        assert_eq!(&t[8..], &ascii_to_petscii("\",8,1")[..]);
    }
}

/// The drives whose real disk (Greaseweazle) an MCP request takes away: another disk
/// or none in that drive, the drive removed, a power-on or a loaded state (both
/// replace the machine).
fn mcp_drops_real_disk(body: &str) -> Vec<u8> {
    use serde_json::Value;
    let Ok(v) = serde_json::from_str::<Value>(body) else {
        return Vec::new();
    };
    if v.get("method").and_then(Value::as_str) != Some("tools/call") {
        return Vec::new();
    }
    let p = &v["params"];
    let a = &p["arguments"];
    let flag = |k: &str| a.get(k).and_then(Value::as_bool) == Some(true);
    let device = a
        .get("device")
        .and_then(Value::as_u64)
        .map_or(8, |d| d.clamp(8, 9) as u8);
    let path = a.get("path").and_then(Value::as_str);
    match p.get("name").and_then(Value::as_str) {
        Some("disk")
            if flag("eject")
                || flag("remove_drive")
                || flag("vdrive")
                || path.is_some_and(|p| p != "gw") =>
        {
            vec![device]
        }
        Some("load_file")
            if path.is_some_and(|p| {
                let p = p.to_ascii_lowercase();
                [".d64", ".g64", ".p64", ".scp", ".nib", ".nbz"]
                    .iter()
                    .any(|e| p.ends_with(e))
            }) =>
        {
            vec![device]
        }
        Some("machine_reset") if flag("power_on") => {
            vec![8, 9]
        }
        Some("state") if a.get("action").and_then(Value::as_str) == Some("load") => vec![8, 9],
        _ => Vec::new(),
    }
}

/// The image file an MCP `disk`/`load_file` call puts into a drive (not the real
/// disk or a blank one).
fn mcp_disk_path(body: &str) -> Option<PathBuf> {
    let v = serde_json::from_str::<serde_json::Value>(body).ok()?;
    let p = v["params"]["arguments"]["path"].as_str()?;
    (p != "gw" && p != "blank").then(|| PathBuf::from(p))
}

#[cfg(test)]
mod mcp_real_disk_tests {
    use super::mcp_drops_real_disk as drops;

    fn call(name: &str, args: &str) -> String {
        format!(
            r#"{{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{{"name":"{name}","arguments":{args}}}}}"#
        )
    }

    #[test]
    fn other_disks_and_new_machines_end_the_real_disk() {
        assert_eq!(drops(&call("disk", r#"{"eject":true}"#)), [8]);
        assert_eq!(drops(&call("disk", r#"{"device":9,"path":"x.d64"}"#)), [9]);
        assert_eq!(drops(&call("load_file", r#"{"path":"A.G64"}"#)), [8]);
        assert_eq!(
            drops(&call("machine_reset", r#"{"power_on":true}"#)),
            [8, 9]
        );
        assert!(drops(&call("machine_reset", r#"{"boot":true}"#)).is_empty());
        assert_eq!(
            drops(&call("state", r#"{"action":"load","slot":"a"}"#)),
            [8, 9]
        );
        assert!(drops(&call("disk", r#"{"path":"gw"}"#)).is_empty());
        assert!(drops(&call("disk", "{}")).is_empty());
        assert!(drops(&call("load_file", r#"{"path":"x.prg"}"#)).is_empty());
        assert!(drops(&call("machine_reset", r#"{"power_on":false}"#)).is_empty());
        assert!(drops(&call("state", r#"{"action":"save","slot":"a"}"#)).is_empty());
    }
}
