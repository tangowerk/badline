//! Desktop frontend (feature `gui`): winit window, wgpu presentation, egui overlay,
//! cpal audio, gilrs gamepads, TOML config.
//!
//! Threads: the emulation thread ([`emu`]) runs the C64 at PAL speed and publishes
//! frames and a status snapshot; the main thread runs the winit event loop, renders
//! per VSync (picture + egui) and forwards input. Which frame each refresh shows and
//! how fast the emulation runs is decided by the display sync ([`sync`],
//! [`crate::timing`]): VSync lock, VRR, or blending by time as the fallback.

pub mod autoahead;
pub mod autowarp;
pub mod config;
pub mod crt;
pub mod desktop;
pub mod detect;
pub mod display;
pub mod eggs;
pub mod emu;
pub mod feedback;
pub mod geometry;
pub mod hitbox;
pub mod hotkeys;
pub mod inspector;
pub mod interlace;
pub mod jukebox;
pub mod keymap;
pub mod layerfx;
pub mod mouse;
pub mod padmap;
pub mod pads;
pub mod pen;
pub mod presented;
pub mod report;
pub mod rewind;
pub mod setup;
pub mod smartcrop;
pub mod sound;
pub mod spectrum;
pub mod states;
pub mod states_page;
pub mod sync;
pub mod syscheck;
pub mod system;
pub mod theme;
pub mod ui;
pub mod video;
pub mod visuals;
pub mod wintimer;

use std::path::PathBuf;
use std::sync::Arc;

/// Demo/kiosk mode (`--demo`): set once at start.
pub static DEMO: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub fn demo() -> bool {
    DEMO.load(std::sync::atomic::Ordering::Relaxed)
}

/// A path as the UI shows it: the home folder as `~` (screenshots and recordings
/// should not show the user's name).
pub fn show_path(p: &std::path::Path) -> String {
    if let Some(home) = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"))
        && let Ok(rest) = p.strip_prefix(&home)
    {
        let rest = rest.display().to_string();
        return if rest.is_empty() {
            "~".into()
        } else {
            format!("~{}{rest}", std::path::MAIN_SEPARATOR)
        };
    }
    p.display().to_string()
}
use std::sync::atomic::Ordering;
use std::sync::mpsc::{Receiver, Sender};
use std::time::{Duration, Instant};

use egui_winit::winit;
use winit::application::ApplicationHandler;
use winit::event::{DeviceEvent, DeviceId, ElementState, KeyEvent, MouseButton, WindowEvent};
use winit::event_loop::{ActiveEventLoop, EventLoop};
use winit::keyboard::{Key, KeyCode, ModifiersState, PhysicalKey};
use winit::window::{CursorGrabMode, CursorIcon, Fullscreen, Window, WindowId};

use crate::roms;
use config::Config;
use emu::{Cmd, Shared};
use hotkeys::Hot;
use keymap::Keyboard;
use ui::{Action, RomAction, RomDialog, Ui, View};

/// Display time behind the newest frame: one PAL frame, so there is a newer frame to
/// blend towards.
/// Strategy failures in one session before the display setup is suggested.
const TROUBLE_FAILURES: u32 = 2;
const BLEND_DELAY: Duration = Duration::from_micros(19_950);
/// How long a notice stays in the status line.
const MESSAGE_TIME: Duration = Duration::from_secs(8);

/// Display environment signature: monitor name, size, refresh (mHz), fullscreen.
/// Monitor name, size, winit refresh (mHz), fullscreen, compositor's live mode.
type EnvSig = (
    Option<String>,
    (u32, u32),
    Option<u32>,
    bool,
    Option<(u32, Option<bool>)>,
);
/// How often the compositor's live mode is polled.
const LIVE_MODE_EVERY: Duration = Duration::from_secs(2);
/// M20: a paused machine gives its display mode back after this long.
const MODE_PAUSE_RESTORE: Duration = Duration::from_secs(5);
/// M20: time to confirm an unlisted mode with any input.
const MODE_CONFIRM: Duration = Duration::from_secs(10);
/// M20: a switched mode must run at its rate this long after the switch.
const MODE_VERIFY: Duration = Duration::from_secs(5);
/// M20: live-mode polls this soon after a switch may still show the old rate.
const MODE_SETTLE: Duration = Duration::from_secs(1);

/// Command-line options; given ones override the config for this session only.
pub struct Options {
    pub file: Option<PathBuf>,
    pub roms: Option<PathBuf>,
    pub crop: Option<String>,
    /// Machine preset (`VicModel::by_name`) for this session.
    pub machine: Option<String>,
    pub no_anti_stutter: bool,
    pub integer_scale: bool,
    /// Serve MCP on the running machine at this address.
    pub mcp: Option<String>,
    /// Serve the VICE binary monitor protocol at this address (#82).
    pub binmon: Option<String>,
    /// Config file instead of the usual one.
    pub config: Option<PathBuf>,
    /// Never write the config file.
    pub no_save_config: bool,
    /// Demo/kiosk mode: no system-check card, start hints or display notices, the
    /// home folder shown as ~ (implies `no_save_config`).
    pub demo: bool,
}

/// Open the window and run until it is closed.
pub fn run(opts: Options) -> Result<(), String> {
    feedback::install_panic_hook();
    // Fine waits for the pacing (Windows rounds them to 15.6 ms otherwise).
    let _timer = wintimer::fine();
    let cfg_path = opts.config.clone().unwrap_or_else(Config::path);
    let (file_cfg, cfg_err) = Config::load(&cfg_path);
    crate::gui::DEMO.store(opts.demo, std::sync::atomic::Ordering::Relaxed);
    if let Some(e) = &cfg_err {
        eprintln!("{e}");
    }
    let mut cfg = file_cfg.clone();
    if let Some(c) = &opts.crop {
        geometry::crop(c, badline_core::c64::vic::VicModel::Mos6569)?;
        cfg.video.crop = c.clone();
    }
    if let Some(m) = &opts.machine {
        let model = badline_core::c64::vic::VicModel::by_name(m)
            .ok_or_else(|| format!("unknown machine preset {m}"))?;
        cfg.machine.vic = model.name().into();
    }
    if opts.no_anti_stutter {
        cfg.video.anti_stutter = false;
    }
    if opts.integer_scale {
        cfg.video.integer_scale = true;
    }
    let shared = Arc::new(Shared::new());
    if let Some(e) = cfg_err {
        shared.notice(e);
    }
    if feedback::tester_mode() {
        let n = feedback::Store::load(&feedback::dir()).crashes().len();
        if n > 0 {
            shared.notice(format!(
                "badline crashed before – the crash report waits in SYSTEM → Feedback ({n})"
            ));
        }
    }
    let event_loop = EventLoop::new().map_err(|e| e.to_string())?;
    quit_signal::install();
    let egui_ctx = egui::Context::default();
    theme::set(&cfg.ui.theme);
    ui::setup(&egui_ctx);
    // System changes left over from a crash: undo them first (M13 S4).
    let system = system::System::new(&config::config_dir()).shared();
    for n in system.lock().unwrap().restore_session() {
        shared.notice(n);
    }
    let mut app = App {
        ui: Ui::new(&cfg),
        inspector: inspector::Inspector::default(),
        eggs: eggs::Eggs::default(),
        session: session_overrides(&opts),
        file_cfg,
        cfg,
        cfg_path,
        opts,
        shared,
        tx: None,
        emu: None,
        rom_dialog: None,
        rom_fetch: None,
        rom_set_fetch: None,
        rom_sets: Vec::new(),
        drive_speeder_pending: false,
        update_job: None,
        update_found: None,
        installed_exe: None,
        restart_exe: None,
        renderer: None,
        egui_ctx,
        egui: None,
        keyboard: Keyboard::default(),
        mods: ModifiersState::empty(),
        rewind_key: None,
        rewind_until: None,
        pad_rewind: false,
        dirty: true,
        pads: pads::Pads::new(),
        pad_names: Vec::new(),
        menu_repeat: ui::menu::PadRepeat::default(),
        joy: [0; 2],
        pad_keys: Vec::new(),
        pad_pots: [[false; 2]; 2],
        auto_port: None,
        auto_medium: None,
        proposal: None,
        auto_devices: None,
        auto_pen: None,
        warp: false,
        presents: 0,
        refresh_hz: None,
        under_base: 0,
        steady_since: Instant::now(),
        grab: None,
        mouse_motion: mouse::Motion::default(),
        mouse_dev: None,
        mouse_buttons: [false; 2],
        mouse_dirty: false,
        cursor: None,
        pen_buttons: [false; 2],
        pen_sent: None,
        pen_icon: false,
        fps: 0.0,
        stat_t: Instant::now(),
        env: None,
        env_check: true,
        was_running: false,
        vrr_slot: None,
        mode_guard: None,
        cur_display: None,
        mode_user: Default::default(),
        mode_confirm: None,
        mode_check: None,
        paused_since: None,
        occluded: false,
        session_guard: None,
        system,
        sys_hinted: Vec::new(),
        sync_label: String::new(),
        telemetry_lines: Vec::new(),
        sync_stats: std::env::var_os("BADLINE_GUI_STATS").is_some(),
        present_log: presented::PresentLog::from_env(),
        setup: None,
        setup_acked: false,
        setup_hinted: false,
        live_mode: (Instant::now(), None),
        last_shown: None,
        env_check_live: true,
        setup_script: setup::script_from_env(),
        setup_since: Instant::now(),
        error: None,
        exit: false,
    };
    if let Some(e) = &app.pads.error {
        eprintln!("{e}");
    }
    app.pad_names = app.pads.names();
    app.app_menu(app.cfg.ui.app_menu);
    app.apply_config();
    app.start_or_ask_roms();
    let result = event_loop.run_app(&mut app).map_err(|e| e.to_string());
    app.shutdown();
    // "Restart now" after an update: the new binary with the same arguments, once
    // the resume state and the config are saved.
    if let Some(exe) = app.restart_exe.take() {
        std::process::Command::new(&exe)
            .args(std::env::args_os().skip(1))
            .spawn()
            .map_err(|e| format!("{}: {e}", exe.display()))?;
    }
    result?;
    app.error.map_or(Ok(()), Err)
}

/// Fields the command line overrode (kept out of the saved config unless changed).
#[derive(Default)]
struct Overrides {
    crop: Option<String>,
    vic: Option<String>,
    anti_stutter: Option<bool>,
    integer: Option<bool>,
}

fn session_overrides(o: &Options) -> Overrides {
    Overrides {
        crop: o.crop.clone(),
        vic: o
            .machine
            .as_deref()
            .and_then(badline_core::c64::vic::VicModel::by_name)
            .map(|m| m.name().to_string()),
        anti_stutter: o.no_anti_stutter.then_some(false),
        integer: o.integer_scale.then_some(true),
    }
}

struct App {
    opts: Options,
    cfg: Config,
    /// The config as loaded (for session-only overrides).
    file_cfg: Config,
    session: Overrides,
    cfg_path: PathBuf,
    shared: Arc<Shared>,
    tx: Option<Sender<Cmd>>,
    emu: Option<std::thread::JoinHandle<()>>,
    rom_dialog: Option<RomDialog>,
    rom_fetch: Option<Receiver<Result<String, String>>>,
    /// Optional ROM sets being downloaded (SYSTEM tab).
    rom_set_fetch: Option<Receiver<Result<String, String>>>,
    /// Optional ROM sets and whether they are in the ROM folder (checked at start
    /// and after a download – not per frame).
    rom_sets: Vec<(roms::RomSet, bool)>,
    /// A speeder waits for its ROM download.
    drive_speeder_pending: bool,
    /// Updater job running in the background (#129).
    update_job: Option<Receiver<UpdateMsg>>,
    /// The release the last check found.
    update_found: Option<crate::update::Update>,
    /// Where an update was installed.
    installed_exe: Option<PathBuf>,
    /// Start this after quitting ("Restart now").
    restart_exe: Option<PathBuf>,
    renderer: Option<video::Renderer>,
    egui_ctx: egui::Context,
    egui: Option<egui_winit::State>,
    ui: Ui,
    /// Inspector panel (#80/#81).
    inspector: inspector::Inspector,
    /// Easter eggs (#146).
    eggs: eggs::Eggs,
    keyboard: Keyboard,
    mods: ModifiersState,
    /// Key held for rewind (#49): its release ends rewinding, whatever modifiers.
    rewind_key: Option<KeyCode>,
    /// Rewind asked for by the `gui` MCP tool runs until then.
    rewind_until: Option<Instant>,
    pad_rewind: bool,
    /// A window event arrived since the last redraw request (paused redraws).
    dirty: bool,
    pads: pads::Pads,
    pad_names: Vec<String>,
    /// Held pad direction in the menu (auto-repeat).
    menu_repeat: ui::menu::PadRepeat,
    joy: [u8; 2],
    /// C64 keys the pads hold (keymap target names, #15).
    pad_keys: Vec<String>,
    /// 2nd/3rd fire per port as last sent.
    pad_pots: [[bool; 2]; 2],
    /// Auto detection (#132): port pad 1 drives for the running medium, the medium's
    /// fingerprint, the waiting proposal, and input settings applied for it (the
    /// values they replaced, restored when the medium changes and on save).
    auto_port: Option<usize>,
    auto_medium: Option<String>,
    proposal: Option<detect::Proposal>,
    auto_devices: Option<[String; 2]>,
    auto_pen: Option<String>,
    warp: bool,
    presents: u32,
    fps: f32,
    stat_t: Instant,
    /// Display refresh rate (updated with the fps counter).
    refresh_hz: Option<f32>,
    /// Display environment last given to the sync: monitor, size, mHz, fullscreen.
    env: Option<EnvSig>,
    /// Check the environment on the next redraw (resize, fullscreen toggle).
    env_check: bool,
    /// The last redraw ran the paced output (not paused/warp).
    was_running: bool,
    /// VRR: the last slot presented (frame, repeat).
    vrr_slot: Option<(u64, u32)>,
    /// Display mode switched for fullscreen (strategy C); dropping it restores.
    mode_guard: Option<display::ModeGuard>,
    /// Display mode switched from the setup "until quit" (also in a window).
    session_guard: Option<display::ModeGuard>,
    /// M20: the display the window is on (last detection).
    cur_display: Option<crate::timing::host::Display>,
    /// M20: monitors whose mode the user changed while we had switched it – badline
    /// leaves them alone for this session.
    mode_user: std::collections::BTreeSet<String>,
    /// M20: an unlisted mode waits for the user's "picture OK" (any input).
    mode_confirm: Option<(Instant, f64)>,
    /// M20: a switch to verify by measurement (since, rate).
    /// Verification of a switched mode: due time, rate, mismatches so far.
    mode_check: Option<(Instant, f64, u32)>,
    /// Paused since (modes go back after a while).
    paused_since: Option<Instant>,
    /// The window is hidden (another workspace, covered – where the platform
    /// reports it): it gives its display mode back.
    occluded: bool,
    /// System changes (M13 S4): journal, desktop backend.
    system: system::SystemRef,
    /// Environments the "system change would help" hint was shown for.
    sys_hinted: Vec<String>,
    /// Strategy and measured rate for the status line.
    sync_label: String,
    /// Display telemetry box lines (refreshed twice a second while on).
    telemetry_lines: Vec<String>,
    /// BADLINE_GUI_STATS: print display telemetry.
    sync_stats: bool,
    /// BADLINE_PRESENT_LOG: per-present log for the display self-tests.
    present_log: presented::PresentLog,
    /// Display setup running (the user's machine is parked in the emulation).
    setup: Option<setup::SetupMode>,
    /// The emulation reported the setup machine running.
    setup_acked: bool,
    /// The "not smooth – display setup" hint was shown (once per session).
    setup_hinted: bool,
    /// Last display time seen by the setup's pro view.
    last_shown: Option<f64>,
    /// Last poll of the compositor's live mode and its result.
    live_mode: (Instant, Option<(u32, Option<bool>)>),
    /// Poll the live mode on the next environment check (resize, fullscreen).
    env_check_live: bool,
    /// BADLINE_SETUP_KEYS: scripted setup keys (self-tests), relative to
    /// `setup_since`.
    setup_script: Vec<(f64, setup::SetupKey)>,
    setup_since: Instant,
    /// Underrun count at the start of the current steady stretch, and when the
    /// emulation last ran at normal speed without interruption since.
    under_base: u64,
    steady_since: Instant,
    error: Option<String>,
    exit: bool,
    /// Port whose 1351/paddles the captured host mouse drives (#20).
    grab: Option<usize>,
    mouse_motion: mouse::Motion,
    /// Device whose motion counts while captured (X11 reports the same raw motion
    /// for the master and the slave pointer – taking both doubled the speed).
    mouse_dev: Option<DeviceId>,
    mouse_buttons: [bool; 2],
    /// Buttons changed since the last `Cmd::HostMouse`.
    mouse_dirty: bool,
    /// Pointer position in the window (physical pixels), `None` outside it.
    cursor: Option<(f32, f32)>,
    /// Light pen (#21): mouse buttons, the pen sent last, crosshair shown.
    pen_buttons: [bool; 2],
    pen_sent: Option<badline_core::c64::input::LightPen>,
    pen_icon: bool,
}

