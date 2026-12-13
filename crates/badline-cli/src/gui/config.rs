//! Frontend settings, stored as TOML in the platform config directory
//! (`~/.config/badline/config.toml`, macOS Application Support, `%APPDATA%`).
//! Missing or unknown fields fall back to defaults, so old files keep loading.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// Recent files kept in the config.
pub const MAX_RECENT: usize = 12;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum KeyboardMode {
    /// The character the host layout produces is typed (C64 SHIFT set as needed).
    #[default]
    Symbolic,
    /// PC keys by position (US names) → the C64 key in the same place.
    Positional,
    /// Original C64 keyboard on a Keyrah V2 (emulator switch position).
    Keyrah,
}

impl KeyboardMode {
    pub const ALL: [KeyboardMode; 3] = [
        KeyboardMode::Symbolic,
        KeyboardMode::Positional,
        KeyboardMode::Keyrah,
    ];

    pub fn label(self) -> &'static str {
        match self {
            KeyboardMode::Symbolic => "Symbolic",
            KeyboardMode::Positional => "Positional",
            KeyboardMode::Keyrah => "Keyrah",
        }
    }
}

/// Keymap overrides (#16): per keyboard mode, PC key name (`keymap::PC_KEYS`) →
/// C64 target (`keymap::parse_target`: key name, `SHIFT+<key>`, `RESTORE`, `NONE`).
/// They lie on top of the mode's own map.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct KeymapConfig {
    pub symbolic: BTreeMap<String, String>,
    pub positional: BTreeMap<String, String>,
    pub keyrah: BTreeMap<String, String>,
}

impl KeymapConfig {
    pub fn get(&self, mode: KeyboardMode) -> &BTreeMap<String, String> {
        match mode {
            KeyboardMode::Symbolic => &self.symbolic,
            KeyboardMode::Positional => &self.positional,
            KeyboardMode::Keyrah => &self.keyrah,
        }
    }

