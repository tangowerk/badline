//! Emulation thread: owns the C64 and the audio stream, runs at PAL speed on the wall
//! clock (or unthrottled in warp), publishes finished frames for the render thread.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use badline_core::PAL_CPU_HZ;
use badline_core::c64::C64;
use badline_core::c64::kernal::ascii_to_petscii;
use badline_core::c64::roms::Roms;
use badline_core::c64::vic::{FB_HEIGHT, FB_WIDTH};
use badline_core::drive::DosRom;

use super::pacing::RateControl;
use super::sound::Audio;

/// Audio latency target (KC: ~20 ms).
pub const AUDIO_LATENCY: Duration = Duration::from_millis(20);
/// Cycles per paced chunk (~1 ms): input latency and pacing granularity.
const CHUNK: u64 = 985;
/// Falling this far behind the wall clock re-bases the schedule instead of racing.
const MAX_LAG: Duration = Duration::from_millis(100);
/// Frames published at most this often in warp.
const WARP_FRAME_INTERVAL: Duration = Duration::from_millis(15);
/// Frames kept for the render thread (blending needs two around the display time).
const KEEP_FRAMES: usize = 4;

/// A finished VIC-II frame (raw 504×312 color indices).
pub struct Frame {
    pub seq: u64,
    /// Completion time relative to [`Shared::epoch`] (wall clock).
    pub at: Duration,
    pub pixels: Box<[u8]>,
}

/// State shared between the emulation and render threads.
pub struct Shared {
    pub epoch: Instant,
    pub frames: Mutex<VecDeque<Arc<Frame>>>,
    pub warp: AtomicBool,
    /// Emulation speed in ‰ of PAL realtime (updated twice a second).
    pub speed: AtomicU32,
    /// Last error or notice for the title bar.
    pub message: Mutex<Option<String>>,
}

impl Shared {
    pub fn new() -> Self {
        Shared {
            epoch: Instant::now(),
            frames: Mutex::new(VecDeque::new()),
            warp: AtomicBool::new(false),
            speed: AtomicU32::new(0),
            message: Mutex::new(None),
        }
    }

    fn notice(&self, msg: String) {
        eprintln!("{msg}");
        *self.message.lock().unwrap() = Some(msg);
    }
}

impl Default for Shared {
    fn default() -> Self {
        Self::new()
    }
}

pub enum Cmd {
    /// Keyboard matrix (`[col]` = row bits) and RESTORE.
    Keys([u8; 8], bool),
    /// Autostart a file (hard reset, then load/run it).
    Open(PathBuf),
    /// Reset button (RAM kept).
    Reset,
    /// Power cycle.
    HardReset,
    Warp(bool),
    Quit,
}

pub struct Emu {
    c64: C64,
    roms: Roms,
    dos: Option<DosRom>,
    audio: Audio,
    rc: RateControl,
    rate: u32,
    shared: Arc<Shared>,
    /// Pacing schedule: wall time `base_t` corresponds to cycle `base_cycles`.
    base_t: Instant,
    base_cycles: u64,
    /// Effective warp (user's F10 or a running autostart).
    warp: bool,
    user_warp: bool,
    autostart: Option<Autostart>,
    seen_frame: u64,
    seq: u64,
    published_at: Duration,
    last_sample: f32,
    keys: ([u8; 8], bool),
}

impl Emu {
    pub fn new(roms: Roms, dos: Option<DosRom>, shared: Arc<Shared>) -> Emu {
        let latency = latency_samples(super::sound::PREFERRED_RATE);
        let audio = Audio::open(latency);
        let rate = audio.rate;
        let target = latency_samples(rate);
        let c64 = machine(&roms, &dos, rate);
        let mut emu = Emu {
            c64,
            roms,
            dos,
            rc: RateControl::new(rate, target),
            audio,
            rate,
            shared,
            base_t: Instant::now(),
            base_cycles: 0,
            warp: false,
            user_warp: false,
            autostart: None,
            seen_frame: 0,
            seq: 0,
            published_at: Duration::ZERO,
            last_sample: 0.0,
            keys: ([0; 8], false),
        };
        emu.rebase();
        emu
    }

    /// Run until `Cmd::Quit` or the sender is gone.
    pub fn run(mut self, rx: Receiver<Cmd>) {
        self.run_loop(&rx);
    }