impl App {
    fn send(&self, cmd: Cmd) {
        if let Some(tx) = &self.tx {
            let _ = tx.send(cmd);
        }
    }

    /// First control port with a device the host mouse drives (1351, paddles).
    fn mouse_port(&self) -> Option<usize> {
        (0..2).find(|&p| mouse::drives(&self.cfg.input.port_device(p)))
    }

    /// Capture the host pointer for the 1351/paddles (#20): relative motion, hidden
    /// cursor. Notice when no port has such a device.
    fn capture_mouse(&mut self) {
        let Some(port) = self.mouse_port() else {
            self.shared
                .notice("no mouse or paddles in a control port (INPUT tab)".into());
            return;
        };
        let Some(r) = &self.renderer else { return };
        let grabbed = r
            .window
            .set_cursor_grab(CursorGrabMode::Locked)
            .or_else(|_| r.window.set_cursor_grab(CursorGrabMode::Confined));
        if let Err(e) = grabbed {
            self.shared.notice(format!("mouse capture failed: {e}"));
            return;
        }
        r.window.set_cursor_visible(false);
        self.grab = Some(port);
        self.mouse_motion = mouse::Motion::default();
        self.mouse_dev = None;
        let release = self
            .cfg
            .hotkeys
            .chords(Hot::MouseCapture)
            .first()
            .cloned()
            .unwrap_or_default();
        self.shared.notice(format!(
            "mouse → port {} ({}) – middle click or {release} releases",
            port + 1,
            self.cfg.input.port_device(port).name()
        ));
    }

    fn release_mouse(&mut self) {
        let Some(port) = self.grab.take() else { return };
        if let Some(r) = &self.renderer {
            let _ = r.window.set_cursor_grab(CursorGrabMode::None);
            r.window.set_cursor_visible(true);
        }
        if self.mouse_buttons != [false; 2] {
            self.mouse_buttons = [false; 2];
            self.send(Cmd::HostMouse(port, (0, 0), [false; 2]));
        }
        self.mouse_motion = mouse::Motion::default();
        self.mouse_dirty = false;
        self.shared.notice("mouse released".into());
    }

    /// Send the captured mouse's motion and buttons to the emulation (once per
    /// event-loop turn).
    fn flush_mouse(&mut self) {
        let Some(port) = self.grab else { return };
        let dev = self.cfg.input.port_device(port);
        if !mouse::drives(&dev) {
            // The device was changed on the Input page.
            self.release_mouse();
            return;
        }
        let speed = self.cfg.input.mouse_speed.clamp(10, 1000) as f64 / 100.0;
        let units = self.mouse_motion.take(&dev, speed);
        if units != (0, 0) || self.mouse_dirty {
            self.mouse_dirty = false;
            self.send(Cmd::HostMouse(port, units, self.mouse_buttons));
        }
    }

    /// The light pen kind when the pen follows the pointer now (#21): selected, the
    /// mouse not captured, nothing open over the picture.
    fn pen_kind(&self) -> Option<badline_core::c64::input::PenKind> {
        let kind = pen::kind(&self.cfg.input.lightpen)?;
        let free = self.tx.is_some()
            && self.grab.is_none()
            && !self.ui.open
            && self.rom_dialog.is_none()
            && !self.ui.prompting()
            && self.setup.is_none();
        free.then_some(kind)
    }

    /// Send the light pen under the pointer when it changed (once per event-loop
    /// turn – also follows a picture that moves, e.g. the smart crop easing).
    fn flush_pen(&mut self) {
        let pen = match (self.pen_kind(), &self.renderer) {
            (Some(kind), Some(r)) => {
                let (place, t) = r.pen_placement();
                pen::pen(kind, &place, t, self.cursor, self.pen_buttons)
            }
            _ => None,
        };
        if pen != self.pen_sent {
            self.pen_sent = pen;
            self.send(Cmd::LightPen(pen));
        }
        let icon = pen.is_some();
        if icon != self.pen_icon
            && let Some(r) = &self.renderer
        {
            self.pen_icon = icon;
            r.window.set_cursor(if icon {
                CursorIcon::Crosshair
            } else {
                CursorIcon::Default
            });
        }
    }

    /// A click into the picture (overlay closed, nothing under the pointer) captures
    /// the mouse when a port has a 1351 or paddles – unless a light pen follows the
    /// pointer: then the buttons are the pen's.
    fn mouse_button(&mut self, button: MouseButton, down: bool) {
        if self.grab.is_none() && self.pen_kind().is_some() {
            match button {
                MouseButton::Left => self.pen_buttons[0] = down,
                MouseButton::Right => self.pen_buttons[1] = down,
                _ => {}
            }
            return;
        }
        self.pen_buttons = [false; 2];
        if self.grab.is_some() {
            match button {
                MouseButton::Left => self.mouse_buttons[0] = down,
                MouseButton::Right => self.mouse_buttons[1] = down,
                MouseButton::Middle if down => return self.release_mouse(),
                _ => return,
            }
            self.mouse_dirty = true;
            return;
        }
        let free = !self.ui.open
            && self.rom_dialog.is_none()
            && !self.ui.prompting()
            && self.setup.is_none()
            && !self.egui_ctx.is_pointer_over_egui()
            && !self.egui_ctx.egui_wants_pointer_input();
        if button == MouseButton::Left && down && free && self.mouse_port().is_some() {
            self.capture_mouse();
        }
    }

    fn rom_dir(&self) -> PathBuf {
        match (&self.opts.roms, &self.cfg.roms) {
            (Some(p), _) => p.clone(),
            (None, Some(p)) => p.clone(),
            (None, None) => roms::resolve_dir(None),
        }
    }

    /// Start the emulation if the ROMs load, else show the ROM dialog.
    fn start_or_ask_roms(&mut self) {
        let dir = self.rom_dir();
        match roms::load(&dir) {
            Ok(c64_roms) => {
                self.ui.set_charset(&c64_roms.chargen);
                let dos = roms::load_dos(&dir, roms::DriveModel::Ii).ok();
                if dos.is_none() {
                    self.shared.notice(format!(
                        "no 1541 DOS ROM in {} – only virtual drives",
                        dir.display()
                    ));
                }
                let mut modes = [self.cfg.drives.drive8, self.cfg.drives.drive9];
                if dos.is_none() {
                    for m in &mut modes {
                        if *m == config::DriveMode::True1541 {
                            *m = config::DriveMode::Virtual;
                        }
                    }
                }
                let speeder = self.load_speeder(&dir);
                let setup = emu::Setup {
                    roms: c64_roms,
                    dos,
                    speeder,
                    modes,
                    traps: self.cfg.drives.traps,
                    volume: ui::volume(&self.cfg),
                    sid: self.cfg.machine.sid_model(),
                    vic: self.cfg.machine.vic_model(),
                    board: self.cfg.audio.board(),
                    digiboost: self.cfg.audio.digiboost,
                    sid2: self.cfg.machine.sid2(),
                    sid_stereo: self.cfg.audio.sid_stereo,
                    keep_pitch: self.cfg.audio.keep_pitch,
                    roms_dir: dir.clone(),
                    states_dir: states::Store::default_dir(),
                    resume: self.cfg.machine.resume,
                    auto_warp: self.cfg.machine.auto_warp,
                    gw_realtime: self.cfg.drives.gw_access == config::GwAccess::Realtime,
                    auto_disk_swap: self.cfg.machine.auto_disk_swap,
                    detect: self.cfg.machine.detect.clone(),
                    run_ahead: self.cfg.machine.run_ahead,
                    run_ahead_auto: self.cfg.machine.run_ahead_auto,
                    run_ahead_titles: self.cfg.machine.run_ahead_titles.clone(),
                    rewind_seconds: self.cfg.machine.rewind_seconds(),
                    replay_seconds: self.cfg.video.replay_seconds(),
                    modem: self.cfg.modem.interface(),
                    phonebook: self.cfg.modem.phonebook.clone(),
                    modem_sound: self.cfg.modem.sound,
                    wic64: self.cfg.wic64.plugged.then(|| self.cfg.wic64.settings()),
                    ports: [0, 1].map(|p| self.cfg.input.port_device(p)),
                };
                // An archive on the command line: its only medium starts, else the
                // overlay shows the members.
                let file = self.opts.file.take().and_then(|f| self.ui.open_archive(f));
                let (tx, handle) = emu::spawn(setup, Arc::clone(&self.shared), file);
                if let Some(listen) = self.opts.mcp.take() {
                    let tx = tx.clone();
                    let r = crate::mcp::serve_with(&listen, move |body| {
                        let (rtx, rrx) = std::sync::mpsc::channel();
                        let busy = || {
                            tiny_http::Response::from_string("emulation not running")
                                .with_status_code(503)
                        };
                        if tx.send(Cmd::Mcp(body.to_string(), rtx)).is_err() {
                            return busy();
                        }
                        rrx.recv().unwrap_or_else(|_| busy())
                    });
                    if let Err(e) = r {
                        self.shared.notice(format!("MCP: {e}"));
                    }
                }
                if let Some(listen) = self.opts.binmon.take() {
                    let tx = tx.clone();
                    match crate::binmon::listen(&listen, move |e| tx.send(Cmd::Binmon(e)).is_ok()) {
                        Ok(()) => self.shared.notice(format!("Remote monitor on {listen}")),
                        Err(e) => self.shared.notice(e),
                    }
                }
                self.tx = Some(tx);
                self.emu = Some(handle);
                self.rom_dialog = None;
                self.send_joy(true);
            }
            Err(e) => {
                self.rom_dialog = Some(RomDialog::new(dir, e));
            }
        }
    }

    fn shutdown(&mut self) {
        self.send(Cmd::Quit);
        if let Some(h) = self.emu.take() {
            let _ = h.join();
        }
        self.save_config();
    }

    fn save_config(&mut self) {
        if self.opts.no_save_config {
            return;
        }
        let mut c = self.cfg.clone();
        // Command-line values stay session-only unless changed in the UI.
        if self.session.crop.as_ref() == Some(&c.video.crop) {
            c.video.crop = self.file_cfg.video.crop.clone();
        }
        if self.session.vic.as_ref() == Some(&c.machine.vic) {
            c.machine.vic = self.file_cfg.machine.vic.clone();
        }
        if self.session.anti_stutter == Some(c.video.anti_stutter) {
            c.video.anti_stutter = self.file_cfg.video.anti_stutter;
        }
        if self.session.integer == Some(c.video.integer_scale) {
            c.video.integer_scale = self.file_cfg.video.integer_scale;
        }
        // Devices a medium plugged in (#132) are not the user's settings.
        if let Some(d) = &self.auto_devices {
            c.input.port_devices = d.clone();
        }
        if let Some(p) = &self.auto_pen {
            c.input.lightpen = p.clone();
        }
        if let Err(e) = c.save(&self.cfg_path) {
            self.shared.notice(format!("config: {e}"));
        }
    }

    /// Push config values into the renderer and keyboard.
    fn apply_config(&mut self) {
        if let Some(r) = &mut self.renderer {
            if geometry::crop(
                &self.cfg.video.crop,
                badline_core::c64::vic::VicModel::Mos6569,
            )
            .is_ok()
            {
                r.crop_name = self.cfg.video.crop.clone();
            }
            r.integer = self.cfg.video.integer_scale;
            r.force_43 = self.cfg.video.force_43;
            r.crt = crt::look(&self.cfg.video.crt);
            r.set_palette(&self.cfg.video.palette);
            r.interlace = self.cfg.video.interlace_blend;
            r.layer_fx = layerfx::uniforms(layerfx::values(
                &self.cfg.video.layers,
                &self.cfg.video.layer_custom,
            ));
        }
        self.send(Cmd::LayerFx(
            layerfx::values(&self.cfg.video.layers, &self.cfg.video.layer_custom).is_some(),
        ));
        self.send(Cmd::Interlace(self.cfg.video.interlace_blend));
        self.send(Cmd::Hitboxes(self.cfg.video.hitboxes));
        self.send(Cmd::Scope(self.cfg.audio.scope));
        self.send(Cmd::Spectrum(self.cfg.audio.spectrum));
        self.ui.music.mixer_changed = true;
        let prefs = crate::timing::Prefs {
            mode_switch: self.cfg.display.match_refresh
                && (cfg!(any(windows, target_os = "macos"))
                    || self.system.lock().unwrap().can_mode()),
            bfi: self.cfg.display.bfi,
            scan: self.cfg.display.rolling_scan,
            force: self.cfg.display.force(),
            // M20: the output switches for a window too.
            window_modes: self.cfg.display.auto_mode,
            free: self.cfg.display.free(),
        };
        let now = self.shared.now();
        self.shared.sync.lock().unwrap().set_prefs(prefs, now);
        self.keyboard.mode = self.cfg.input.keyboard;
        self.keyboard.numpad_joy = self.cfg.input.numpad_joystick;
        self.keyboard.overrides = keymap::overrides(self.cfg.keymap.get(self.cfg.input.keyboard));
        self.keyboard.numpad_port = self.pad_port(0);
        self.keyboard.clear();
        self.send_keys();
        self.send(Cmd::PadPort(
            pads::port_of_pad(0, self.cfg.input.swap_ports),
            self.cfg.input.lightpen != "off",
        ));
        self.send(Cmd::Detect(self.cfg.machine.detect.clone()));
    }

    fn proposal_text(&self, p: detect::Proposal) -> String {
        let key = |h: hotkeys::Hot| {
            self.cfg
                .hotkeys
                .chords(h)
                .first()
                .cloned()
                .unwrap_or_else(|| "(no key)".into())
        };
        format!(
            "{} {} = yes, {} = no",
            p.text(),
            key(hotkeys::Hot::Accept),
            key(hotkeys::Hot::Decline)
        )
    }

    /// Control port pad `n` drives: the running medium's port (#132) or the setting.
    fn pad_port(&self, n: usize) -> usize {
        match self.auto_port {
            Some(p) if n == 0 => p,
            Some(p) => 1 - p,
            None => pads::port_of_pad(n, self.cfg.input.swap_ports),
        }
    }

    /// Follow the emulation's auto detection (#132): pad port, proposal, and the
    /// input devices remembered for the medium (applied while it runs).
    fn track_medium(&mut self, st: &emu::Status) {
        let fp = st.medium.as_ref().map(|m| m.fingerprint.clone());
        if fp != self.auto_medium {
            self.auto_medium = fp;
            self.restore_auto_input();
            if let Some(m) = &st.medium {
                if let Some(p) = m.pots {
                    self.auto_input_devices(p);
                }
                if m.light_pen {
                    self.auto_input_pen();
                }
            }
        }
        if st.pad_port != self.auto_port {
            self.auto_port = st.pad_port;
            self.keyboard.numpad_port = self.pad_port(0);
            self.send_joy(true);
        }
        self.proposal = st.proposal;
    }