    pub fn get_mut(&mut self, mode: KeyboardMode) -> &mut BTreeMap<String, String> {
        match mode {
            KeyboardMode::Symbolic => &mut self.symbolic,
            KeyboardMode::Positional => &mut self.positional,
            KeyboardMode::Keyrah => &mut self.keyrah,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum DriveMode {
    Off,
    /// Cycle-exact 1541 (needs the DOS ROM).
    #[default]
    True1541,
    /// Virtual IEC device (host folder or image, optional KERNAL traps).
    Virtual,
}

impl DriveMode {
    pub const ALL: [DriveMode; 3] = [DriveMode::Off, DriveMode::True1541, DriveMode::Virtual];

    pub fn label(self) -> &'static str {
        match self {
            DriveMode::Off => "off",
            DriveMode::True1541 => "1541",
            DriveMode::Virtual => "virtual",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct VideoConfig {
    /// visible (384×272), full (504×312), window (320×200) or smart (#27: the
    /// screen plus whatever is drawn into the border, eased).
    pub crop: String,
    /// Stretch the picture to 4:3 instead of the true pixel aspect.
    pub force_43: bool,
    /// CRT look (#22/#4, `crt::PRESETS`): off (sharp pixels), 1084s, tv, pvm, soft.
    pub crt: String,
    /// Anti-Micro-Stuttering: blend 50 Hz frames to the display rate (config key
    /// `anti_stutter`; the old key `blend` is still read).
    #[serde(alias = "blend")]
    pub anti_stutter: bool,
    pub integer_scale: bool,
    pub status_line: bool,
    /// On-screen display: messages and warp/pause badges in the picture.
    pub osd: bool,
    /// Display telemetry box in the picture (strategy, rates, jitter, speed).
    pub telemetry: bool,
    /// Colour palette: "colodore" (the model for the machine's video standard),
    /// "colodore-ntsc" (always the NTSC decoding) or "pepto".
    pub palette: String,
    /// Folder for screenshots (Ctrl+F11); none = [`default_screenshot_dir`].
    pub screenshot_dir: Option<PathBuf>,
    /// Instant replay (#56): keep the last `replay_secs` seconds (0 = off).
    pub replay_secs: u32,
    /// Interlace blender (#26): show pixels that flicker between two colours as
    /// their mix.
    pub interlace_blend: bool,
    /// CRT looks (#29): power-on animation with degauss at start and power cycle.
    pub crt_power_on: bool,
    /// Videos show the window as it is (menus, panels, scope, CRT look) instead of
    /// the C64 picture alone.
    pub record_window: bool,
    /// Sprite hitboxes (#94) over the picture.
    pub hitboxes: bool,
    /// Layer effects (#24): preset name (`gui::layerfx::NAMES`, "off" = none).
    pub layers: String,
    /// Custom layer effect: brightness / saturation in percent for border,
    /// background, text & graphics, sprites.
    pub layer_custom: crate::gui::layerfx::Values,
}

impl Default for VideoConfig {
    fn default() -> Self {
        VideoConfig {
            crop: "visible".into(),
            force_43: false,
            crt: "off".into(),
            anti_stutter: true,
            integer_scale: false,
            status_line: true,
            osd: true,
            telemetry: false,
            palette: "colodore".into(),
            screenshot_dir: None,
            replay_secs: crate::replay::DEFAULT_SECONDS,
            interlace_blend: true,
            crt_power_on: true,
            record_window: false,
            hitboxes: false,
            layers: "off".into(),
            layer_custom: crate::gui::layerfx::NEUTRAL,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AudioConfig {
    /// 0..=100 %.
    pub volume: u8,
    pub mute: bool,
    /// Board output stage: "auto", "250407", "250469" or "off".
    pub board: String,
    /// 8580 digi boost (mixer DC hardware mod).
    pub digiboost: bool,
    /// Keep the pitch when the emulation speed follows the display (WSOLA time
    /// stretch); off: the pitch follows the speed (≤ ±1 %).
    pub keep_pitch: bool,
    /// SID oscilloscope (#39) over the picture.
    pub scope: bool,
    /// Spectrum display (#40) over the picture.
    pub spectrum: bool,
    /// Voice panorama (#40): stereo output with each voice at its place.
    pub stereo: bool,
    /// Extra SID chips in stereo (first SID left, second right); off: summed.
    pub sid_stereo: bool,
    /// Place per voice in percent, −100 (left) … 100 (right).
    pub pan: [i8; 3],
}

impl AudioConfig {
    pub fn board(&self) -> badline_core::c64::sid::Board {
        badline_core::c64::sid::Board::parse(&self.board).unwrap_or_default()
    }
}

impl Default for AudioConfig {
    fn default() -> Self {
        AudioConfig {
            volume: 100,
            mute: false,
            board: "auto".into(),
            digiboost: false,
            keep_pitch: false,
            scope: false,
            spectrum: false,
            stereo: false,
            sid_stereo: true,
            pan: [-60, 0, 60],
        }
    }
}

/// Jukebox (#43).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct MusicConfig {
    /// Tune folder (HVSC); `None` = the downloaded one in the data folder.
    pub dir: Option<PathBuf>,
    pub shuffle: bool,
    /// "off", "list" or "song".
    pub repeat: String,
    /// Play each tune on the chip it asks for (6581/8580) instead of the chosen one.
    pub tune_chip: bool,
    /// Seconds for songs without a known length (0 = until skipped).
    pub default_secs: u32,
    /// Mini player over the picture while a tune plays (Alt+J).
    pub mini: bool,
    /// Music visuals over the picture while a tune plays (#45, Alt+Shift+J).
    pub visuals: bool,
}

impl Default for MusicConfig {
    fn default() -> Self {
        MusicConfig {
            dir: None,
            shuffle: false,
            repeat: "off".into(),
            tune_chip: true,
            default_secs: 180,
            mini: false,
            visuals: true,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DrivesConfig {
    pub drive8: DriveMode,
    pub drive9: DriveMode,
    /// KERNAL LOAD/SAVE traps for virtual drives.
    pub traps: bool,
    /// The PC drive on the Greaseweazle (#70): 48 = 360 KB (one cylinder per
    /// track), 96 = 1.2 MB (half tracks), 0 = not set. Writing an image needs it –
    /// a wrong pitch scrambles the disk.
    pub gw_tpi: u16,
    /// How a real disk is used (M54 S6): in real time (the real head follows the
    /// emulated one, no warp) or read completely first (then from memory).
    pub gw_access: GwAccess,
    /// Parallel-cable speeder on drive 8 (M54 S4): its KERNAL, drive ROM and the
    /// user-port cable.
    pub speeder: Speeder,
}

/// How the emulated 1541 uses a real disk in the Greaseweazle drive.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum GwAccess {
    /// The real head follows the emulated one; what passes under it is read live,
    /// writes go out at once. The machine runs in real time.
    #[default]
    Realtime,
    /// The whole disk is read first and served from memory; writes go back in the
    /// background. Warp works.
    Cache,
}

/// Parallel-cable speeders (C64 KERNAL + 1541 DOS + user-port cable).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Speeder {
    #[default]
    Off,
    DolphinDos,
    SpeedDos,
    /// The cable alone, stock ROMs (parallel copiers bring their own drive code).
    Cable,
}

impl Speeder {
    pub const ALL: [Speeder; 4] = [
        Speeder::Off,
        Speeder::DolphinDos,
        Speeder::SpeedDos,
        Speeder::Cable,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Speeder::Off => "off",
            Speeder::DolphinDos => "DolphinDOS 2",
            Speeder::SpeedDos => "SpeedDOS Plus",
            Speeder::Cable => "cable only",
        }
    }

    pub fn model(self) -> Option<crate::roms::DriveModel> {
        match self {
            Speeder::Off => None,
            Speeder::DolphinDos => Some(crate::roms::DriveModel::DolphinDos),
            Speeder::SpeedDos => Some(crate::roms::DriveModel::SpeedDos),
            Speeder::Cable => Some(crate::roms::DriveModel::Ii),
        }
    }

    pub fn rom_set(self) -> Option<crate::roms::RomSet> {
        match self {
            Speeder::Off | Speeder::Cable => None,
            Speeder::DolphinDos => Some(crate::roms::RomSet::DolphinDos),
            Speeder::SpeedDos => Some(crate::roms::RomSet::SpeedDos),
        }
    }
}

impl Default for DrivesConfig {
    fn default() -> Self {
        DrivesConfig {
            drive8: DriveMode::True1541,
            drive9: DriveMode::Off,
            traps: true,
            gw_tpi: 0,
            gw_access: GwAccess::Realtime,
            speeder: Speeder::Off,
        }
    }
}

impl DrivesConfig {
    /// The Greaseweazle drive's pitch (true = 96 TPI), when set.
    pub fn gw_tpi96(&self) -> Option<bool> {
        match self.gw_tpi {
            48 => Some(false),
            96 => Some(true),
            _ => None,
        }
    }

    /// How a live disk finds the pitch: from the disk, the setting for blank ones.
    pub fn gw_pitch(&self) -> crate::gw::live::Pitch {
        use crate::gw::live::Pitch;
        self.gw_tpi96().map_or(Pitch::Detect, Pitch::DetectOr)
    }

    pub fn mode(&self, device: u8) -> DriveMode {
        if device == 9 {
            self.drive9
        } else {
            self.drive8
        }
    }

    pub fn set_mode(&mut self, device: u8, mode: DriveMode) {
        if device == 9 {
            self.drive9 = mode;
        } else {
            self.drive8 = mode;
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct InputConfig {
    pub keyboard: KeyboardMode,
    /// Numpad as a joystick (8/2/4/6, fire 5/0/right Ctrl) in the port pad 1 uses.
    pub numpad_joystick: bool,
    /// Pad 1 → port 1 instead of port 2 (F9).
    pub swap_ports: bool,
    /// POT device in control port 1 / 2: "none", "paddles", "mouse", "koala" (M6d).
    /// A 1351 or paddles are driven by the host mouse once a click captures it.
    pub port_devices: [String; 2],
    /// Host mouse speed for the 1351/paddles in percent (100 = one 1351 step per
    /// host pixel).
    pub mouse_speed: u16,
    /// Light pen / gun in control port 1 on the host mouse (#21): "off" or a pen
    /// kind (`gui::pen::NAMES`).
    pub lightpen: String,
}

impl Default for InputConfig {
    fn default() -> Self {
        InputConfig {
            keyboard: KeyboardMode::default(),
            numpad_joystick: false,
            swap_ports: false,
            port_devices: Default::default(),
            mouse_speed: 100,
            lightpen: "off".into(),
        }
    }
}

impl InputConfig {
    pub fn port_device(&self, port: usize) -> badline_core::c64::input::PotDevice {
        badline_core::c64::input::PotDevice::by_name(&self.port_devices[port]).unwrap_or_default()
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct MachineConfig {
    /// SID chip: "6581" or "8580" (applied at the next power cycle).
    pub sid: String,
    /// Second SID chip: "off" or its address ("d420", "d500", "de00", "df00" …),
    /// fitted at once.
    pub sid2: String,
    /// Second SID's model: "same" (as the first), "6581" or "8580".
    pub sid2_model: String,
    /// VIC-II chip = machine preset: "6569" (C64 PAL), "8565" (C64C PAL), "6567R8"
    /// (NTSC), "6567R56A" (NTSC old), "8562" (C64C NTSC); applied at the next power
    /// cycle (the GUI remembers the last preset).
    pub vic: String,
    /// Save the machine on quit and continue there at the next start without a file.
    pub resume: bool,
    /// Warp while a program loads from disk or tape and the picture stays calm.
    pub auto_warp: bool,
    /// Disk sets (#74): put in the disk or side the program asks for.
    pub auto_disk_swap: bool,
    /// Run-ahead (#35): frames the picture is computed ahead of the machine (0 = off,
    /// up to 4) – cuts the input lag of programs that react that many frames late.
    /// Used when `run_ahead_auto` is off.
    pub run_ahead: u32,
    /// Automatic run-ahead (#148): measure each program's input lag at its first
    /// input changes and use that.
    pub run_ahead_auto: bool,
    /// Levels measured by the automatic run-ahead, by program name.
    pub run_ahead_titles: std::collections::BTreeMap<String, u32>,
    /// Rewind (#49): keep the last `rewind_seconds` of play.
    pub rewind: bool,
    pub rewind_secs: u32,
    /// Auto detection (#132): joystick port, PAL/NTSC, real 1541, paddles, keyboard,
    /// light pen.
    pub detect: super::detect::DetectConfig,
}

impl Default for MachineConfig {
    fn default() -> Self {
        MachineConfig {
            sid: "6581".into(),
            sid2: "off".into(),
            sid2_model: "same".into(),
            vic: "6569".into(),
            resume: true,
            auto_warp: true,
            auto_disk_swap: true,
            run_ahead: 0,
            run_ahead_auto: true,
            run_ahead_titles: Default::default(),
            rewind: true,
            rewind_secs: super::rewind::DEFAULT_SECONDS,
            detect: Default::default(),
        }
    }
}

impl MachineConfig {
    /// Run-ahead setting for the emulation: `None` = automatic.
    pub fn run_ahead_mode(&self) -> Option<u32> {
        (!self.run_ahead_auto).then_some(self.run_ahead.min(4))
    }

    /// Hotkey order: off → auto → 1 → 2 → 3 → 4 → off.
    pub fn cycle_run_ahead(&mut self) {
        (self.run_ahead_auto, self.run_ahead) = match (self.run_ahead_auto, self.run_ahead) {
            (true, _) => (false, 1),
            (false, 0) => (true, 0),
            (false, n) if n >= 4 => (false, 0),
            (false, n) => (false, n + 1),
        };
    }

    /// Rewind buffer length (0 = off).
    pub fn rewind_seconds(&self) -> u32 {
        if self.rewind {
            self.rewind_secs.clamp(5, 300)
        } else {
            0
        }
    }

    pub fn sid_model(&self) -> badline_core::c64::sid::SidModel {
        badline_core::c64::sid::SidModel::parse(&self.sid).unwrap_or_default()
    }

    /// Second SID: address and model (`None` = same as the first); `None` = none.
    pub fn sid2(&self) -> Option<(u16, Option<badline_core::c64::sid::SidModel>)> {
        let base = badline_core::c64::sids::parse_base(&self.sid2)?;
        Some((
            base,
            badline_core::c64::sid::SidModel::parse(&self.sid2_model),
        ))
    }

    pub fn vic_model(&self) -> badline_core::c64::vic::VicModel {
        badline_core::c64::vic::VicModel::by_name(&self.vic).unwrap_or_default()
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct UiConfig {
    /// Show the hotkey card for a few seconds after start.
    pub start_hints: bool,
    /// Linux: keep an app menu entry for this binary (added at start).
    pub app_menu: bool,
    /// Little jokes about Commodore and the 80s as notices (#146).
    pub easter_eggs: bool,
    /// Colours of menu, OSD and status line (#144): "c64", "cyberpunk", "pinup",
    /// "matteblack" (`gui::theme::THEMES`).
    pub theme: String,
}

impl Default for UiConfig {
    fn default() -> Self {
        UiConfig {
            start_hints: true,
            app_menu: true,
            easter_eggs: true,
            theme: "c64".into(),
        }
    }
}

/// Display timing (M13): strategy override and what was measured per environment.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DisplayConfig {
    /// "auto", or a strategy to use whenever possible: "vrr", "lock", "cadence",
    /// "blend"; "free" = never follow the display (steady sound first).
    pub sync: String,
    /// Fullscreen may switch the display to a matching mode (50/100 Hz …); the
    /// desktop mode comes back when fullscreen ends. On Wayland desktops only where
    /// the user allowed it in the display setup (profile `allow`).
    pub match_refresh: bool,
    /// Per environment (`<connector> <monitor>|<mode>|window|fullscreen`).
    pub profiles: std::collections::BTreeMap<String, DisplayProfile>,
    /// Suggest the display setup when the runtime check had to step down
    /// repeatedly (badline picks the strategy itself; the setup never opens alone).
    pub setup_prompt: bool,
    /// The display setup ran once.
    pub setup_seen: bool,
    /// Black frame insertion on fixed refresh rates with ≥ 2 refreshes per C64
    /// frame (100 Hz, 150 Hz …; flickers).
    pub bfi: bool,
    /// How much of the brightness BFI loses is given back (0 = none, 1 = all in
    /// theory, up to 2 for slow panels; bright colours clip).
    pub bfi_compensation: f32,
    /// BFI with ≥ 4 refreshes per frame (200 Hz+) as a rolling scan (experimental).
    pub rolling_scan: bool,
    /// Switch the display to the best mode by itself, also for a window, for as
    /// long as badline is on it (M20, #149).
    pub auto_mode: bool,
    /// Rates the display does not list, per display (`<connector> <monitor>`):
    /// confirmed by the user or found not to work.
    #[serde(skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub own_modes: std::collections::BTreeMap<String, OwnModes>,
}

/// Unlisted refresh rates tried on one display (M20).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct OwnModes {
    /// The user saw a picture.
    pub confirmed: Vec<f64>,
    /// Not confirmed in time, or the display did not run at the rate.
    pub bad: Vec<f64>,
}

impl OwnModes {
    pub fn has(list: &[f64], hz: f64) -> bool {
        list.iter().any(|r| (r - hz).abs() < 0.05)
    }
}

impl Default for DisplayConfig {
    fn default() -> Self {
        DisplayConfig {
            sync: "auto".into(),
            match_refresh: true,
            profiles: Default::default(),
            setup_prompt: true,
            setup_seen: false,
            bfi: false,
            bfi_compensation: 1.0,
            rolling_scan: true,
            auto_mode: true,
            own_modes: Default::default(),
        }
    }
}

impl DisplayConfig {
    /// `sync = "free"`: never follow the display (see `timing::Prefs::free`).
    pub fn free(&self) -> bool {
        self.sync == "free"
    }

    pub fn force(&self) -> Option<crate::timing::Kind> {
        crate::timing::Kind::by_name(&self.sync)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DisplayProfile {
    /// Measured refresh rate (Hz).
    pub refresh: Option<f64>,
    /// Strategies that did not hold here ("vrr", "lock", …).
    pub failed: Vec<String>,
    /// The strategy last used (informational).
    pub strategy: String,
    /// Strategy confirmed in the display setup ("lock", "blend", …) when it
    /// differs from the automatic choice.
    pub force: Option<String>,
    /// Deadline margin before the VSync (ms), tuned in the display setup.
    pub margin_ms: Option<f64>,
    /// Strategies judged as judder/tearing in the display setup's test assistant.
    pub excluded: Vec<String>,
    /// System changes the user allowed here ("mode": switch the display mode on
    /// entering fullscreen; M13 S4).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub allow: Vec<String>,
    /// Proposed system changes the user declined here ("mode", "vrr").
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub decline: Vec<String>,
    /// Read and dropped: early M20 builds copied the bad rates of
    /// `own_modes` here (they live there only).
    #[serde(default, skip_serializing)]
    pub bad_modes: Vec<f64>,
}

impl DisplayProfile {
    pub fn learned(&self) -> crate::timing::host::Learned {
        crate::timing::host::Learned {
            refresh: self.refresh,
            failed: self
                .failed
                .iter()
                .filter_map(|k| crate::timing::Kind::by_name(k))
                .collect(),
            force: self.force.as_deref().and_then(crate::timing::Kind::by_name),
            margin: self.margin_ms.map(|m| m / 1e3),
            excluded: self
                .excluded
                .iter()
                .filter_map(|k| crate::timing::Kind::by_name(k))
                .collect(),
            bad_modes: Vec::new(),
        }
    }

    pub fn from_learned(l: &crate::timing::host::Learned, strategy: String) -> Self {
        DisplayProfile {
            refresh: l.refresh,
            failed: l.failed.iter().map(|k| k.name().to_string()).collect(),
            strategy,
            force: l.force.map(|k| k.name().to_string()),
            margin_ms: l.margin.map(|m| (m * 1e4).round() / 10.0),
            excluded: l.excluded.iter().map(|k| k.name().to_string()).collect(),
            ..DisplayProfile::default()
        }
    }
}

/// Modem (#77/#78): where it sits and the phone book for short numbers.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ModemConfig {
    /// "off", "userport", "swiftlink" ($DE00) or "swiftlink-df" ($DF00).
    pub interface: String,
    /// Dial and handshake sounds when a call starts.
    pub sound: bool,
    pub phonebook: Vec<crate::modem_net::Entry>,
}

impl Default for ModemConfig {
    fn default() -> Self {
        ModemConfig {
            interface: "off".into(),
            sound: true,
            phonebook: default_phonebook(),
        }
    }
}

/// Popular PETSCII BBSes that answered with a PETSCII greeting on 2026-12-05
/// (Telnet BBS Guide and others; boards come and go – the phone book is the
/// user's to edit). Same list as the terminal's default (`terminal.asm`).
fn default_phonebook() -> Vec<crate::modem_net::Entry> {
    [
        ("Particles! BBS", "particlesbbs.dyndns.org:6400"),
        ("The Hidden", "the-hidden.hopto.org:64128"),
        ("Rapid Fire BBS", "rapidfire.hopto.org:64128"),
        ("Borderline BBS", "borderlinebbs.dyndns.org:6400"),
        ("C64 Ultimate Club", "c64u.club:6400"),
        ("Word BBS", "wordbbs.hopto.org:64128"),
        ("Cottonwood BBS (Color 64)", "cottonwoodbbs.dyndns.org:6502"),
        ("Citadel 64 (Color 64)", "citadel64.thejlab.com:6400"),
        ("Syd Bolton's PHII (1980s)", "bbs.sydbolton.ca:6502"),
        ("NeuraWeb", "petscii.neuraweb.io:6400"),
        ("Tacopronto (Synchronet)", "tacopronto.bbs.io:2064"),
        ("CIB (Image BBS 64)", "cib.dyndns.org:6404"),
        ("P2I Lab (EN/FR)", "bbs.p2i-lab.com:6400"),
        ("Retro Campus", "bbs.retrocampus.com:23"),
    ]
    .into_iter()
    .map(|(name, host)| crate::modem_net::Entry {
        name: name.into(),
        host: host.into(),
        number: String::new(),
    })
    .collect()
}

/// WiC64 (#61): plugged in or not and what its flash holds.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Wic64Config {
    pub plugged: bool,
    /// "AA:BB:CC:DD:EE:FF"; generated once (locally administered) when empty.
    pub mac: String,
    /// Security token appended to `%mac` (the portal's login identity).
    pub token: String,
    pub server: String,
    /// GMT offset in seconds (set by the C64 programs' time zone menus).
    pub gmt_offset: i32,
}

impl Default for Wic64Config {
    fn default() -> Self {
        Wic64Config {
            plugged: false,
            mac: String::new(),
            token: String::new(),
            server: crate::wic64_net::DEFAULT_SERVER.into(),
            gmt_offset: 0,
        }
    }
}

impl Wic64Config {
    /// The module's settings; generates the MAC on first use (then save the config).
    pub fn settings(&mut self) -> crate::wic64_net::Settings {
        let mut s = crate::wic64_net::Settings::generate();
        match crate::wic64_net::Settings::parse_mac(&self.mac) {
            Some(m) => s.mac = m,
            None => self.mac = s.mac_string(),
        }
        s.token = self.token.clone();
        s.server = self.server.clone();
        s.gmt_offset = self.gmt_offset;
        s
    }

    /// Take over what the module changed (server, time zone, token).
    pub fn update(&mut self, s: &crate::wic64_net::Settings) {
        self.token = s.token.clone();
        self.server = s.server.clone();
        self.gmt_offset = s.gmt_offset;
    }
}

impl ModemConfig {
    pub fn interface(&self) -> Option<badline_core::c64::modem::Interface> {
        badline_core::c64::modem::Interface::from_name(&self.interface)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub ui: UiConfig,
    pub hotkeys: super::hotkeys::HotkeyConfig,
    pub machine: MachineConfig,
    pub input: InputConfig,
    /// Keymap overrides per keyboard mode (#16).
    pub keymap: KeymapConfig,
    /// Gamepad mappings per pad model name (#15); models without one use the
    /// default mapping.
    pub pads: std::collections::BTreeMap<String, super::padmap::PadMap>,
    pub video: VideoConfig,
    pub display: DisplayConfig,
    pub audio: AudioConfig,
    /// Jukebox (#43).
    pub music: MusicConfig,
    pub drives: DrivesConfig,
    pub modem: ModemConfig,
    pub wic64: Wic64Config,
    /// ROM directory chosen in the ROM dialog (else the usual lookup).
    pub roms: Option<PathBuf>,
    /// Most recent first.
    pub recent: Vec<PathBuf>,
    /// Folder the file browser opens in.
    pub last_dir: Option<PathBuf>,
}

impl Config {
    /// The mapping of a pad model (its own or the default).
    pub fn pad_map(&self, model: &str) -> super::padmap::PadMap {
        self.pads.get(model).cloned().unwrap_or_default()
    }

    /// Platform config file path.
    pub fn path() -> PathBuf {
        config_dir().join("config.toml")
    }

    /// Load from `path`; a missing file gives defaults, a broken one defaults plus an
    /// error message (the file is left alone until the next save).
    pub fn load(path: &Path) -> (Config, Option<String>) {
        match std::fs::read_to_string(path) {
            Ok(s) => match toml::from_str(&s) {
                Ok(c) => (c, None),
                Err(e) => (
                    Config::default(),
                    Some(format!("{}: {e} – using defaults", path.display())),
                ),
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => (Config::default(), None),
            Err(e) => (
                Config::default(),
                Some(format!("{}: {e} – using defaults", path.display())),
            ),
        }
    }

    pub fn save(&self, path: &Path) -> Result<(), String> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        }
        let s = toml::to_string_pretty(self).map_err(|e| e.to_string())?;
        // Write a sibling and rename: a crash never leaves half a file.
        let tmp = path.with_extension("toml.tmp");
        std::fs::write(&tmp, s).map_err(|e| format!("{}: {e}", tmp.display()))?;
        std::fs::rename(&tmp, path).map_err(|e| format!("{}: {e}", path.display()))
    }

    /// Put `file` at the top of the recent list.
    pub fn add_recent(&mut self, file: &Path) {
        let file = file.canonicalize().unwrap_or_else(|_| file.to_path_buf());
        self.recent.retain(|p| *p != file);
        self.recent.insert(0, file.clone());
        self.recent.truncate(MAX_RECENT);
        if let Some(dir) = file.parent() {
            self.last_dir = Some(dir.to_path_buf());
        }
    }
}

impl VideoConfig {
    /// Instant replay buffer length (0 = off, at most 2 minutes).
    pub fn replay_seconds(&self) -> u32 {
        self.replay_secs.min(120)
    }

    pub fn screenshot_dir(&self) -> PathBuf {
        self.screenshot_dir
            .clone()
            .unwrap_or_else(default_screenshot_dir)
    }
}

/// `Pictures/badline` in the home folder (all platforms).
pub fn default_screenshot_dir() -> PathBuf {
    let home = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
        .unwrap_or_default();
    home.join("Pictures").join("badline")
}

/// The first free `badline-NNNN.png` in `dir`.
pub fn next_screenshot(dir: &Path) -> PathBuf {
    (1..)
        .map(|n| dir.join(format!("badline-{n:04}.png")))
        .find(|p| !p.exists())
        .unwrap()
}

pub use crate::util::{config_dir, data_dir};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip() {
        let mut c = Config::default();
        c.input.keyboard = KeyboardMode::Keyrah;
        c.input.numpad_joystick = true;
        c.video.crop = "full".into();
        c.audio.volume = 40;
        c.drives.drive9 = DriveMode::Virtual;
        c.recent.push("/tmp/a.d64".into());
        let s = toml::to_string_pretty(&c).unwrap();
        assert_eq!(toml::from_str::<Config>(&s).unwrap(), c);
        assert!(s.contains("keyboard = \"keyrah\""), "{s}");
        assert!(s.contains("drive9 = \"virtual\""), "{s}");
    }

    #[test]
    fn partial_and_unknown_fields_load() {
        let c: Config = toml::from_str(
            "future_option = 3\n[video]\nblend = false\n[input]\nkeyboard = \"positional\"\n",
        )
        .unwrap();
        assert!(!c.video.anti_stutter);
        assert_eq!(c.video.crop, "visible");
        assert_eq!(c.input.keyboard, KeyboardMode::Positional);
        assert_eq!(c.drives, DrivesConfig::default());
    }

    #[test]
    fn load_save_files() {
        let dir = std::env::temp_dir().join(format!("badline-cfg-{}", std::process::id()));
        let path = dir.join("sub/config.toml");
        let (c, err) = Config::load(&path);
        assert_eq!((c, err), (Config::default(), None));
        let mut c = Config::default();
        c.audio.mute = true;
        c.save(&path).unwrap();
        assert_eq!(Config::load(&path), (c, None));
        std::fs::write(&path, "video = 3").unwrap();
        let (c, err) = Config::load(&path);
        assert_eq!(c, Config::default());
        assert!(err.is_some());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn recent_list_moves_to_front_and_is_bounded() {
        let mut c = Config::default();
        for i in 0..20 {
            c.add_recent(Path::new(&format!("/nonexistent/f{i}.prg")));
        }
        c.add_recent(Path::new("/nonexistent/f10.prg"));
        assert_eq!(c.recent.len(), MAX_RECENT);
        assert_eq!(c.recent[0], Path::new("/nonexistent/f10.prg"));
        assert_eq!(
            c.recent.iter().filter(|p| p.ends_with("f10.prg")).count(),
            1
        );
        assert_eq!(c.last_dir.as_deref(), Some(Path::new("/nonexistent")));
    }
}