    fn run_loop(&mut self, rx: &Receiver<Cmd>) {
        // BADLINE_GUI_STATS=1: speed, audio fill, rate and device underruns (they also
        // count while warp/autostart mutes the SID) twice a second on stderr.
        let stats = std::env::var_os("BADLINE_GUI_STATS").is_some();
        let mut stat_t = Instant::now();
        let mut stat_cycles = self.c64.cpu.cycles;
        loop {
            loop {
                match rx.try_recv() {
                    Ok(Cmd::Quit) => return,
                    Ok(cmd) => self.handle(cmd),
                    Err(std::sync::mpsc::TryRecvError::Empty) => break,
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => return,
                }
            }
            if !self.warp {
                let ahead = (self.c64.cpu.cycles - self.base_cycles) as f64 / PAL_CPU_HZ;
                let due = self.base_t + Duration::from_secs_f64(ahead);
                let now = Instant::now();
                if now < due {
                    // Sleep until due, but wake for input at once.
                    match rx.recv_timeout((due - now).min(Duration::from_millis(2))) {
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
            self.run_chunk(if self.warp { u64::MAX } else { CHUNK });
            self.step_autostart();
            let dt = stat_t.elapsed();
            if dt >= Duration::from_millis(500) {
                let cycles = self.c64.cpu.cycles - stat_cycles;
                let permille = cycles as f64 / PAL_CPU_HZ / dt.as_secs_f64() * 1000.0;
                self.shared.speed.store(permille as u32, Ordering::Relaxed);
                if stats {
                    eprintln!(
                        "speed {:.1} % fill {} rate {} underruns {}",
                        permille / 10.0,
                        self.audio.fill(),
                        self.rate,
                        self.audio.underruns()
                    );
                }
                (stat_t, stat_cycles) = (Instant::now(), self.c64.cpu.cycles);
            }
        }
    }

    /// Run up to `max` cycles, stopping early at the end of a frame.
    fn run_chunk(&mut self, max: u64) {
        let frame = self.c64.bus.vic.frame;
        let mut n = 0;
        while n < max && self.c64.bus.vic.frame == frame {
            self.c64.tick();
            n += 1;
        }
        self.c64.sync_drives();
        if !self.warp {
            let samples = self.c64.take_audio();
            if let Some(&s) = samples.last() {
                self.last_sample = s;
            }
            self.audio.push(&samples);
            if self.audio.has_device() {
                let mut fill = self.audio.fill();
                let target = self.rc.target as usize;
                if fill > 3 * target {
                    self.audio.trim(target);
                    self.rc.reset();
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
            // In warp the display can't show more than its refresh rate anyway.
            let since = self
                .shared
                .epoch
                .elapsed()
                .saturating_sub(self.published_at);
            if !self.warp || since >= WARP_FRAME_INTERVAL {
                self.publish();
            }
        }
    }

    fn publish(&mut self) {
        self.seq += 1;
        self.published_at = self.shared.epoch.elapsed();
        let frame = Arc::new(Frame {
            seq: self.seq,
            at: self.shared.epoch.elapsed(),
            pixels: self.c64.bus.vic.last_frame[..].into(),
        });
        let mut q = self.shared.frames.lock().unwrap();
        q.push_back(frame);
        while q.len() > KEEP_FRAMES {
            q.pop_front();
        }
    }

    /// Restart the pacing schedule from now, with a refilled audio buffer.
    fn rebase(&mut self) {
        self.base_t = Instant::now();
        self.base_cycles = self.c64.cpu.cycles;
        self.rc.reset();
        self.audio
            .refill(latency_samples(self.audio.rate), self.last_sample);
    }

    fn handle(&mut self, cmd: Cmd) {
        match cmd {
            Cmd::Keys(matrix, restore) => {
                self.keys = (matrix, restore);
                // An autostart types into the keyboard buffer; held keys wait.
                if self.autostart.is_none() {
                    self.c64.bus.input.matrix = matrix;
                    self.c64.bus.input.restore = restore;
                }
            }
            Cmd::Open(path) => {
                if let Err(e) = self.open(&path) {
                    self.shared.notice(format!("{}: {e}", path.display()));
                }
            }
            Cmd::Reset => self.c64.reset(),
            Cmd::HardReset => {
                self.autostart = None;
                self.power_cycle();
                self.update_warp();
                self.rebase();
            }
            Cmd::Warp(on) => {
                self.user_warp = on;
                self.update_warp();
            }
            Cmd::Quit => {}
        }
    }

    /// Warp = the user's choice or a running autostart. Audio is off while warping.
    fn update_warp(&mut self) {
        let on = self.user_warp || self.autostart.is_some();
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

    fn power_cycle(&mut self) {
        self.c64 = machine(&self.roms, &self.dos, self.audio.rate);
        self.rate = self.audio.rate;
        if self.autostart.is_none() {
            self.c64.bus.input.matrix = self.keys.0;
            self.c64.bus.input.restore = self.keys.1;
        }
        if self.warp {
            self.c64.set_audio_rate(0);
        }
        self.seen_frame = 0;
    }

    /// Autostart: power cycle, then (in warp, the picture keeps running) boot to
    /// READY, load and run the file – see [`Emu::step_autostart`].
    fn open(&mut self, path: &Path) -> Result<(), String> {
        let data = std::fs::read(path).map_err(|e| e.to_string())?;
        let ext = path
            .extension()
            .map(|e| e.to_string_lossy().to_ascii_lowercase())
            .unwrap_or_default();
        let file = match ext.as_str() {
            "prg" => AutoFile::Prg(data),
            "d64" | "g64" | "scp" | "p64" => {
                if self.dos.is_none() {
                    return Err("no 1541 DOS ROM – run `badline roms fetch`".into());
                }
                AutoFile::Disk(badline_core::media::Disk::from_image(&data)?)
            }
            "sid" => AutoFile::Sid(badline_core::c64::psid::SidTune::parse(&data)?),
            e => return Err(format!("unknown file type .{e}")),
        };
        self.shared.message.lock().unwrap().take();
        self.autostart = Some(Autostart {
            file: Some(file),
            load_cmd: None,
            typing: Vec::new(),
        });
        self.power_cycle();
        self.c64.bus.input.release_all();
        self.c64.bus.input.restore = false;
        self.update_warp();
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
        let result: Result<bool, String> = (|| {
            if m.cpu.cycles > AUTOSTART_MAX_CYCLES {
                return Err("autostart timed out".into());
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
                Some(AutoFile::Disk(disk)) => {
                    m.attach_disk(8, Some(disk));
                    let cmd = "LOAD\"*\",8,1".to_string();
                    a.typing = ascii_to_petscii(&format!("{cmd}\r"));
                    a.load_cmd = Some(cmd);
                    Ok(false)
                }
                Some(AutoFile::Sid(tune)) => {
                    m.start_sid_tune(&tune, 0)?;
                    Ok(true)
                }
                None => Ok(true),
            }
        })();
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

/// Give up an autostart after this many cycles since power-on (~10 min PAL).
const AUTOSTART_MAX_CYCLES: u64 = 600_000_000;

enum AutoFile {
    Prg(Vec<u8>),
    Disk(badline_core::media::Disk),
    Sid(badline_core::c64::psid::SidTune),
}

struct Autostart {
    file: Option<AutoFile>,
    /// The LOAD command typed, while waiting for the load to finish.
    load_cmd: Option<String>,
    /// PETSCII still to feed into the keyboard buffer.
    typing: Vec<u8>,
}

fn latency_samples(rate: u32) -> usize {
    (rate as f64 * AUDIO_LATENCY.as_secs_f64()) as usize
}

fn machine(roms: &Roms, dos: &Option<DosRom>, rate: u32) -> C64 {
    let mut m = C64::new(roms.clone());
    if let Some(dos) = dos {
        // True 1541 on #8 with realistic mechanics (MechConfig::default()).
        m.set_drive(8, Some(dos.clone()));
    }
    m.set_audio_rate(rate);
    m
}

/// Frame buffer geometry re-exported for the renderer.
pub const FRAME_W: usize = FB_WIDTH;
pub const FRAME_H: usize = FB_HEIGHT;

/// Start the emulation thread.
pub fn spawn(
    roms: Roms,
    dos: Option<DosRom>,
    shared: Arc<Shared>,
    file: Option<PathBuf>,
) -> (Sender<Cmd>, std::thread::JoinHandle<()>) {
    let (tx, rx) = std::sync::mpsc::channel();
    if let Some(f) = file {
        let _ = tx.send(Cmd::Open(f));
    }
    let handle = std::thread::Builder::new()
        .name("emulation".into())
        .spawn(move || Emu::new(roms, dos, shared).run(rx))
        .expect("spawn emulation thread");
    (tx, handle)
}