    /// Paddles in `port` for the running medium (the setting is put back later).
    fn auto_input_devices(&mut self, port: usize) {
        if self.auto_devices.is_none() {
            self.auto_devices = Some(self.cfg.input.port_devices.clone());
        }
        self.cfg.input.port_devices[port] = "paddles".into();
        self.send(Cmd::PortDevice(port, self.cfg.input.port_device(port)));
    }

    /// A light pen on the mouse for the running medium.
    fn auto_input_pen(&mut self) {
        if self.auto_pen.is_none() {
            self.auto_pen = Some(self.cfg.input.lightpen.clone());
        }
        self.cfg.input.lightpen = "up".into();
        self.apply_config();
    }

    /// Put back what a medium's devices replaced.
    fn restore_auto_input(&mut self) {
        if let Some(d) = self.auto_devices.take() {
            self.cfg.input.port_devices = d;
            for p in 0..2 {
                self.send(Cmd::PortDevice(p, self.cfg.input.port_device(p)));
            }
        }
        if let Some(pen) = self.auto_pen.take() {
            self.cfg.input.lightpen = pen;
            self.apply_config();
        }
    }

    /// Accept or decline the waiting proposal (#132).
    fn answer_proposal(&mut self, yes: bool) {
        let Some(p) = self.proposal.take() else {
            return;
        };
        if yes {
            match p {
                detect::Proposal::Pots(port) => self.auto_input_devices(port),
                detect::Proposal::LightPen => self.auto_input_pen(),
                detect::Proposal::Keyboard => self.ui.show_pad_page(),
                _ => {}
            }
        }
        self.send(Cmd::Answer(p, yes));
        self.shared.message.lock().unwrap().take();
    }

    fn send_keys(&mut self) {
        let mut s = self.keyboard.state();
        // Keys on pad buttons (#15) join the keyboard's.
        for k in &self.pad_keys {
            match keymap::parse_target(k) {
                Some(Some(keymap::Mapped::Keys(a, b))) => {
                    for k in std::iter::once(a).chain(b) {
                        s.matrix[k.col as usize] |= 1 << k.row;
                    }
                }
                Some(Some(keymap::Mapped::Restore)) => s.restore = true,
                _ => {}
            }
        }
        self.send(Cmd::Keys(s.matrix, s.restore));
        self.send_joy(false);
    }

    /// Joystick bits from the pads (their mapping, #15) and the keyboard (numpad /
    /// Keyrah ports); pad keys and 2nd/3rd fire go out when they change.
    fn send_joy(&mut self, force: bool) {
        let mut joy = self.keyboard.state().joy;
        let mut keys: Vec<String> = Vec::new();
        let mut pots = [[false; 2]; 2];
        // While the menu is open the pads drive the menu, not the C64.
        if !self.ui.open {
            // Buttons bound to a hotkey stay hotkeys.
            let hot: Vec<String> = hotkeys::Hot::ALL
                .into_iter()
                .map(|h| self.cfg.hotkeys.pad_button(h))
                .filter(|b| !b.is_empty())
                .collect();
            let t = self.shared.epoch.elapsed().as_secs_f64();
            for n in 0..self.pad_names.len().min(2) {
                let map = self.cfg.pad_map(&self.pad_names[n]);
                let (held, stick) = self.pads.held(n);
                let held = held
                    .into_iter()
                    .filter(|b| !hot.iter().any(|h| h.eq_ignore_ascii_case(b)));
                let out = padmap::eval(&map, held, stick, t);
                let port = self.pad_port(n);
                joy[port] |= out.joy;
                for p in 0..2 {
                    pots[port][p] |= out.pot[p];
                }
                for k in out.keys {
                    if !keys.contains(&k) {
                        keys.push(k);
                    }
                }
            }
        }
        if force || joy != self.joy {
            self.joy = joy;
            self.send(Cmd::Joy(joy));
        }
        for port in 0..2 {
            if pots[port] != self.pad_pots[port] {
                self.pad_pots[port] = pots[port];
                self.send(Cmd::PotButtons(port, pots[port]));
            }
        }
        if keys != self.pad_keys {
            self.pad_keys = keys;
            self.send_keys();
        }
    }

    fn status(&self) -> emu::Status {
        self.shared.status.lock().unwrap().clone()
    }

    /// `gui` MCP tool calls (badline --mcp): the window's actions without keys.
    fn gui_requests(&mut self) {
        let reqs = std::mem::take(&mut *self.shared.gui_requests.lock().unwrap());
        for (args, reply) in reqs {
            let r = self.gui_call(&args);
            self.dirty = true;
            let _ = reply.send(r);
        }
    }

    fn gui_call(&mut self, a: &serde_json::Value) -> Result<String, String> {
        // Numbers may come as text from clients with an older tool schema.
        let num = |v: &serde_json::Value| v.as_u64().or_else(|| v.as_str()?.trim().parse().ok());
        let obj = a.as_object().ok_or("gui: arguments must be an object")?;
        if obj.is_empty() {
            return Err("gui: nothing to do (see the tool description)".into());
        }
        let mut done = Vec::new();
        let flag = |v: &serde_json::Value, k: &str| {
            v.as_bool()
                .ok_or_else(|| format!("gui: {k} must be true or false"))
        };
        for (k, v) in obj {
            let text = v.as_str().unwrap_or("");
            match k.as_str() {
                "hotkey" => {
                    let h = Hot::ALL
                        .into_iter()
                        .find(|h| h.id() == text)
                        .ok_or_else(|| format!("gui: unknown hotkey action {text}"))?;
                    if h == Hot::Rewind {
                        return Err("gui: use rewind_seconds".into());
                    }
                    self.run_hot(h);
                }
                "menu" => match text {
                    "close" => {
                        if self.ui.open {
                            self.toggle_overlay();
                        }
                    }
                    "open" => {
                        if !self.ui.open {
                            self.toggle_overlay();
                        }
                    }
                    t => {
                        let tab = ui::menu::Tab::ALL
                            .into_iter()
                            .find(|x| x.label().eq_ignore_ascii_case(t))
                            .ok_or_else(|| format!("gui: unknown menu tab {t}"))?;
                        if !self.ui.open {
                            self.toggle_overlay();
                        }
                        self.ui.set_tab(tab);
                    }
                },
                "inspector" => {
                    let open = text != "close";
                    if open && !self.inspector.set_tab(text) {
                        return Err(format!("gui: unknown inspector tab {text}"));
                    }
                    if self.inspector.open != open {
                        self.run_hot(Hot::Inspector);
                    }
                }
                "crt" => {
                    if !crt::PRESETS.iter().any(|p| p.0 == text) {
                        return Err(format!("gui: unknown look {text}"));
                    }
                    self.cfg.video.crt = text.into();
                    self.apply_config();
                    self.save_config();
                }
                "rewind_seconds" => {
                    let s = v.as_f64().ok_or("gui: rewind_seconds must be a number")?;
                    let wall = (s / 2.5).clamp(0.0, 120.0);
                    self.send(Cmd::Rewind(true));
                    self.rewind_until = Some(Instant::now() + Duration::from_secs_f64(wall));
                }
                "fullscreen" => {
                    let on = flag(v, k)?;
                    let is = self
                        .renderer
                        .as_ref()
                        .is_some_and(|r| r.window.fullscreen().is_some());
                    if on != is {
                        self.fullscreen();
                    }
                }
                "scope" | "spectrum" | "hitboxes" | "visuals" | "mini_player" | "status_line" => {
                    let on = flag(v, k)?;
                    match k.as_str() {
                        "scope" => self.cfg.audio.scope = on,
                        "spectrum" => self.cfg.audio.spectrum = on,
                        "hitboxes" => self.cfg.video.hitboxes = on,
                        "visuals" => self.cfg.music.visuals = on,
                        "mini_player" => self.cfg.music.mini = on,
                        _ => self.cfg.video.status_line = on,
                    }
                    self.apply_config();
                    self.save_config();
                }
                "video" => {
                    let running = self.shared.status.lock().unwrap().recording.is_some();
                    match text {
                        "start" if running => return Err("gui: a recording runs already".into()),
                        "start" => {
                            let mut req = self.record_req();
                            if let Some(w) = obj.get("video_window").and_then(|v| v.as_bool()) {
                                req.window = if w {
                                    self.renderer
                                        .as_ref()
                                        .filter(|r| r.can_capture())
                                        .map(|r| {
                                            let (w, h) = r.config_size();
                                            (w as usize, h as usize)
                                        })
                                        .or(req.window)
                                } else {
                                    None
                                };
                                if w && req.window.is_none() {
                                    return Err(
                                        "gui: this display cannot be recorded as shown".into()
                                    );
                                }
                            }
                            self.send(Cmd::Record(req));
                        }
                        "stop" if !running => return Err("gui: no recording runs".into()),
                        "stop" => self.send(Cmd::Record(self.record_req())),
                        "mark" if !running => return Err("gui: no recording runs".into()),
                        "mark" => {
                            let label = obj.get("label").and_then(|v| v.as_str()).unwrap_or("");
                            self.send(Cmd::RecordMark(label.to_string()));
                        }
                        t => return Err(format!("gui: unknown video action {t}")),
                    }
                }
                "video_window" | "label" => continue,
                "notice" => self.shared.notice(text.to_string()),
                "real_disk" => {
                    // The Greaseweazle disk for drive 8/9 (#70): read in the background.
                    let dev = num(v)
                        .filter(|d| (8..=9).contains(d))
                        .ok_or("gui: real_disk must be the drive number 8 or 9".to_string())?
                        as u8;
                    self.send(Cmd::InsertLive(
                        dev,
                        self.cfg.drives.gw_pitch(),
                        self.cfg.drives.gw_access == config::GwAccess::Realtime,
                    ));
                }
                "gw_tpi" => {
                    // The Greaseweazle drive type (MEDIA tab, drive page).
                    let t = num(v).filter(|t| matches!(t, 0 | 48 | 96)).ok_or(
                        "gui: gw_tpi must be 48 (360 KB drive), 96 (1.2 MB) or 0 (not set)"
                            .to_string(),
                    )?;
                    self.cfg.drives.gw_tpi = t as u16;
                    self.save_config();
                }
                "speeder" => {
                    // Parallel-cable speeder on drive 8 (M54 S4): restarts the C64.
                    let name = v.as_str().unwrap_or("");
                    let s = config::Speeder::ALL
                        .into_iter()
                        .find(|s| {
                            name == format!("{s:?}").to_lowercase()
                                || (name == "off" && *s == config::Speeder::Off)
                        })
                        .ok_or(
                            "gui: speeder must be off, dolphindos, speeddos or cable".to_string(),
                        )?;
                    self.cfg.drives.speeder = s;
                    self.save_config();
                    self.apply_speeder();
                }
                "write_real_disk" => {
                    // The drive's disk onto the Greaseweazle's disk (#70, M54 S3).
                    let dev = num(v)
                        .filter(|d| (8..=9).contains(d))
                        .ok_or("gui: write_real_disk must be the drive number 8 or 9".to_string())?
                        as u8;
                    let tpi96 = self.cfg.drives.gw_tpi96().ok_or(
                        "gui: set the Greaseweazle drive type first (gw_tpi = 48 or 96)"
                            .to_string(),
                    )?;
                    self.send(Cmd::WriteReal(dev, tpi96));
                }
                other => return Err(format!("gui: unknown key {other}")),
            }
            done.push(k.clone());
        }
        Ok(format!("done: {}", done.join(", ")))
    }

    fn toggle_overlay(&mut self) {
        if self.rom_dialog.is_some() {
            return;
        }
        if self.ui.open && self.ui.prompting() {
            return;
        }
        self.ui.toggle();
        // Keys held while the overlay opens would stick on the C64.
        self.keyboard.clear();
        self.send_keys();
    }

    /// Park the user's machine and start the display setup.
    fn enter_setup(&mut self) {
        if self.setup.is_some() || self.tx.is_none() || self.rom_dialog.is_some() {
            return;
        }
        if self.ui.open && !self.ui.prompting() {
            self.ui.toggle();
        }
        self.keyboard.clear();
        self.send_keys();
        self.send(Cmd::Setup(emu::SetupCmd::Enter));
        self.setup_acked = false;
        self.setup_since = Instant::now();
        let now = self.shared.now();
        let mut s = self.shared.sync.lock().unwrap();
        self.setup = Some(setup::SetupMode::new(&mut s, now));
    }

    fn leave_setup(&mut self) {
        if self.setup.take().is_some() {
            self.present_log.take_capture();
            self.send(Cmd::Setup(emu::SetupCmd::Leave));
            self.keyboard.clear();
            self.send_keys();
            if !self.cfg.display.setup_seen {
                self.cfg.display.setup_seen = true;
                self.save_config();
            }
        }
    }

    /// A key or panel button of the display setup.
    fn setup_key(&mut self, k: setup::SetupKey) {
        match k {
            setup::SetupKey::Accept(n, scope) => return self.accept_proposal(n as usize, scope),
            setup::SetupKey::Decline(n) => return self.decline_proposal(n as usize),
            setup::SetupKey::ResetChange(id) => return self.reset_change(id),
            _ => {}
        }
        let Some(m) = &mut self.setup else {
            return;
        };
        let now = self.shared.now();
        let outcome = {
            let mut s = self.shared.sync.lock().unwrap();
            m.apply(k, &mut s, &mut self.present_log, now)
        };
        match outcome {
            setup::Outcome::None => {}
            setup::Outcome::Pokes(p) => self.send(Cmd::Setup(emu::SetupCmd::Poke(p))),
            setup::Outcome::Fullscreen => self.fullscreen(),
            setup::Outcome::Export => self.export_report(),
            setup::Outcome::OpenFolder(d) => self.show_path(&d),
            setup::Outcome::Leave => self.leave_setup(),
        }
    }

    /// Show a file or folder in the file manager; without one, put its path on
    /// the clipboard and say so.
    fn show_path(&self, p: &std::path::Path) {
        if !report::show_in_file_manager(p) {
            self.egui_ctx.copy_text(p.display().to_string());
            self.shared
                .notice(format!("no file manager – path copied: {}", p.display()));
        }
    }

    /// Host facts for the display report.
    fn report_host(&self) -> report::Host {
        let (adapter, feedback, edid) = match &self.renderer {
            Some(r) => (
                r.adapter.clone(),
                r.feedback.is_some(),
                display::edid_bytes(r.window.current_monitor().as_ref()),
            ),
            None => (String::new(), false, None),
        };
        let (audio_rate, audio_fill, underruns) = {
            let st = self.shared.status.lock().unwrap();
            (st.audio_rate, st.fill, st.underruns)
        };
        report::Host {
            adapter,
            feedback,
            edid,
            audio_rate,
            audio_fill,
            underruns,
        }
    }

    /// Write the display test report (ZIP) into the screenshot folder.
    fn export_report(&mut self) {
        if self.setup.is_none() {
            return;
        }
        let host = self.report_host();
        let Some(m) = &self.setup else {
            return;
        };
        let secs = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        let (json, summary, logs) = {
            let s = self.shared.sync.lock().unwrap();
            report::build(&s, m.assistant.as_ref(), &host, secs)
        };
        let dir = self.cfg.video.screenshot_dir();
        match report::write(&dir, secs, &json, &summary, &logs) {
            Ok(p) => {
                self.shared.notice(format!("test report: {}", p.display()));
                if let Some(m) = &mut self.setup {
                    m.report = Some(p);
                }
            }
            Err(e) => self.shared.notice(format!("test report: {e}")),
        }
    }

    /// Per redraw while the setup runs: measurement, status rows; returns what the
    /// panel shows.
    fn update_setup(&mut self) -> Option<setup::Info> {
        let (in_setup, autostart, fill) = {
            let s = self.shared.status.lock().unwrap();
            (s.setup, s.autostart, s.fill)
        };
        // Self-tests (BADLINE_SETUP_KEYS) open the setup once the machine runs;
        // users only open it themselves.
        if self.setup.is_none()
            && !self.setup_script.is_empty()
            && self.shared.now() >= 2.0
            && !autostart
            && self.env.is_some()
        {
            self.enter_setup();
        }
        self.setup.as_ref()?;
        if in_setup {
            self.setup_acked = true;
        } else if self.setup_acked {
            // The emulation left the setup by itself (a file was opened, a reset).
            self.setup = None;
            return None;
        }
        let t = self.setup_since.elapsed().as_secs_f64();
        while let Some(&(at, k)) = self.setup_script.first()
            && at <= t
        {
            self.setup_script.remove(0);
            self.setup_key(k);
            self.setup.as_ref()?;
        }
        let m = self.setup.as_mut()?;
        let now = self.shared.now();
        let (pokes, mut info) = {
            let mut s = self.shared.sync.lock().unwrap();
            let p = m.update(&mut s, &mut self.present_log, fill, now);
            (p, m.info(&s, fill, now))
        };
        if let Some(p) = pokes {
            self.send(Cmd::Setup(emu::SetupCmd::Poke(p)));
        }
        info.system = self.system_info();
        Some(info)
    }

    // ---- System changes (M13 S4) ----------------------------------------------

    fn profile_has(&self, key: &str, what: &str, declined: bool) -> bool {
        self.cfg.display.profiles.get(key).is_some_and(|p| {
            let list = if declined { &p.decline } else { &p.allow };
            list.iter().any(|a| a == what)
        })
    }

    /// The user allowed system change `what` for environment `key`.
    fn allowed(&self, key: &str, what: &str) -> bool {
        self.profile_has(key, what, false)
    }

    fn profile_push(&mut self, key: String, what: &str, declined: bool) {
        let p = self.cfg.display.profiles.entry(key).or_default();
        let list = if declined {
            &mut p.decline
        } else {
            &mut p.allow
        };
        if !list.iter().any(|a| a == what) {
            list.push(what.to_string());
        }
        self.save_config();
    }

    /// System changes that would give smoother motion on `d` (minus declined ones
    /// and a mode switch the user already allowed).
    fn proposals_for(
        &self,
        d: &crate::timing::host::Display,
        fullscreen: bool,
    ) -> Vec<crate::timing::system::Proposal> {
        use crate::timing::system::{Proposal, proposals};
        let Some(b) = self.system.lock().unwrap().backend else {
            return Vec::new();
        };
        let key = d.key(fullscreen);
        let learned = self
            .cfg
            .display
            .profiles
            .get(&key)
            .map(config::DisplayProfile::learned);
        let prefs = crate::timing::Prefs {
            mode_switch: false,
            bfi: false,
            force: None,
            ..Default::default()
        };
        let mode_allowed = self.allowed(&d.key(true), "mode");
        let target = self.shared.sync.lock().unwrap().target();
        proposals(target, d, fullscreen, learned.as_ref(), &prefs, b)
            .into_iter()
            .filter(|p| !self.profile_has(&key, p.what(), true))
            .filter(|p| !(matches!(p, Proposal::Mode { .. }) && mode_allowed))
            .collect()
    }

    /// Proposals for the environment the sync runs in now.
    fn proposals(
        &self,
    ) -> Option<(
        crate::timing::host::Display,
        bool,
        Vec<crate::timing::system::Proposal>,
    )> {
        let (d, fullscreen) = {
            let s = self.shared.sync.lock().unwrap();
            (s.display()?.clone(), s.facts().fullscreen)
        };
        let p = self.proposals_for(&d, fullscreen);
        Some((d, fullscreen, p))
    }

    fn system_info(&self) -> setup::SystemInfo {
        use crate::timing::system::{Backend, Proposal};
        use setup::Scope;
        let backend = self.system.lock().unwrap().backend;
        let mut info = setup::SystemInfo {
            changes: self
                .system
                .lock()
                .unwrap()
                .permanent()
                .into_iter()
                .map(|e| (e.id, e.label))
                .collect(),
            ..Default::default()
        };
        let (Some(b), Some((d, fullscreen, props))) = (backend, self.proposals()) else {
            return info;
        };
        // "In fullscreen" only where fullscreen itself would switch (VRR may already
        // cover it there).
        let fs_mode = fullscreen
            || self
                .proposals_for(&d, true)
                .iter()
                .any(|p| matches!(p, Proposal::Mode { .. }));
        for p in props {
            info.proposals.push(match p {
                Proposal::Mode { refresh } => setup::ProposalRow {
                    text: format!(
                        "Switch {} to {refresh:.2} Hz for a VSync lock?",
                        d.output.name
                    ),
                    scopes: if b.needs_consent() && fs_mode {
                        vec![Scope::Fullscreen, Scope::Session, Scope::Permanent]
                    } else {
                        vec![Scope::Session, Scope::Permanent]
                    },
                },
                Proposal::VrrOn => setup::ProposalRow {
                    text: if b == Backend::X11 {
                        "Turn VRR on? (Xorg config, needs the admin password and an X restart)"
                            .into()
                    } else {
                        "VRR is off here – turn it on?".into()
                    },
                    scopes: if b.vrr_session() {
                        vec![Scope::Session, Scope::Permanent]
                    } else {
                        vec![Scope::Permanent]
                    },
                },
            });
        }
        info
    }

    /// The display changed underneath: detect it again on the next redraw.
    fn recheck_environment(&mut self) {
        self.env = None;
        self.env_check = true;
        self.env_check_live = true;
    }

    fn accept_proposal(&mut self, n: usize, scope: setup::Scope) {
        use crate::timing::system::Proposal;
        use setup::Scope;
        let Some((d, fullscreen, props)) = self.proposals() else {
            return;
        };
        let Some(&p) = props.get(n) else {
            return;
        };
        let mon = self
            .renderer
            .as_ref()
            .and_then(|r| r.window.current_monitor());
        let output = d.output.name.clone();
        let r: Result<String, String> = match (p, scope) {
            (Proposal::Mode { refresh }, Scope::Fullscreen) => {
                self.profile_push(d.key(true), "mode", false);
                Ok(format!("fullscreen switches to {refresh:.2} Hz"))
            }
            (Proposal::Mode { refresh }, Scope::Session) => match &mon {
                Some(m) => display::switch_mode(m, refresh, &self.system).map(|g| {
                    self.session_guard = Some(g);
                    format!("display mode {refresh:.2} Hz until quit")
                }),
                None => Err("no monitor".into()),
            },
            (Proposal::Mode { refresh }, Scope::Permanent) => {
                let os = mon.as_ref().and_then(display::current_mode);
                self.system
                    .lock()
                    .unwrap()
                    .switch_mode(&output, refresh, true, os)
                    .map(|_| format!("display mode {refresh:.2} Hz (permanent)"))
            }
            (Proposal::VrrOn, scope) => {
                let mut sys = self.system.lock().unwrap();
                let x11 = sys.backend == Some(crate::timing::system::Backend::X11);
                sys.vrr_on(&output, fullscreen, scope == Scope::Permanent)
                    .map(|_| {
                        if x11 {
                            "VRR file written – active after an X restart".to_string()
                        } else {
                            "VRR on".to_string()
                        }
                    })
            }
        };
        match r {
            Ok(msg) => self.shared.notice(msg),
            Err(e) => self.shared.notice(format!("display change failed: {e}")),
        }
        self.recheck_environment();
    }

    fn decline_proposal(&mut self, n: usize) {
        let Some((d, fullscreen, props)) = self.proposals() else {
            return;
        };
        if let Some(p) = props.get(n) {
            self.profile_push(d.key(fullscreen), p.what(), true);
        }
    }

    fn reset_change(&mut self, id: u64) {
        match self.system.lock().unwrap().undo(id) {
            Ok(()) => self.shared.notice("display setting reset".to_string()),
            Err(e) => self.shared.notice(format!("reset failed: {e}")),
        }
        self.recheck_environment();
    }

    /// Entering fullscreen: hint once per environment when a system change would
    /// make it smoother.
    fn hint_system_changes(&mut self, d: &crate::timing::host::Display) {
        let key = d.key(true);
        if self.setup.is_some() || self.sys_hinted.contains(&key) {
            return;
        }
        let props = self.proposals_for(d, true);
        let Some(p) = props.first() else {
            return;
        };
        self.sys_hinted.push(key);
        let what = match p {
            crate::timing::system::Proposal::Mode { refresh } => {
                format!("switch to {refresh:.2} Hz")
            }
            crate::timing::system::Proposal::VrrOn => "turn VRR on".into(),
        };
        let chord = self
            .cfg
            .hotkeys
            .chords(Hot::DisplaySetup)
            .first()
            .cloned()
            .unwrap_or_else(|| "the VIDEO tab".into());
        self.shared
            .notice(format!("smoother with a display change – {chord}: {what}"));
    }

    /// BFI was switched: apply it and say whether it runs here.
    fn bfi_changed(&mut self) {
        self.apply_config();
        self.save_config();
        if !self.cfg.display.bfi {
            self.shared.notice("black frame insertion off".into());
            return;
        }
        let d = self.shared.sync.lock().unwrap().decision();
        let msg = if d.bfi_dark > 0 {
            format!("black frame insertion on ({d}) – flickers, stop if it strains your eyes")
        } else {
            format!("black frame insertion needs a fixed 100 Hz+ lock – not possible here ({d})")
        };
        self.shared.notice(msg);
    }

    /// Run a hotkey action.
    fn stop_rewind(&mut self) {
        let timed = self.rewind_until.take().is_some();
        if self.rewind_key.take().is_some() || self.pad_rewind || timed {
            self.pad_rewind = false;
            self.send(Cmd::Rewind(false));
        }
    }

    fn run_hot(&mut self, h: Hot) {
        use badline_core::c64::datasette::Button as Tape;
        match h {
            Hot::Menu => self.toggle_overlay(),
            Hot::DisplaySetup => {
                if self.setup.is_some() {
                    self.setup_key(setup::SetupKey::Cancel);
                } else {
                    self.enter_setup();
                }
            }
            Hot::Warp => {
                self.warp = !self.warp;
                self.send(Cmd::Warp(self.warp));
            }
            Hot::Fullscreen => self.fullscreen(),
            Hot::SwapPorts
                if self.auto_medium.is_some()
                    && self.cfg.machine.detect.on
                    && self.cfg.machine.detect.joystick =>
            {
                // With a medium running, the choice belongs to it (remembered).
                let p = 1 - self.pad_port(0);
                self.auto_port = Some(p);
                self.keyboard.numpad_port = p;
                self.send(Cmd::ManualPort(p));
                self.send_joy(true);
                self.shared.notice(format!(
                    "pad 1 → port {} (remembered for this program)",
                    p + 1
                ));
            }
            Hot::SwapPorts => {
                self.cfg.input.swap_ports = !self.cfg.input.swap_ports;
                self.apply_config();
                self.save_config();
                let p = pads::port_of_pad(0, self.cfg.input.swap_ports) + 1;
                self.shared.notice(format!("pad 1 → port {p}"));
            }
            Hot::Accept => self.answer_proposal(true),
            Hot::Decline => self.answer_proposal(false),
            Hot::Reset => self.send(Cmd::Reset),
            Hot::PowerCycle => self.power_cycle(),
            Hot::Degauss => self.degauss(),
            Hot::Freeze => self.send(Cmd::Freeze),
            Hot::Inspector => {
                self.inspector.open = !self.inspector.open;
                self.send(Cmd::Inspector(self.inspector.open));
                self.dirty = true;
            }
            Hot::NextTune => self.ui.music.hot = Some(Hot::NextTune),
            Hot::PrevTune => self.ui.music.hot = Some(Hot::PrevTune),
            Hot::MiniPlayer => {
                self.cfg.music.mini = !self.cfg.music.mini;
                self.save_config();
                self.dirty = true;
            }
            Hot::Visuals => {
                self.cfg.music.visuals = !self.cfg.music.visuals;
                self.save_config();
                self.dirty = true;
                self.shared.notice(format!(
                    "music visuals {}",
                    if self.cfg.music.visuals {
                        "on (while a tune plays)"
                    } else {
                        "off"
                    }
                ));
            }
            Hot::Scope => {
                self.cfg.audio.scope = !self.cfg.audio.scope;
                self.save_config();
                self.apply_config();
                self.shared.notice(format!(
                    "SID oscilloscope {}",
                    if self.cfg.audio.scope { "on" } else { "off" }
                ));
            }
            Hot::Hitboxes => {
                self.cfg.video.hitboxes = !self.cfg.video.hitboxes;
                self.save_config();
                self.apply_config();
                self.shared.notice(format!(
                    "sprite hitboxes {}",
                    if self.cfg.video.hitboxes { "on" } else { "off" }
                ));
            }
            Hot::Pause => self.toggle_pause(),
            Hot::Screenshot => self.screenshot(),
            Hot::Rip => self.send(Cmd::Rip(self.cfg.video.screenshot_dir())),
            Hot::Record => self.record(),
            Hot::SaveReplay => self.save_replay(false),
            // Pads report presses only: press to start, press again to stop.
            Hot::Rewind => {
                if self.pad_rewind {
                    self.stop_rewind();
                } else {
                    self.pad_rewind = true;
                    self.send(Cmd::Rewind(true));
                }
            }
            Hot::Paste => {
                if let Some(text) = self.egui.as_mut().and_then(|e| e.clipboard_text()) {
                    // Release CTRL first, or every pasted key would be a CTRL chord.
                    self.keyboard.clear();
                    self.send_keys();
                    self.send(Cmd::Paste(text));
                }
            }
            Hot::TapePlay => self.send(Cmd::TapeKey(Tape::Play)),
            Hot::TapeStop => self.send(Cmd::TapeKey(Tape::Stop)),
            Hot::CycleCrop => {
                let order = ["visible", "full", "window", "smart"];
                let i = order.iter().position(|&c| c == self.cfg.video.crop);
                let next = order[i.map_or(0, |i| (i + 1) % order.len())];
                self.cfg.video.crop = next.into();
                self.apply_config();
                self.save_config();
                self.shared.notice(format!("picture: {next}"));
            }
            Hot::SaveState => self.send(Cmd::SaveState),
            Hot::VolumeUp | Hot::VolumeDown => {
                let v = self.cfg.audio.volume.min(100) as i32;
                let step = if h == Hot::VolumeUp { 10 } else { -10 };
                self.cfg.audio.volume = (v + step).clamp(0, 100) as u8;
                self.cfg.audio.mute = false;
                self.send(Cmd::Volume(ui::volume(&self.cfg)));
                self.save_config();
                self.shared
                    .notice(format!("volume {} %", self.cfg.audio.volume));
            }
            Hot::MouseCapture => {
                if self.grab.is_some() {
                    self.release_mouse();
                } else {
                    self.capture_mouse();
                }
            }
            Hot::Mute => {
                self.cfg.audio.mute = !self.cfg.audio.mute;
                self.send(Cmd::Volume(ui::volume(&self.cfg)));
                self.save_config();
                self.shared.notice(if self.cfg.audio.mute {
                    "sound off".into()
                } else {
                    format!("sound on ({} %)", self.cfg.audio.volume)
                });
            }
            Hot::LoadState(n) => {
                let st = self.status();
                self.ui
                    .request_load_state(&st, states::Which::Nth(n as usize));
            }
            Hot::Telemetry => {
                self.cfg.video.telemetry = !self.cfg.video.telemetry;
                self.save_config();
                self.telemetry_lines.clear();
                self.env_check = true;
            }
            Hot::Bfi => {
                self.cfg.display.bfi = !self.cfg.display.bfi;
                self.bfi_changed();
            }
            Hot::CyclePalette => {
                let names = badline_core::c64::palette::NAMES;
                let i = names.iter().position(|&n| n == self.cfg.video.palette);
                let next = names[i.map_or(0, |i| (i + 1) % names.len())];
                self.cfg.video.palette = next.into();
                self.apply_config();
                self.save_config();
                self.shared.notice(format!("palette: {next}"));
            }
            Hot::CycleCrt => {
                let next = crt::next(&self.cfg.video.crt);
                self.cfg.video.crt = next.into();
                self.apply_config();
                self.save_config();
                self.shared.notice(format!("look: {}", crt::label(next)));
            }
            Hot::CycleRunAhead => {
                self.cfg.machine.cycle_run_ahead();
                let mode = self.cfg.machine.run_ahead_mode();
                self.send(Cmd::RunAhead(mode));
                self.save_config();
                self.shared.notice(match mode {
                    None => "run-ahead: auto".to_string(),
                    Some(n) => format!("run-ahead: {}", emu::frames_text(n)),
                });
            }
        }
    }

    /// Gamepad buttons: binding capture, menu navigation (menu open: only the
    /// menu's own hotkey stays a hotkey) or hotkeys.
    fn pad_buttons(&mut self) {
        let pressed = self.pads.take_pressed();
        // Pad test on a pad page (#15): the pads only feed the test picture.
        let moved = (0..self.pad_names.len()).any(|n| {
            let (_, (x, y)) = self.pads.held(n);
            x.hypot(y) > 0.2
        });
        if self.ui.open && self.ui.pad_testing(!pressed.is_empty() || moved) {
            self.menu_repeat.update(None, Instant::now());
            self.dirty = true;
            return;
        }
        for b in pressed {
            self.confirm_mode();
            if let Some(h) = self.ui.capturing_pad() {
                if let Some(name) = hotkeys::pad_button_name(b) {
                    self.cfg.hotkeys.set_pad(h, name.into());
                    self.ui.capture_done();
                    self.save_config();
                }
                continue;
            }
            let hot = self.cfg.hotkeys.action_for_pad(b);
            if self.ui.open && hot != Some(Hot::Menu) {
                if let Some(n) = menu_button(b) {
                    self.ui.nav(n);
                    self.dirty = true;
                }
                continue;
            }
            if let Some(h) = hot {
                self.run_hot(h);
            }
        }
        self.menu_pad_dirs();
    }

    /// D-pad / left stick in the menu, with auto-repeat while held.
    fn menu_pad_dirs(&mut self) {
        if !self.ui.open {
            self.menu_repeat.update(None, Instant::now());
            return;
        }
        use badline_core::c64::input::{JOY_DOWN, JOY_LEFT, JOY_RIGHT, JOY_UP};
        use ui::menu::Nav;
        let bits = (0..self.pad_names.len()).fold(0, |b, n| b | self.pads.bits(n));
        let dir = [
            (JOY_UP, Nav::Up),
            (JOY_DOWN, Nav::Down),
            (JOY_LEFT, Nav::Left),
            (JOY_RIGHT, Nav::Right),
        ]
        .into_iter()
        .find(|(m, _)| bits & m != 0)
        .map(|d| d.1);
        if let Some(n) = self.menu_repeat.update(dir, Instant::now()) {
            self.ui.nav(n);
            self.dirty = true;
        }
        if self.menu_repeat.active() {
            self.dirty = true;
        }
    }

    /// Save the newest frame as PNG (picture area of the video settings) into the
    /// screenshot folder.
    /// The C64 picture now as PNG (crop and palette as shown).
    fn frame_png(&self) -> Result<Vec<u8>, String> {
        let Some(frame) = self.shared.frames.lock().unwrap().back().cloned() else {
            return Err("no picture yet".into());
        };
        let crop = match &self.renderer {
            Some(r) if self.cfg.video.crop == "smart" => r.crop(),
            _ => geometry::crop(&self.cfg.video.crop, frame.model)
                .unwrap_or_else(|_| geometry::crop("visible", frame.model).unwrap()),
        };
        let rgb = palette_rgb(&self.cfg.video.palette, frame.model.is_ntsc());
        crate::screenshot::png_stride(&frame.pixels, frame.width(), crop, 1, rgb)
    }

    /// System report for the tester feedback package (no names, no paths
    /// except the names of inserted media).
    fn system_report(&self, checks: &[String]) -> String {
        use std::fmt::Write as _;
        let st = self.status();
        let mut s = String::new();
        let _ = writeln!(
            s,
            "badline {}
OS: {}
CPU threads: {}",
            crate::update::CURRENT,
            report::os_name(),
            std::thread::available_parallelism().map_or(0, |n| n.get())
        );
        if let Some(r) = &self.renderer {
            let _ = writeln!(s, "GPU: {}", r.adapter);
        }
        let _ = writeln!(
            s,
            "\nMachine: {}  SID {}  run-ahead {}  rewind {}",
            st.model.preset_label(),
            self.cfg.machine.sid,
            st.run_ahead,
            self.cfg.machine.rewind
        );
        let _ = writeln!(
            s,
            "Speed: {:.1} %  busy {:.0} %  display {:.0} fps  sync {}",
            self.shared.speed.load(Ordering::Relaxed) as f32 / 10.0,
            self.shared.busy.load(Ordering::Relaxed) as f32 / 10.0,
            self.fps,
            self.sync_label
        );
        let _ = writeln!(
            s,
            "Audio: {} Hz  buffer {}/{}  underruns {}",
            st.audio_rate, st.fill, st.target, st.underruns
        );
        let name = |p: &Option<PathBuf>| {
            p.as_ref()
                .and_then(|p| p.file_name())
                .map_or("-".to_string(), |n| n.to_string_lossy().into_owned())
        };
        for (i, d) in st.drives.iter().enumerate() {
            let _ = writeln!(s, "Drive {}: {:?}  {}", 8 + i, d.mode, name(&d.media));
        }
        if let Some(t) = &st.tape {
            let _ = writeln!(s, "Tape: {}", name(&t.path));
        }
        if let Some((n, kind)) = &st.cart {
            let _ = writeln!(s, "Cartridge: {n} ({kind})");
        }
        if let Some(p) = &st.program {
            let _ = writeln!(s, "Program: {p}");
        }
        let _ = writeln!(
            s,
            "Keyboard: {:?}  ports: {} / {}",
            self.cfg.input.keyboard,
            self.cfg.input.port_device(0).name(),
            self.cfg.input.port_device(1).name()
        );
        for (n, p) in self.pad_names.iter().enumerate() {
            let _ = writeln!(s, "Pad {}: {p}", n + 1);
        }
        let _ = writeln!(s, "\nSystem check:");
        for c in checks {
            let _ = writeln!(s, "  {c}");
        }
        s
    }

    fn feedback_package(&mut self, checks: &[String]) {
        let system = self.system_report(checks);
        let config = feedback::anonymised_config(&self.cfg);
        let secs = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        let host = self.report_host();
        let (json, summary, mut extra) = {
            let s = self.shared.sync.lock().unwrap();
            report::build(&s, None, &host, secs)
        };
        extra.push((
            "report.json".into(),
            serde_json::to_string_pretty(&json)
                .unwrap_or_default()
                .into_bytes(),
        ));
        extra.push(("summary.txt".into(), summary.into_bytes()));
        let store = feedback::Store::load(&feedback::dir());
        let res = feedback::package(
            &self.cfg.video.screenshot_dir(),
            &store,
            &system,
            &config,
            &extra,
            secs,
        );
        self.shared.notice(match &res {
            Ok(p) => format!("feedback package: {}", p.display()),
            Err(e) => format!("feedback package failed: {e}"),
        });
        self.ui.feedback_last = Some(res);
    }

    fn screenshot(&self) {
        let Some(frame) = self.shared.frames.lock().unwrap().back().cloned() else {
            return;
        };
        let crop = match &self.renderer {
            // The smart crop as shown now.
            Some(r) if self.cfg.video.crop == "smart" => r.crop(),
            _ => geometry::crop(&self.cfg.video.crop, frame.model)
                .unwrap_or_else(|_| geometry::crop("visible", frame.model).unwrap()),
        };
        let dir = self.cfg.video.screenshot_dir();
        let rgb = palette_rgb(&self.cfg.video.palette, frame.model.is_ntsc());
        let res = crate::screenshot::png_stride(&frame.pixels, frame.width(), crop, 1, rgb)
            .and_then(|png| {
                std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", show_path(&dir)))?;
                let path = config::next_screenshot(&dir);
                std::fs::write(&path, png).map_err(|e| format!("{}: {e}", show_path(&path)))?;
                Ok(path)
            });
        self.shared.notice(match res {
            Ok(p) => format!("screenshot: {}", show_path(&p)),
            Err(e) => format!("screenshot failed: {e}"),
        });
    }

    /// Start or stop the video recording (#57).
    fn record(&mut self) {
        self.send(Cmd::Record(self.record_req()));
    }

    /// Switch the C64 off and on; with a CRT look the monitor goes along (#29).
    fn power_cycle(&mut self) {
        self.send(Cmd::HardReset);
        self.crt_power_on();
        let now = self.shared.now();
        if let Some(m) = self
            .cfg
            .ui
            .easter_eggs
            .then(|| self.eggs.power_cycle(now))
            .flatten()
        {
            self.shared.notice(m.to_string());
        }
    }

    /// CRT power-on animation with degauss, when a CRT look is on and wanted.
    fn crt_power_on(&mut self) {
        if !self.cfg.video.crt_power_on {
            return;
        }
        if let Some(r) = &mut self.renderer
            && r.crt.is_some()
        {
            r.start_power_on();
            self.send(Cmd::DegaussSound);
        }
    }

    /// Degauss button of the CRT look (#29).
    fn degauss(&mut self) {
        match &mut self.renderer {
            Some(r) if r.crt.is_some() => {
                r.degauss = Some(Instant::now());
                self.send(Cmd::DegaussSound);
                let now = self.shared.now();
                if let Some(m) = self
                    .cfg
                    .ui
                    .easter_eggs
                    .then(|| self.eggs.degauss(now))
                    .flatten()
                {
                    self.shared.notice(m.to_string());
                }
            }
            _ => self
                .shared
                .notice("degauss: choose a CRT look first (VIDEO tab)".to_string()),
        }
    }

    fn save_replay(&mut self, gif: bool) {
        self.send(Cmd::SaveReplay(self.record_req(), gif));
    }

    /// Folder, picture area and palette for videos.
    fn record_req(&self) -> emu::RecordReq {
        emu::RecordReq {
            dir: self.cfg.video.screenshot_dir(),
            crop: self.cfg.video.crop.clone(),
            palette: self.cfg.video.palette.clone(),
            window: self
                .renderer
                .as_ref()
                .filter(|r| self.cfg.video.record_window && r.can_capture())
                .map(|r| (r.config_size().0 as usize, r.config_size().1 as usize)),
        }
    }

    fn toggle_pause(&mut self) {
        let on = !self.shared.paused.load(Ordering::Relaxed);
        // Keys held now would be stuck while paused.
        self.keyboard.clear();
        self.send_keys();
        self.send(Cmd::Pause(on));
        if let Some(r) = &self.renderer {
            r.window.request_redraw();
        }
    }

    fn fullscreen(&mut self) {
        if let Some(r) = &self.renderer {
            let full = r.window.fullscreen().is_none();
            if !full && !self.cfg.display.auto_mode {
                // Back to the desktop mode before the window shrinks.
                self.mode_guard = None;
            }
            r.window
                .set_fullscreen(full.then_some(Fullscreen::Borderless(None)));
        }
    }

    /// Strategy C: switch the display mode when the sync asks for it – in
    /// fullscreen, and with automatic modes (M20) also for a window while it is
    /// visible. Restores it on another monitor, when minimised or paused a while.
    /// Follows changes from outside: a desktop that put the old mode back gets
    /// ours again, a mode the user chose is kept (and left alone this session).
    fn apply_mode_switch(&mut self) {
        let Some(r) = &self.renderer else {
            return;
        };
        let mon = r.window.current_monitor();
        let fullscreen = r.window.fullscreen().is_some();
        let minimized = r.window.is_minimized().unwrap_or(false);
        let here = mon.as_ref().and_then(|m| m.name()).unwrap_or_default();
        let paused_long = if self.shared.paused.load(Ordering::Relaxed) {
            self.paused_since.get_or_insert_with(Instant::now).elapsed() >= MODE_PAUSE_RESTORE
        } else {
            self.paused_since = None;
            false
        };
        let may = (fullscreen || self.cfg.display.auto_mode)
            && !minimized
            && !self.occluded
            && !paused_long;
        if self
            .mode_guard
            .as_ref()
            .is_some_and(|g| !may || g.monitor != here)
        {
            self.mode_guard = None;
            self.mode_confirm = None;
            self.mode_check = None;
            self.env_check = true;
            self.env_check_live = true;
        }
        self.follow_outside_change(&here);
        self.check_mode_confirm();
        self.check_mode_rate();
        let want = match self.shared.sync.lock().unwrap().decision().strategy {
            crate::timing::Strategy::ModeSwitch { refresh, .. } => refresh,
            _ => return,
        };
        let Some(mon) = mon.filter(|_| may && !self.mode_user.contains(&here)) else {
            return;
        };
        if self
            .mode_guard
            .as_ref()
            .is_some_and(|g| (g.refresh - want).abs() < 0.01)
        {
            return;
        }
        // Back to the mode we replaced (fullscreen VRR in the desktop's own
        // faster mode): restoring is the switch.
        if self
            .mode_guard
            .as_ref()
            .and_then(|g| g.from)
            .is_some_and(|from| (from - want).abs() < 0.01)
        {
            self.mode_guard = None;
            self.mode_confirm = None;
            self.mode_check = None;
            self.env_check = true;
            self.env_check_live = true;
            return;
        }
        // The old guard restores the original mode first.
        self.mode_guard = None;
        let now = self.shared.now();
        match display::switch_mode(&mon, want, &self.system) {
            Ok(g) => {
                let listed = self
                    .cur_display
                    .as_ref()
                    .is_some_and(|d| d.listed_rates().iter().any(|r| (r - want).abs() < 0.01));
                let confirmed = self
                    .display_modes()
                    .is_some_and(|m| config::OwnModes::has(&m.confirmed, want));
                if !listed && !confirmed {
                    self.mode_confirm = Some((Instant::now(), want));
                    self.shared.notice(format!(
                        "{here}: {want:.2} Hz for badline – picture OK? Press a key \
                         (back in {} s)",
                        MODE_CONFIRM.as_secs()
                    ));
                } else {
                    self.shared
                        .notice(format!("{here}: {want:.2} Hz for badline"));
                }
                self.mode_check = Some((Instant::now(), want, 0));
                self.mode_guard = Some(g);
            }
            Err(e) => {
                self.shared.notice(format!("display mode: {e}"));
                self.shared.sync.lock().unwrap().mode_switch_failed(now);
            }
        }
        // The new rate shows up as a new environment → lock on it.
        self.env_check = true;
        self.env_check_live = true;
    }

    /// Rates tried on the current display (M20).
    fn display_modes(&self) -> Option<&config::OwnModes> {
        let id = self.cur_display.as_ref()?.id();
        self.cfg.display.own_modes.get(&id)
    }

    /// Give up the switched mode and remember that it does not work here.
    fn mode_failed(&mut self, hz: f64, why: &str) {
        self.mode_guard = None;
        self.mode_confirm = None;
        self.mode_check = None;
        if let Some(d) = &self.cur_display {
            let m = self.cfg.display.own_modes.entry(d.id()).or_default();
            if !config::OwnModes::has(&m.bad, hz) {
                m.bad.push(hz);
            }
            self.save_config();
        }
        self.shared.notice(format!(
            "display mode {hz:.2} Hz {why} – back to the old mode"
        ));
        self.env = None;
        self.env_check = true;
        self.env_check_live = true;
    }

    /// The output's live rate moved away from ours (seen by a poll after the
    /// switch): the desktop put back the mode we replaced (→ switch again), or the
    /// user chose another one (→ keep it, leave the monitor alone this session).
    fn follow_outside_change(&mut self, here: &str) {
        let Some(g) = &self.mode_guard else {
            return;
        };
        let (polled, live) = self.live_mode;
        let Some(hz) = live.map(|(mhz, _)| mhz as f64 / 1000.0) else {
            return;
        };
        if polled < g.at + MODE_SETTLE || (hz / g.refresh - 1.0).abs() < 0.01 {
            return;
        }
        let g = self.mode_guard.take().unwrap();
        self.mode_confirm = None;
        self.mode_check = None;
        if g.from.is_some_and(|f| (hz / f - 1.0).abs() < 0.005) {
            // Dropping restores the old mode (already there); the next redraw
            // switches again.
            drop(g);
            self.shared
                .notice(format!("{here}: display mode was reset – switching back"));
        } else {
            g.forget();
            self.mode_user.insert(here.to_string());
            self.shared.notice(format!(
                "{here}: keeping {hz:.2} Hz (changed outside badline)"
            ));
        }
        self.env_check = true;
        self.env_check_live = true;
    }

    /// Any key, click or pad button confirms an unlisted mode.
    fn confirm_mode(&mut self) {
        let Some((_, hz)) = self.mode_confirm.take() else {
            return;
        };
        if let Some(d) = &self.cur_display {
            let m = self.cfg.display.own_modes.entry(d.id()).or_default();
            if !config::OwnModes::has(&m.confirmed, hz) {
                m.confirmed.push(hz);
            }
            self.save_config();
        }
        self.shared.notice(format!("display mode {hz:.2} Hz kept"));
    }

    fn check_mode_confirm(&mut self) {
        if let Some((t, hz)) = self.mode_confirm
            && t.elapsed() >= MODE_CONFIRM
        {
            self.mode_failed(hz, "not confirmed");
        }
    }

    /// A few seconds after a switch the measured refresh must match it.
    fn check_mode_rate(&mut self) {
        let Some((t, hz, strikes)) = self.mode_check else {
            return;
        };
        if t.elapsed() < MODE_VERIFY {
            return;
        }
        self.mode_check = None;
        // One mismatch can be the measurement: frames from before the switch or a
        // fullscreen transition (a working 99.98 Hz mode measured 81 Hz once and was
        // remembered as bad). Fail only on the second one in a row.
        let retry = |s: &mut Self| s.mode_check = Some((Instant::now(), hz, strikes + 1));
        let tel = self.shared.sync.lock().unwrap().telemetry(0);
        let measured = tel
            .display_hz
            .or_else(|| tel.presented.as_ref().map(|p| p.hz).filter(|&h| h > 0.0));
        if let Some(m) = measured
            && (m / hz - 1.0).abs() > 0.02
        {
            if strikes == 0 {
                retry(self);
            } else {
                self.mode_failed(hz, &format!("ran at {m:.2} Hz"));
            }
        }
    }

    fn key(&mut self, ev: &KeyEvent) {
        let PhysicalKey::Code(code) = ev.physical_key else {
            return;
        };
        let down = ev.state == ElementState::Pressed;
        if down && !ev.repeat && self.cfg.ui.easter_eggs {
            use eggs::Key;
            let k = match code {
                KeyCode::ArrowUp => Key::Up,
                KeyCode::ArrowDown => Key::Down,
                KeyCode::ArrowLeft => Key::Left,
                KeyCode::ArrowRight => Key::Right,
                KeyCode::KeyB => Key::B,
                KeyCode::KeyA => Key::A,
                _ => Key::Other,
            };
            if let Some(m) = self.eggs.key(k) {
                self.shared.notice(m.to_string());
            }
        }
        let modifier = matches!(
            code,
            KeyCode::ControlLeft
                | KeyCode::ControlRight
                | KeyCode::ShiftLeft
                | KeyCode::ShiftRight
                | KeyCode::AltLeft
                | KeyCode::AltRight
                | KeyCode::SuperLeft
                | KeyCode::SuperRight
        );
        // Binding capture on the keys page: the next chord becomes the binding.
        if let Some(h) = self.ui.capturing_key() {
            if down && !ev.repeat && !modifier {
                if code != KeyCode::Escape {
                    let chord = hotkeys::Chord::new(self.mods, code);
                    self.cfg.hotkeys.set_chords(h, vec![chord.text()]);
                    self.save_config();
                }
                self.ui.capture_done();
            }
            return;
        }
        // Keymap capture on the keys page (#16): the next PC key gets the C64 target.
        if let Some(target) = self.ui.capturing_map() {
            if down && !ev.repeat {
                if code != KeyCode::Escape {
                    match keymap::pc_key_name(code) {
                        Some(name) => {
                            let mode = self.cfg.input.keyboard;
                            self.cfg
                                .keymap
                                .get_mut(mode)
                                .insert(name.to_string(), target);
                            self.save_config();
                            self.apply_config();
                        }
                        None => self.shared.notice(format!("{code:?} can't be mapped")),
                    }
                }
                self.ui.capture_done();
            }
            return;
        }
        let ui_keys = self.ui.open
            || self.rom_dialog.is_some()
            || (self.inspector.open && self.egui_ctx.egui_wants_keyboard_input());
        if let Some(h) = self
            .cfg
            .hotkeys
            .action_for_key(hotkeys::Chord::new(self.mods, code))
            // With the overlay open, text-editing chords belong to egui.
            .filter(|&h| !ui_keys || (!hotkeys::is_text_key(code) && h != Hot::Paste))
        {
            if h == Hot::Rewind {
                if down && !ev.repeat && self.rom_dialog.is_none() {
                    self.rewind_key = Some(code);
                    self.send(Cmd::Rewind(true));
                }
                if !down {
                    self.stop_rewind();
                }
                return;
            }
            if down && !ev.repeat && (self.rom_dialog.is_none() || h == Hot::Fullscreen) {
                self.run_hot(h);
            }
            return;
        }
        if !down && self.rewind_key == Some(code) {
            // Released after the modifier: still the rewind key.
            self.stop_rewind();
            return;
        }
        if self.setup.is_some() && !ui_keys {
            // All keys belong to the setup; the test machine gets none.
            if down && let Some(k) = setup::key_action(code, self.mods.shift_key()) {
                use setup::SetupKey as S;
                if !ev.repeat || matches!(k, S::Faster | S::Slower | S::MarginUp | S::MarginDown) {
                    self.setup_key(k);
                }
            }
            return;
        }
        if ui_keys {
            // The menu reads its keys (ESC included) through egui.
            return;
        }
        // The C64 KERNAL repeats keys itself: ignore host auto-repeat.
        if ev.repeat {
            return;
        }
        let changed = if down {
            let ch = match &ev.logical_key {
                Key::Character(s) => s.chars().next(),
                Key::Dead(c) => *c,
                _ => None,
            };
            self.keyboard.press(code, ch)
        } else {
            self.keyboard.release(code)
        };
        if changed {
            self.send_keys();
        }
    }

    fn handle_actions(&mut self, event_loop: &ActiveEventLoop, actions: Vec<Action>) {
        for a in actions {
            match a {
                Action::Emu(Cmd::Warp(on)) => {
                    self.warp = on;
                    self.send(Cmd::Warp(on));
                }
                Action::Emu(Cmd::HardReset) => self.power_cycle(),
                Action::Emu(c) => self.send(c),
                Action::Fullscreen => self.fullscreen(),
                Action::DisplaySetup => self.enter_setup(),
                Action::Screenshot => self.screenshot(),
                Action::Rip => self.send(Cmd::Rip(self.cfg.video.screenshot_dir())),
                Action::Record => self.record(),
                Action::SaveReplay(gif) => self.save_replay(gif),
                Action::Degauss => self.degauss(),
                Action::Notice(m) => self.shared.notice(m),
                Action::FetchRoms => {
                    if self.rom_fetch.is_none() {
                        let dir = self.rom_dir();
                        let (tx, rx) = std::sync::mpsc::channel();
                        std::thread::spawn(move || {
                            let _ = tx.send(roms::fetch(&dir));
                        });
                        self.rom_fetch = Some(rx);
                        self.shared.notice("downloading ROMs…".into());
                    }
                }
                Action::Speeder => self.apply_speeder(),
                Action::FetchRomSet(set) => self.ui_actions_fetch(set),
                Action::SwapPorts => self.run_hot(Hot::SwapPorts),
                Action::Config => {
                    self.apply_config();
                    self.save_config();
                }
                Action::Bfi => self.bfi_changed(),
                Action::AppMenu => {
                    self.app_menu(self.cfg.ui.app_menu);
                    self.save_config();
                }
                Action::CheckUpdate => self.start_update_job(false),
                Action::InstallUpdate => self.start_update_job(true),
                Action::RestartUpdated => {
                    let st = self.status();
                    self.ui.request_restart(&st);
                }
                Action::FeedbackPicture(path) => {
                    let res = self.frame_png().and_then(|png| {
                        if let Some(d) = path.parent() {
                            std::fs::create_dir_all(d).map_err(|e| e.to_string())?;
                        }
                        std::fs::write(&path, png).map_err(|e| e.to_string())
                    });
                    if let Err(e) = res {
                        self.shared.notice(format!("picture not saved: {e}"));
                    }
                }
                Action::FeedbackPackage(checks) => self.feedback_package(&checks),
                Action::ShowFile(p) => self.show_path(&p),
                Action::OpenLicenses => {
                    let p = config::data_dir().join("THIRD-PARTY-LICENSES.txt");
                    let res = std::fs::create_dir_all(config::data_dir())
                        .and_then(|()| std::fs::write(&p, crate::licenses::TEXT));
                    match res {
                        Err(e) => self.shared.notice(format!("licenses not written: {e}")),
                        Ok(()) if !report::open_file(&p) => self.show_path(&p),
                        Ok(()) => {}
                    }
                }
                Action::RestartNow => {
                    self.restart_exe = self.installed_exe.clone();
                    self.exit = true;
                    event_loop.exit();
                }
                Action::Quit => {
                    self.exit = true;
                    event_loop.exit();
                }
            }
        }
    }

    fn rom_action(&mut self, event_loop: &ActiveEventLoop, act: RomAction) {
        match act {
            RomAction::Quit => event_loop.exit(),
            RomAction::Download => {
                let dir = self.rom_dir();
                let (tx, rx) = std::sync::mpsc::channel();
                std::thread::spawn(move || {
                    let _ = tx.send(roms::fetch(&dir));
                });
                self.rom_fetch = Some(rx);
                if let Some(d) = &mut self.rom_dialog {
                    d.busy = true;
                }
            }
            RomAction::UseDir(dir) => {
                if let Err(e) = roms::load(&dir) {
                    if let Some(d) = &mut self.rom_dialog {
                        d.error = format!("{}: {e}", dir.display());
                    }
                    return;
                }
                self.cfg.roms = Some(dir);
                self.opts.roms = None;
                self.save_config();
                self.start_or_ask_roms();
            }
        }
    }

    /// Keep (or drop) the Linux app menu entry for this binary.
    fn app_menu(&mut self, on: bool) {
        if !on {
            if let Err(e) = desktop::remove() {
                self.shared.notice(format!("app menu: {e}"));
            }
            return;
        }
        match desktop::ensure() {
            Ok(desktop::Outcome::Created) => self
                .shared
                .notice("badline added to the app menu (SYSTEM tab to remove)".into()),
            Ok(_) => {}
            Err(e) => self.shared.notice(format!("app menu: {e}")),
        }
    }

    /// Check (`install` false) or install the found release in a background thread.
    fn start_update_job(&mut self, install: bool) {
        use crate::update;
        if self.update_job.is_some() {
            return;
        }
        let (tx, rx) = std::sync::mpsc::channel();
        let ctx = self.egui_ctx.clone();
        if install {
            let Some(u) = self.update_found.clone() else {
                return;
            };
            self.ui.update = ui::UpdateView::Installing(u.tag.clone());
            std::thread::spawn(move || {
                let r = update::replaceable_exe().and_then(|exe| {
                    let bin = update::download(&u)?;
                    update::replace(&exe, &bin)?;
                    Ok((u.tag, exe))
                });
                let _ = tx.send(UpdateMsg::Installed(r));
                ctx.request_repaint();
            });
        } else {
            self.ui.update = ui::UpdateView::Checking;
            std::thread::spawn(move || {
                let _ = tx.send(UpdateMsg::Checked(update::check()));
                ctx.request_repaint();
            });
        }
        self.update_job = Some(rx);
    }

    fn poll_update_job(&mut self) {
        let Some(rx) = &self.update_job else {
            return;
        };
        let Ok(msg) = rx.try_recv() else {
            return;
        };
        self.update_job = None;
        self.ui.update = match msg {
            UpdateMsg::Checked(Ok(None)) => ui::UpdateView::Newest,
            UpdateMsg::Checked(Ok(Some(u))) => {
                let v = ui::UpdateView::Available {
                    tag: u.tag.clone(),
                    page: u.page.clone(),
                    can: crate::update::replaceable_exe().map(|_| ()),
                };
                self.update_found = Some(u);
                v
            }
            UpdateMsg::Installed(Ok((tag, exe))) => {
                self.installed_exe = Some(exe);
                self.shared.notice(format!("badline {tag} installed"));
                ui::UpdateView::Installed(tag)
            }
            UpdateMsg::Checked(Err(e)) | UpdateMsg::Installed(Err(e)) => ui::UpdateView::Failed(e),
        };
        self.dirty = true;
    }

    /// The configured speeder's ROMs (None when off or missing – with a notice).
    fn load_speeder(&self, dir: &std::path::Path) -> Option<roms::DriveRoms> {
        let model = self.cfg.drives.speeder.model()?;
        match roms::load_drive(dir, model) {
            Ok(r) => Some(r),
            Err(e) => {
                self.shared.notice(format!("speeder: {e}"));
                None
            }
        }
    }

    /// Apply the speeder setting (power-cycles the C64); missing ROMs are
    /// downloaded first.
    fn apply_speeder(&mut self) {
        let dir = self.rom_dir();
        match self.cfg.drives.speeder.rom_set() {
            Some(set) if !set.present(&dir) => {
                self.drive_speeder_pending = true;
                self.ui_actions_fetch(set);
            }
            _ => {
                let s = self.load_speeder(&dir);
                self.send(Cmd::SetSpeeder(s));
            }
        }
    }

    /// Start downloading an optional ROM set (one at a time).
    fn ui_actions_fetch(&mut self, set: roms::RomSet) {
        if self.rom_set_fetch.is_none() {
            let dir = self.rom_dir();
            let (tx, rx) = std::sync::mpsc::channel();
            std::thread::spawn(move || {
                let _ = tx.send(roms::fetch_set(&dir, set).map(|_| set.name().to_string()));
            });
            self.rom_set_fetch = Some(rx);
            self.shared
                .notice(format!("downloading the {} ROMs…", set.name()));
        }
    }

    /// Which optional ROM sets are in the ROM folder.
    fn check_rom_sets(&mut self) {
        let dir = self.rom_dir();
        self.rom_sets = roms::RomSet::ALL[1..]
            .iter()
            .map(|&s| (s, s.present(&dir)))
            .collect();
    }

    fn poll_rom_set_fetch(&mut self) {
        let Some(rx) = &self.rom_set_fetch else {
            return;
        };
        let Ok(r) = rx.try_recv() else {
            return;
        };
        self.rom_set_fetch = None;
        let ok = r.is_ok();
        self.shared.notice(match r {
            Ok(name) => format!("{name} ROMs downloaded and verified"),
            Err(e) => format!("ROM download failed: {e}"),
        });
        self.check_rom_sets();
        // A speeder chosen before its ROMs were there starts now.
        if ok
            && self.tx.is_some()
            && let Some(set) = self.cfg.drives.speeder.rom_set()
            && set.present(&self.rom_dir())
            && self.drive_speeder_pending
        {
            self.drive_speeder_pending = false;
            let s = self.load_speeder(&self.rom_dir());
            self.send(Cmd::SetSpeeder(s));
        }
        self.dirty = true;
    }

    fn poll_rom_fetch(&mut self) {
        let Some(rx) = &self.rom_fetch else {
            return;
        };
        let Ok(r) = rx.try_recv() else {
            return;
        };
        self.rom_fetch = None;
        match r {
            // Running already (system check): hand the DOS ROM to the emulation.
            Ok(_) if self.tx.is_some() => {
                match roms::load_dos(&self.rom_dir(), roms::DriveModel::Ii) {
                    Ok(dos) => {
                        self.send(Cmd::SetDos(dos));
                        self.shared
                            .notice("1541 DOS ROM loaded – drives can be set to 1541".into());
                    }
                    Err(e) => self.shared.notice(format!("ROMs: {e}")),
                }
            }
            Ok(_) => self.start_or_ask_roms(),
            Err(e) => {
                if let Some(d) = &mut self.rom_dialog {
                    d.busy = false;
                    d.error = format!("download failed: {e}");
                } else {
                    self.shared.notice(format!("ROM download failed: {e}"));
                }
            }
        }
    }

    /// Re-detect the display when the window moved to another monitor, changed
    /// size/fullscreen or the monitor's rate changed; hand it to the sync.
    fn check_environment(&mut self) {
        let Some(r) = &self.renderer else {
            return;
        };
        let mon = r.window.current_monitor();
        let fullscreen = r.window.fullscreen().is_some();
        if self.live_mode.0.elapsed() >= LIVE_MODE_EVERY || self.env_check_live {
            self.live_mode = (Instant::now(), display::live_mode(mon.as_ref()));
            self.env_check_live = false;
        }
        let sig = (
            mon.as_ref().and_then(|m| m.name()),
            mon.as_ref()
                .map_or((0, 0), |m| (m.size().width, m.size().height)),
            mon.as_ref().and_then(|m| m.refresh_rate_millihertz()),
            fullscreen,
            self.live_mode.1,
        );
        if self.env.as_ref() == Some(&sig) {
            return;
        }
        self.env = Some(sig);
        let mut d = display::detect(mon.as_ref());
        d.own_modes = self
            .system
            .lock()
            .unwrap()
            .backend
            .is_some_and(|b| b.own_modes());
        let mut learned = self
            .cfg
            .display
            .profiles
            .get(&d.key(fullscreen))
            .map(config::DisplayProfile::learned);
        // Rates that failed on this display, in any mode (M20).
        if let Some(m) = self.cfg.display.own_modes.get(&d.id())
            && !m.bad.is_empty()
        {
            learned
                .get_or_insert_with(Default::default)
                .bad_modes
                .extend(&m.bad);
        }
        self.cur_display = Some(d.clone());
        if self.sync_stats {
            eprintln!(
                "display {} ({}, {}): {}x{} @ {:?} Hz, VRR setting {:?} active {:?}, EDID range {:?} FreeSync {:?}, profile {}",
                d.output.name,
                d.output.description,
                d.output.source,
                d.output.w,
                d.output.h,
                d.output.refresh,
                d.output.vrr_setting,
                d.output.vrr_active,
                d.edid.as_ref().and_then(|e| e.range),
                d.edid.as_ref().and_then(|e| e.freesync),
                learned.is_some()
            );
        }
        // M20: temporary switches need no consent when automatic modes are on.
        let consent = self.cfg.display.auto_mode || self.allowed(&d.key(true), "mode");
        let mode_ok = display::mode_switch_ok(&self.system, consent);
        if fullscreen {
            self.hint_system_changes(&d);
        }
        let now = self.shared.now();
        let mut s = self.shared.sync.lock().unwrap();
        s.set_environment(d, fullscreen, learned, mode_ok, now);
        if self.sync_stats {
            eprintln!("sync decision {} (facts {:?})", s.decision(), s.facts());
        }
    }

    /// The frame(s) the next refresh shows for `plan`: (older, newer, blend weight).
    #[allow(clippy::type_complexity)]
    fn pick_frame(&mut self, plan: sync::Plan) -> Option<(Arc<emu::Frame>, Arc<emu::Frame>, f32)> {
        let newest = || self.shared.frames.lock().unwrap().back().cloned();
        let one = |f: Option<Arc<emu::Frame>>| f.map(|f| (Arc::clone(&f), f, 0.0));
        match plan {
            sync::Plan::Newest => one(newest()),
            sync::Plan::Frame { n, until, light } => {
                let f = self.shared.wait_frame(n, until)?;
                if light.mode == crate::timing::bfi::Mode::Scan {
                    // The bottom rows still glow from the previous frame.
                    let prev = self
                        .shared
                        .frames
                        .lock()
                        .unwrap()
                        .iter()
                        .find(|p| p.n + 1 == f.n)
                        .cloned()
                        .unwrap_or_else(|| Arc::clone(&f));
                    return Some((prev, f, 1.0));
                }
                one(Some(f))
            }
            sync::Plan::Vrr(grid) => {
                // The next slot on the schedule's grid; wait for its frame (a late
                // one up to half a step), then hold the present until the slot.
                let (n, j) = grid.next(self.vrr_slot, self.shared.now());
                let at = grid.at(n, j);
                let f = self
                    .shared
                    .wait_frame(n, at + grid.step() / 2.0)
                    .or_else(newest)?;
                let left = at - self.shared.now();
                if left > 0.0 {
                    std::thread::sleep(Duration::from_secs_f64(left));
                }
                self.vrr_slot = Some((n, j));
                one(Some(f))
            }
            sync::Plan::ByTime { cadence } => {
                let frames: Vec<Arc<emu::Frame>> =
                    self.shared.frames.lock().unwrap().iter().cloned().collect();
                if frames.is_empty() {
                    return None;
                }
                if !self.cfg.video.anti_stutter && !cadence {
                    return one(frames.last().cloned());
                }
                let times: Vec<Duration> = frames.iter().map(|f| f.at).collect();
                let t = self.shared.epoch.elapsed().saturating_sub(BLEND_DELAY);
                let (a, b, w) = crate::timing::blend::blend_pair(&times, t).unwrap_or((0, 0, 0.0));
                if cadence {
                    // Whole frames: the one nearest to the display time.
                    let f = if w >= 0.5 { b } else { a };
                    return one(Some(Arc::clone(&frames[f])));
                }
                Some((Arc::clone(&frames[a]), Arc::clone(&frames[b]), w))
            }
        }
    }

    fn redraw(&mut self, event_loop: &ActiveEventLoop) {
        if self.pads.poll() {
            self.pad_names = self.pads.names();
        }
        self.pad_buttons();
        if self.tx.is_some() {
            self.send_joy(false);
        }
        self.poll_rom_fetch();
        self.poll_rom_set_fetch();
        if self.rom_sets.is_empty() {
            self.check_rom_sets();
        }
        self.poll_update_job();
        self.apply_mode_switch();
        if self.env_check || self.stat_t.elapsed() >= Duration::from_millis(500) {
            self.env_check = false;
            self.check_environment();
        }
        let setup_info = self.update_setup();
        let status = self.shared.status.lock().unwrap().clone();
        self.track_medium(&status);
        let proposal = status.proposal.map(|p| self.proposal_text(p));
        let (Some(r), Some(state)) = (&mut self.renderer, &mut self.egui) else {
            return;
        };
        // VRR paces its presents itself (on presentation feedback platforms):
        // mailbox, so a present reaches the compositor at once.
        let vrr = self.was_running
            && r.feedback.is_some()
            && self.shared.sync.lock().unwrap().decision().strategy.kind()
                == crate::timing::Kind::Vrr;
        r.set_mailbox(vrr);
        // Wait for the swapchain (≈ the VSync with FIFO) – the sync's clock tick.
        let Some(tex) = r.acquire() else {
            return;
        };
        let t_acquire = self.shared.now();
        let feedback = r.feedback.as_mut().map(|f| f.poll()).unwrap_or_default();
        if self.present_log.active() {
            let l = &mut self.present_log;
            for f in &feedback {
                l.feedback(f);
            }
        }
        if let Some(m) = &mut self.setup {
            // Pro view: display intervals from flips, else from acquires.
            let times: Vec<f64> = if r.feedback.is_some() {
                feedback
                    .iter()
                    .filter_map(|f| match *f {
                        presented::Feedback::Presented { t, .. } => Some(t),
                        presented::Feedback::Discarded { .. } => None,
                    })
                    .collect()
            } else {
                vec![t_acquire]
            };
            for t in times {
                if let Some(p) = self.last_shown {
                    m.sample_interval(((t - p) * 1e3) as f32);
                }
                self.last_shown = Some(t);
            }
        }
        let message = match proposal {
            // A waiting suggestion stays on screen until answered or expired.
            Some(p) => Some((p, 0.0)),
            None => self
                .shared
                .message
                .lock()
                .unwrap()
                .as_ref()
                .filter(|(t, _)| t.elapsed() < MESSAGE_TIME)
                .map(|(t, m)| (m.clone(), t.elapsed().as_secs_f32())),
        };
        let warp = self.shared.warp.load(Ordering::Relaxed);
        let paused = self.shared.paused.load(Ordering::Relaxed);
        let speed = self.shared.speed.load(Ordering::Relaxed) as f32 / 10.0;
        // Underruns and speed only count while running steadily at normal speed.
        if warp || paused || status.autostart {
            self.steady_since = Instant::now();
            self.under_base = status.underruns;
        } else if self.steady_since.elapsed() > Duration::from_secs(30) {
            // Forget old dropouts.
            self.steady_since = Instant::now() - Duration::from_secs(3);
            self.under_base = status.underruns;
        }
        let steady = self.steady_since.elapsed() > Duration::from_secs(3);
        let running = !warp && !paused && !status.autostart;
        let mut learned = None;
        let mut log_label = if warp {
            "warp"
        } else if paused {
            "paused"
        } else {
            "newest"
        }
        .to_string();
        let mut log_speed = 1.0;
        let plan = if running {
            let mut s = self.shared.sync.lock().unwrap();
            if !self.was_running {
                s.resume(t_acquire);
            }
            for f in &feedback {
                match *f {
                    presented::Feedback::Presented {
                        t,
                        refresh,
                        vsync,
                        hw_clock,
                        ..
                    } => s.on_presented(Some(t), refresh, (vsync, hw_clock), t_acquire),
                    presented::Feedback::Discarded { .. } => {
                        s.on_presented(None, None, (false, false), t_acquire)
                    }
                }
            }
            let plan = s.on_acquire(t_acquire);
            if self.present_log.active() {
                log_label = s.decision().to_string();
                log_speed = s.speed();
            }
            for n in s.take_notices() {
                // Demo mode: no "display: lock1 → blend" notices in the picture.
                if !demo() {
                    self.shared.notice(n);
                }
            }
            // badline picks the strategy itself (KC 2026-12-05); the setup is
            // only suggested when the runtime check had to step down repeatedly.
            if s.failures() >= TROUBLE_FAILURES
                && !self.setup_hinted
                && self.setup.is_none()
                && self.cfg.display.setup_prompt
            {
                self.setup_hinted = true;
                let chord = self
                    .cfg
                    .hotkeys
                    .chords(Hot::DisplaySetup)
                    .first()
                    .cloned()
                    .unwrap_or_else(|| "the VIDEO tab".into());
                self.shared.notice(format!(
                    "picture not quite smooth? {chord} opens the display setup"
                ));
            }
            learned = s.take_learned();
            plan
        } else {
            sync::Plan::Newest
        };
        if !running {
            self.vrr_slot = None;
        }
        self.was_running = running;
        if !steady {
            // Dropouts while the device starts up or speed settles don't count.
            self.under_base = status.underruns;
        }
        let facts = syscheck::Facts {
            dos_rom: status.dos_rom,
            has_audio: status.has_audio,
            audio_rate: status.audio_rate,
            recent_underruns: if steady {
                status.underruns.saturating_sub(self.under_base)
            } else {
                0
            },
            adapter: r.adapter.clone(),
            software_render: r.software,
            refresh_hz: self.refresh_hz,
            anti_stutter: self.cfg.video.anti_stutter,
            pads: self.pad_names.len(),
            numpad_joystick: self.cfg.input.numpad_joystick,
            speed: steady.then_some(speed),
            busy: self.shared.busy.load(Ordering::Relaxed) as f32 / 10.0,
        };
        // Nothing to judge before the emulation published its first status.
        let checks = if status.audio_rate == 0 {
            Vec::new()
        } else {
            syscheck::checks(&facts)
        };
        let pad_live: Vec<_> = (0..self.pad_names.len())
            .map(|n| self.pads.held(n))
            .collect();
        // Theme switched on the SYSTEM page (#144): new colours from this frame on.
        if theme::set(&self.cfg.ui.theme) {
            ui::apply_visuals(&self.egui_ctx);
        }
        if self.cfg.ui.easter_eggs {
            let at = status.at_prompt && !paused && !warp;
            if let Some(m) = self.eggs.prompt(at, self.shared.now()) {
                self.shared.notice(m.to_string());
            }
        }
        let hitboxes: Vec<(u8, egui::Rect)> = if self.cfg.video.hitboxes {
            let frame = self.shared.frames.lock().unwrap().back().cloned();
            let (px, py, pw, ph) = r.picture_rect();
            let [cx, cy, cw, ch] = r.crop_f32();
            let ppp = self.egui_ctx.pixels_per_point();
            let (sx, sy) = (pw / cw, ph / ch);
            frame.map_or_else(Vec::new, |f| {
                f.boxes
                    .iter()
                    .map(|b| {
                        let x = px + (b.x as f32 - cx) * sx;
                        let y = py + (b.y as f32 - cy) * sy;
                        let rect = egui::Rect::from_min_size(
                            egui::pos2(x, y) / ppp,
                            egui::vec2(b.w as f32 * sx, b.h as f32 * sy) / ppp,
                        );
                        (b.n, rect)
                    })
                    .collect()
            })
        } else {
            Vec::new()
        };
        let view = View {
            hitboxes: &hitboxes,
            scope: if self.cfg.audio.scope {
                self.shared.scope.lock().unwrap().clone()
            } else {
                None
            },
            spectrum: if self.cfg.audio.spectrum {
                self.shared.spectrum.lock().unwrap().clone()
            } else {
                None
            },
            checks: &checks,
            rom_sets: &self.rom_sets,
            status: &status,
            speed,
            fps: self.fps,
            sync: &self.sync_label,
            warp,
            paused,
            pads: &self.pad_names,
            pad_live: &pad_live,
            message: message.as_ref().map(|(m, _)| m.as_str()),
            message_left: message
                .as_ref()
                .map_or(0.0, |(_, age)| MESSAGE_TIME.as_secs_f32() - age),
            fullscreen: r.window.fullscreen().is_some(),
            setup: self.setup.is_some(),
            telemetry: &self.telemetry_lines,
            picture: {
                let (x, y, w, h) = r.picture_rect();
                let ppp = self.egui_ctx.pixels_per_point();
                egui::Rect::from_min_size(egui::pos2(x, y) / ppp, egui::vec2(w, h) / ppp)
            },
        };
        let raw = state.take_egui_input(&r.window);
        let mut actions = Vec::new();
        let mut rom_act = None;
        let mut setup_clicks = Vec::new();
        let mut setup_h = 0.0;
        let mut debug_cmds = Vec::new();
        let debug_snap = if self.inspector.open {
            self.shared.debug.lock().unwrap().clone()
        } else {
            None
        };
        let insp_palette = palette_rgb(&self.cfg.video.palette, status.model.is_ntsc());
        // egui may run the closure more than once per frame (multi-pass layout):
        // collect the actions of every pass.
        let out = self.egui_ctx.run_ui(raw, |ui| {
            let ctx = ui.ctx().clone();
            match &mut self.rom_dialog {
                Some(d) => {
                    if let Some(a) = d.show(&ctx) {
                        rom_act = Some(a);
                    }
                }
                None => {
                    if self.inspector.open {
                        let screen = ctx.content_rect();
                        let rect = egui::Rect::from_min_max(
                            egui::pos2(screen.right() - inspector::WIDTH, screen.top()),
                            screen.right_bottom(),
                        );
                        debug_cmds.extend(self.inspector.show(
                            &ctx,
                            rect,
                            debug_snap.as_deref(),
                            paused,
                            &insp_palette,
                        ));
                    }
                    actions.extend(self.ui.show(&ctx, &mut self.cfg, &view));
                    if let (Some(m), Some(i)) = (&self.setup, &setup_info) {
                        let (clicks, h) = setup::panel(&ctx, m, i);
                        setup_clicks.extend(clicks);
                        setup_h = h;
                    }
                }
            }
        });
        state.handle_platform_output(&r.window, out.platform_output);
        // egui wants another pass (layout settling, a click's result): keep drawing
        // while paused too.
        if out
            .viewport_output
            .get(&egui::ViewportId::ROOT)
            .is_some_and(|v| v.repaint_delay.is_zero())
        {
            self.dirty = true;
        }
        // The picture sits above the setup panel and left of the inspector.
        r.reserve_bottom = (setup_h * out.pixels_per_point).round() as u32;
        r.reserve_right = if self.inspector.open {
            (inspector::WIDTH * out.pixels_per_point).round() as u32
        } else {
            0
        };
        let paint = video::UiPaint {
            prims: self.egui_ctx.tessellate(out.shapes, out.pixels_per_point),
            delta: out.textures_delta,
            pixels_per_point: out.pixels_per_point,
        };

        let light = match plan {
            sync::Plan::Frame { light, .. } => light,
            _ => crate::timing::bfi::Light::FULL,
        };
        let shown = self.pick_frame(plan);
        if let Some(r) = &mut self.renderer {
            let capture = self.shared.window_capture.load(Ordering::Relaxed);
            if r.capture && !capture {
                r.stop_capture();
            }
            r.capture = capture;
            r.render(
                tex,
                shown.as_ref().map(|(a, b, w)| (&**a, &**b, *w)),
                light,
                self.cfg.display.bfi_compensation,
                paint,
            );
            if let Some(img) = r.take_captured() {
                *self.shared.window_frame.lock().unwrap() = Some(Arc::new(img));
            }
            self.presents += 1;
            if self.present_log.active() {
                self.present_log.push(
                    crate::timing::presentlog::Record {
                        seq: r.presents,
                        acquire: t_acquire,
                        flip: crate::timing::presentlog::Flip::Unknown,
                        strategy: log_label,
                        frames: shown.as_ref().map(|(a, b, w)| (a.n, b.n, *w)),
                        done: shown.as_ref().map(|(_, b, _)| b.at.as_secs_f64()),
                        speed: log_speed,
                        light,
                    },
                    self.shared.now(),
                );
            }
        }
        if let Some((title, n)) = &status.run_ahead_learned
            && self.cfg.machine.run_ahead_titles.get(title) != Some(n)
        {
            self.cfg.machine.run_ahead_titles.insert(title.clone(), *n);
            self.save_config();
        }
        if let Some((key, l, d)) = learned {
            let mut p = config::DisplayProfile::from_learned(&l, d.to_string());
            if let Some(old) = self.cfg.display.profiles.get(&key) {
                p.allow = old.allow.clone();
                p.decline = old.decline.clone();
            }
            self.cfg.display.profiles.insert(key, p);
            self.save_config();
        }
        let Some(r) = &self.renderer else {
            return;
        };
        let dt = self.stat_t.elapsed();
        if dt >= Duration::from_millis(500) {
            self.fps = self.presents as f32 / dt.as_secs_f32();
            self.refresh_hz = r
                .window
                .current_monitor()
                .and_then(|m| m.refresh_rate_millihertz())
                .map(|mhz| mhz as f32 / 1000.0);
            let mut title = match &status.program {
                Some(p) => format!("{p} – badline"),
                None => "badline".to_string(),
            };
            if paused {
                title.push_str(" – paused");
            } else if warp {
                title.push_str(" – warp");
            }
            if let Some((m, _)) = &message {
                title.push_str(" – ");
                title.push_str(m);
            }
            r.window.set_title(&title);
            (self.presents, self.stat_t) = (0, Instant::now());
            self.present_log.flush();
            let tel = self.shared.sync.lock().unwrap().telemetry(status.fill);
            self.sync_label = match tel.display_hz {
                Some(hz) => format!("{} {hz:.2} Hz", tel.strategy),
                None => tel.strategy.clone(),
            };
            self.telemetry_lines = if self.cfg.video.telemetry {
                let mut l = tel.lines();
                l.push(format!(
                    "audio     {}",
                    if status.keep_pitch {
                        "pitch kept (time stretch)"
                    } else {
                        "pitch follows speed"
                    }
                ));
                l
            } else {
                Vec::new()
            };
            if self.sync_stats {
                eprintln!(
                    "sync {} display {:?} Hz interval {:.3} ms jitter {:.3} ms speed {:+.3} % \
                     margin {:.1} ms late {} slips {} fill {}",
                    tel.strategy,
                    tel.display_hz.map(|h| (h * 1000.0).round() / 1000.0),
                    tel.interval_ms,
                    tel.jitter_ms,
                    tel.speed_dev * 100.0,
                    tel.margin_ms,
                    tel.late,
                    tel.slips,
                    tel.audio_fill
                );
                if let Some(p) = tel.presented {
                    eprintln!(
                        "  presented {:.3} Hz interval {:.3} ms jitter {:.3} ms vsync {:.0} % hw {:.0} % \
                         reported {:?} Hz discarded {}",
                        p.hz,
                        p.interval_ms,
                        p.jitter_ms,
                        p.vsync * 100.0,
                        p.hw_clock * 100.0,
                        p.reported_hz.map(|h| (h * 1000.0).round() / 1000.0),
                        p.discarded
                    );
                }
            }
        }
        if let Some(a) = rom_act {
            self.rom_action(event_loop, a);
        }
        for k in setup_clicks {
            self.setup_key(k);
        }
        for c in debug_cmds {
            self.send(Cmd::Debug(c));
        }
        self.handle_actions(event_loop, actions);
    }
}

impl ApplicationHandler for App {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.renderer.is_some() {
            return;
        }
        let model = self.cfg.machine.vic_model();
        let crop_name = if geometry::crop(&self.cfg.video.crop, model).is_ok() {
            self.cfg.video.crop.clone()
        } else {
            "visible".to_string()
        };
        let crop = geometry::crop(&crop_name, model).unwrap();
        let aspect = if self.cfg.video.force_43 {
            4.0 / 3.0 * crop.h as f64 / crop.w as f64
        } else {
            geometry::aspect(model)
        };
        let size = winit::dpi::LogicalSize::new(
            (crop.w as f64 * aspect * 2.0).round(),
            crop.h as f64 * 2.0,
        );
        let attrs = Window::default_attributes()
            .with_title("badline")
            .with_window_icon(desktop::window_icon())
            .with_inner_size(size);
        // App id = desktop file name: the compositor shows the entry's icon.
        #[cfg(target_os = "linux")]
        let attrs = winit::platform::wayland::WindowAttributesExtWayland::with_name(
            attrs,
            desktop::APP_ID,
            desktop::APP_ID,
        );
        let window = match event_loop.create_window(attrs) {
            Ok(w) => Arc::new(w),
            Err(e) => {
                self.error = Some(e.to_string());
                event_loop.exit();
                return;
            }
        };
        match pollster::block_on(video::Renderer::new(Arc::clone(&window), crop_name, model)) {
            Ok(mut r) => {
                let epoch = self.shared.epoch;
                r.feedback =
                    presented::PresentFeedback::new(&window, move || epoch.elapsed().as_secs_f64());
                if self.sync_stats {
                    eprintln!("presentation feedback: {}", r.feedback.is_some());
                }
                self.present_log.feedback = r.feedback.is_some();
                self.egui = Some(egui_winit::State::new(
                    self.egui_ctx.clone(),
                    egui::ViewportId::ROOT,
                    &window,
                    Some(window.scale_factor() as f32),
                    None,
                    Some(r.max_texture_side()),
                ));
                r.window.request_redraw();
                self.renderer = Some(r);
                self.apply_config();
                self.crt_power_on();
            }
            Err(e) => {
                self.error = Some(format!("graphics: {e}"));
                event_loop.exit();
            }
        }
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, _id: WindowId, event: WindowEvent) {
        if !matches!(event, WindowEvent::RedrawRequested) {
            self.dirty = true;
        }
        if matches!(
            event,
            WindowEvent::KeyboardInput {
                event: KeyEvent {
                    state: ElementState::Pressed,
                    ..
                },
                ..
            } | WindowEvent::MouseInput {
                state: ElementState::Pressed,
                ..
            }
        ) {
            self.confirm_mode();
        }
        // egui sees the mouse always, the keyboard only while it shows something
        // to type into.
        let ui_keys = self.ui.open
            || self.rom_dialog.is_some()
            || (self.inspector.open && self.egui_ctx.egui_wants_keyboard_input());
        if let (Some(state), Some(r)) = (&mut self.egui, &self.renderer)
            && (ui_keys || !matches!(event, WindowEvent::KeyboardInput { .. }))
        {
            let _ = state.on_window_event(&r.window, &event);
        }
        match event {
            WindowEvent::CloseRequested => {
                if self.tx.is_some() && !self.exit {
                    let st = self.status();
                    self.ui.request_quit(&st);
                    if !self.ui.prompting() {
                        event_loop.exit();
                    }
                } else {
                    event_loop.exit();
                }
            }
            WindowEvent::Resized(s) => {
                if let Some(r) = &mut self.renderer {
                    r.resize(s.width, s.height);
                }
                self.env_check = true;
                self.env_check_live = true;
            }
            WindowEvent::Moved(_) | WindowEvent::ScaleFactorChanged { .. } => {
                self.env_check = true;
                self.env_check_live = true;
            }
            WindowEvent::RedrawRequested => self.redraw(event_loop),
            WindowEvent::ModifiersChanged(m) => self.mods = m.state(),
            WindowEvent::KeyboardInput { event, .. } => self.key(&event),
            WindowEvent::Occluded(hidden) => {
                self.occluded = hidden;
                self.apply_mode_switch();
            }
            WindowEvent::Focused(false) => {
                // Keys released while unfocused never arrive: let go of everything.
                self.keyboard.clear();
                self.stop_rewind();
                self.send_keys();
                self.release_mouse();
                self.pen_buttons = [false; 2];
            }
            WindowEvent::CursorMoved { position, .. } => {
                self.cursor = Some((position.x as f32, position.y as f32));
            }
            WindowEvent::CursorLeft { .. } => self.cursor = None,
            // Touch (#21): a finger on the picture aims the light pen and holds its
            // button; lifting it takes the pen away (a pen held to the glass).
            WindowEvent::Touch(t) if self.pen_kind().is_some() => {
                use winit::event::TouchPhase;
                let down = matches!(t.phase, TouchPhase::Started | TouchPhase::Moved);
                self.cursor = down.then_some((t.location.x as f32, t.location.y as f32));
                self.pen_buttons[0] = down;
            }
            WindowEvent::MouseInput { state, button, .. } if self.tx.is_some() => {
                self.mouse_button(button, state == ElementState::Pressed);
            }
            WindowEvent::DroppedFile(path) if self.tx.is_some() => {
                self.cfg.add_recent(&path);
                self.save_config();
                let st = self.status();
                self.ui.request_open(&st, path);
            }
            _ => {}
        }
    }

    fn device_event(&mut self, _el: &ActiveEventLoop, id: DeviceId, event: DeviceEvent) {
        if let (Some(_), DeviceEvent::MouseMotion { delta }) = (self.grab, event)
            && *self.mouse_dev.get_or_insert(id) == id
        {
            self.mouse_motion.add(delta.0, delta.1);
        }
    }

    fn about_to_wait(&mut self, _event_loop: &ActiveEventLoop) {
        // kill, logout, Ctrl+C in the terminal: quit like closing the window but
        // without prompts (nobody is there to answer) – `exiting` gives the
        // display modes back.
        if quit_signal::received() {
            _event_loop.exit();
            return;
        }
        self.flush_mouse();
        self.flush_pen();
        self.gui_requests();
        if self.rewind_until.is_some_and(|t| Instant::now() >= t) {
            self.stop_rewind();
        }
        // Render continuously; presentation blocks on VSync. While paused the picture
        // stands still: redraw only after window events (input for the overlay,
        // resize, expose), so a paused emulator costs next to no CPU.
        let effects = self.renderer.as_ref().is_some_and(|r| r.effects_running());
        if self.shared.paused.load(Ordering::Relaxed) && !self.dirty && !effects {
            // Still listen to the pads (a pad button may resume), 20 times a second.
            if self.pads.poll() {
                self.pad_names = self.pads.names();
            }
            self.pad_buttons();
            self.apply_mode_switch();
            _event_loop.set_control_flow(winit::event_loop::ControlFlow::WaitUntil(
                Instant::now() + Duration::from_millis(50),
            ));
            return;
        }
        _event_loop.set_control_flow(winit::event_loop::ControlFlow::Wait);
        self.dirty = false;
        if let Some(r) = &self.renderer {
            r.window.request_redraw();
        }
    }

    /// `run_app` drops the event loop (winit's Wayland connection) before it
    /// returns: everything holding window-system objects must go here, while the
    /// display is still connected (presentation feedback proxies segfaulted in
    /// `wl_proxy_destroy` when dropped after `run_app`).
    fn exiting(&mut self, _event_loop: &ActiveEventLoop) {
        // Display modes and VRR back to what the desktop had (M13 S4).
        self.mode_guard = None;
        self.session_guard = None;
        self.system.lock().unwrap().restore_session();
        if let Some(r) = &mut self.renderer {
            r.feedback = None;
        }
        self.egui = None;
        self.renderer = None;
    }
}

/// Results of the updater's background jobs.
enum UpdateMsg {
    Checked(Result<Option<crate::update::Update>, String>),
    Installed(Result<(String, PathBuf), String>),
}

/// Termination signals end the event loop instead of the process (unix). The loop
/// wakes at least 20 times a second (paused) or every frame, which polls the flag.
pub(crate) mod quit_signal {
    use std::sync::atomic::{AtomicBool, Ordering};

    static RECEIVED: AtomicBool = AtomicBool::new(false);

    pub fn received() -> bool {
        RECEIVED.load(Ordering::Relaxed)
    }

    /// Quit as if a termination signal came (remote monitor `quit`).
    pub fn request() {
        RECEIVED.store(true, Ordering::Relaxed);
    }

    #[cfg(unix)]
    pub fn install() {
        extern "C" fn on_signal(_: libc::c_int) {
            // Only an atomic store: async-signal-safe.
            RECEIVED.store(true, Ordering::Relaxed);
        }
        let handler = on_signal as extern "C" fn(libc::c_int) as libc::sighandler_t;
        for sig in [libc::SIGTERM, libc::SIGINT, libc::SIGHUP] {
            // SAFETY: the handler only stores to an atomic.
            unsafe {
                libc::signal(sig, handler);
            }
        }
    }

    #[cfg(not(unix))]
    pub fn install() {}
}

/// RGB values of the configured palette (Colodore if the name is unknown).
fn palette_rgb(name: &str, ntsc: bool) -> [[u8; 3]; 16] {
    use badline_core::c64::palette::for_machine;
    for_machine(name, ntsc).unwrap_or_else(|| for_machine("colodore", ntsc).unwrap())
}

/// Menu step of a pad button (directions come from [`App::menu_pad_dirs`]).
fn menu_button(b: gilrs::Button) -> Option<ui::menu::Nav> {
    use gilrs::Button as B;
    use ui::menu::Nav;
    Some(match b {
        B::South | B::Start => Nav::Accept,
        B::East | B::Select => Nav::Back,
        B::West | B::North => Nav::More,
        B::LeftTrigger => Nav::PrevTab,
        B::RightTrigger => Nav::NextTab,
        B::LeftTrigger2 => Nav::PageUp,
        B::RightTrigger2 => Nav::PageDown,
        _ => return None,
    })
}
