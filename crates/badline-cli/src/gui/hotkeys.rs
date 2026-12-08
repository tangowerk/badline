//! Rebindable hotkeys: every frontend action can sit on a key chord and/or a gamepad
//! button. Bindings live in the config as text ("Ctrl+F12", "Select") so they stay
//! readable and editable by hand. Mind the keyboard maps: left Ctrl is the C= key in
//! the symbolic and positional maps, so a Ctrl+letter chord hides C=+letter.

use std::collections::BTreeMap;

use egui_winit::winit::keyboard::{KeyCode, ModifiersState};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Hot {
    Menu,
    Warp,
    Fullscreen,
    SwapPorts,
    Reset,
    PowerCycle,
    Pause,
    Screenshot,
    Paste,
    TapePlay,
    TapeStop,
    /// Picture area: visible → full → window (zooms the border away).
    CycleCrop,
    /// Colour palette: Colodore → Pepto.
    CyclePalette,
    CycleCrt,
    /// Display setup (test program, strategy A/B, latency) on / off.
    DisplaySetup,
    /// Black frame insertion on / off.
    Bfi,
    /// Display telemetry box on / off.
    Telemetry,
    /// Save the machine as a new entry of the state list.
    SaveState,
    /// Load the n-th newest state (1 = newest).
    LoadState(u8),
    /// Output volume +10 %.
    VolumeUp,
    /// Output volume −10 %.
    VolumeDown,
    /// Sound on / off.
    Mute,
    /// Capture / release the host mouse for a 1351 or paddles (#20).
    MouseCapture,
    /// Rip graphics and music of the running program (#92).
    Rip,
    /// Rewind while held (#49; on a pad: press to start, press again to stop).
    Rewind,
    /// Run-ahead frames: 0 → 1 → … → 4 → 0 (#35).
    CycleRunAhead,
    /// Video recording start / stop (#57).
    Record,
    /// Save the last seconds as a video (instant replay, #56).
    SaveReplay,
    /// Degauss the CRT look (#29).
    Degauss,
    /// Sprite hitboxes on / off (#94).
    Hitboxes,
    /// Inspector panel on / off (#80/#81).
    Inspector,
    /// Accept / decline the auto detection's suggestion (#132).
    Accept,
    Decline,
    /// Press the cartridge's freeze button (#67).
    Freeze,
    /// SID oscilloscope on / off (#39).
    Scope,
    /// Jukebox: next / previous tune, mini player (#43).
    NextTune,
    PrevTune,
    MiniPlayer,
    Visuals,
    /// AI agent panel on / off (#109).
    AgentPanel,
    /// Hand control to the AI agent's rules (#109; any input takes it back).
    AgentHandBack,
}

impl Hot {
    pub const ALL: [Hot; 49] = [
        Hot::Menu,
        Hot::Warp,
        Hot::Fullscreen,
        Hot::SwapPorts,
        Hot::Reset,
        Hot::PowerCycle,
        Hot::Pause,
        Hot::Screenshot,
        Hot::Paste,
        Hot::TapePlay,
        Hot::TapeStop,
        Hot::CycleCrop,
        Hot::CyclePalette,
        Hot::CycleCrt,
        Hot::Degauss,
        Hot::Hitboxes,
        Hot::Inspector,
        Hot::Accept,
        Hot::Decline,
        Hot::Freeze,
        Hot::Scope,
        Hot::NextTune,
        Hot::PrevTune,
        Hot::MiniPlayer,
        Hot::Visuals,
        Hot::AgentPanel,
        Hot::AgentHandBack,
        Hot::DisplaySetup,
        Hot::Bfi,
        Hot::Telemetry,
        Hot::SaveState,
        Hot::LoadState(1),
        Hot::LoadState(2),
        Hot::LoadState(3),
        Hot::LoadState(4),
        Hot::LoadState(5),
        Hot::LoadState(6),
        Hot::LoadState(7),
        Hot::LoadState(8),
        Hot::LoadState(9),
        Hot::VolumeUp,
        Hot::VolumeDown,
        Hot::Mute,
        Hot::MouseCapture,
        Hot::Rip,
        Hot::Record,
        Hot::SaveReplay,
        Hot::Rewind,
        Hot::CycleRunAhead,
    ];

    /// Config key.
    pub fn id(self) -> &'static str {
        match self {
            Hot::Menu => "menu",
            Hot::Warp => "warp",
            Hot::Fullscreen => "fullscreen",
            Hot::SwapPorts => "swap_ports",
            Hot::Reset => "reset",
            Hot::PowerCycle => "power_cycle",
            Hot::Pause => "pause",
            Hot::Screenshot => "screenshot",
            Hot::Paste => "paste",
            Hot::TapePlay => "tape_play",
            Hot::TapeStop => "tape_stop",
            Hot::CycleCrop => "cycle_crop",
            Hot::CyclePalette => "cycle_palette",
            Hot::CycleCrt => "cycle_crt",
            Hot::DisplaySetup => "display_setup",
            Hot::Bfi => "bfi",
            Hot::Telemetry => "telemetry",
            Hot::SaveState => "save_state",
            Hot::VolumeUp => "volume_up",
            Hot::VolumeDown => "volume_down",
            Hot::Mute => "mute",
            Hot::MouseCapture => "mouse_capture",
            Hot::Rip => "rip",
            Hot::Record => "record",
            Hot::SaveReplay => "save_replay",
            Hot::Degauss => "degauss",
            Hot::Hitboxes => "hitboxes",
            Hot::Inspector => "inspector",
            Hot::AgentPanel => "agent_panel",
            Hot::AgentHandBack => "agent_hand_back",
            Hot::Accept => "accept",
            Hot::Decline => "decline",
            Hot::Freeze => "freeze",
            Hot::Scope => "scope",
            Hot::NextTune => "next_tune",
            Hot::PrevTune => "prev_tune",
            Hot::MiniPlayer => "mini_player",
            Hot::Visuals => "music_visuals",
            Hot::Rewind => "rewind",
            Hot::CycleRunAhead => "cycle_run_ahead",
            Hot::LoadState(n) => {
                const IDS: [&str; 9] = [
                    "load_state",
                    "load_state_2",
                    "load_state_3",
                    "load_state_4",
                    "load_state_5",
                    "load_state_6",
                    "load_state_7",
                    "load_state_8",
                    "load_state_9",
                ];
                IDS[(n.clamp(1, 9) - 1) as usize]
            }
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Hot::Menu => "menu overlay on / off",
            Hot::Warp => "warp",
            Hot::Fullscreen => "fullscreen",
            Hot::SwapPorts => "swap joystick ports",
            Hot::Reset => "reset",
            Hot::PowerCycle => "power cycle",
            Hot::Pause => "pause / resume",
            Hot::Screenshot => "screenshot",
            Hot::Paste => "paste clipboard text",
            Hot::TapePlay => "datasette PLAY",
            Hot::TapeStop => "datasette STOP",
            Hot::CycleCrop => "picture area / border zoom",
            Hot::CyclePalette => "colour palette",
            Hot::CycleCrt => "CRT look (sharp, 1084S, TV, PVM, soft)",
            Hot::DisplaySetup => "display setup on / off",
            Hot::Bfi => "black frame insertion on / off",
            Hot::Telemetry => "display telemetry on / off",
            Hot::SaveState => "save state (new entry)",
            Hot::VolumeUp => "volume up",
            Hot::VolumeDown => "volume down",
            Hot::Mute => "sound on / off",
            Hot::MouseCapture => "capture / release the mouse (1351, paddles)",
            Hot::Rip => "rip graphics and music (next 10 s)",
            Hot::Record => "video recording start / stop",
            Hot::SaveReplay => "save the last seconds as video (replay)",
            Hot::Degauss => "degauss the CRT look",
            Hot::Hitboxes => "sprite hitboxes on / off",
            Hot::Scope => "SID oscilloscope on / off",
            Hot::NextTune => "Jukebox: next tune",
            Hot::PrevTune => "Jukebox: previous tune",
            Hot::MiniPlayer => "Jukebox mini player on / off",
            Hot::Visuals => "Music visuals on / off",
            Hot::Inspector => "inspector (debugger, memory, graphics, cheats) on / off",
            Hot::AgentPanel => "AI agent panel on / off",
            Hot::AgentHandBack => "hand control to the AI agent",
            Hot::Accept => "accept the detection's suggestion",
            Hot::Decline => "decline the detection's suggestion",
            Hot::Freeze => {
                "freeze button of the cartridge (Action/Retro Replay, Final Cartridge III)"
            }
            Hot::Rewind => "rewind (hold)",
            Hot::CycleRunAhead => "run-ahead frames (0-4)",
            Hot::LoadState(n) => {
                const LABELS: [&str; 9] = [
                    "load newest state",
                    "load 2nd newest state",
                    "load 3rd newest state",
                    "load 4th newest state",
                    "load 5th newest state",
                    "load 6th newest state",
                    "load 7th newest state",
                    "load 8th newest state",
                    "load 9th newest state",
                ];
                LABELS[(n.clamp(1, 9) - 1) as usize]
            }
        }
    }

    /// Default key chords (several allowed) and pad button.
    fn defaults(self) -> (&'static [&'static str], &'static str) {
        match self {
            Hot::Menu => (&["F12"], "Mode"),
            Hot::Warp => (&["F10"], ""),
            Hot::Fullscreen => (&["F11"], ""),
            Hot::SwapPorts => (&["F9"], ""),
            Hot::Reset => (&["Ctrl+F12"], ""),
            Hot::PowerCycle => (&["Ctrl+Shift+F12"], ""),
            Hot::Pause => (&["Pause", "Alt+P"], ""),
            Hot::Screenshot => (&["Ctrl+F11"], ""),
            Hot::Paste => (&["Shift+Insert"], ""),
            Hot::TapePlay => (&["Ctrl+F9"], ""),
            Hot::TapeStop => (&["Ctrl+F10"], ""),
            Hot::CycleCrop => (&["Alt+F11"], ""),
            Hot::CyclePalette => (&["Alt+F12"], ""),
            Hot::CycleCrt => (&["Alt+C"], ""),
            Hot::DisplaySetup => (&["Alt+D"], ""),
            Hot::Bfi => (&["Alt+B"], ""),
            Hot::Telemetry => (&["Alt+T"], ""),
            Hot::SaveState => (&["Alt+S"], ""),
            Hot::VolumeUp => (&["Alt+PageUp"], ""),
            Hot::VolumeDown => (&["Alt+PageDown"], ""),
            Hot::Mute => (&["Alt+M"], ""),
            Hot::MouseCapture => (&["Alt+G"], ""),
            Hot::Rip => (&["Alt+R"], ""),
            Hot::Record => (&["Alt+V"], ""),
            Hot::SaveReplay => (&["Alt+Shift+V"], ""),
            Hot::Degauss => (&[], ""),
            Hot::Hitboxes => (&["Alt+H"], ""),
            Hot::Inspector => (&["Alt+I"], ""),
            Hot::AgentPanel => (&["Alt+E"], ""),
            Hot::AgentHandBack => (&["Alt+K"], ""),
            Hot::Accept => (&["Alt+Y"], ""),
            Hot::Decline => (&["Alt+N"], ""),
            Hot::Freeze => (&["Alt+Z"], ""),
            Hot::Scope => (&["Alt+O"], ""),
            Hot::NextTune => (&["Alt+PageDown"], ""),
            Hot::PrevTune => (&["Alt+PageUp"], ""),
            Hot::MiniPlayer => (&["Alt+J"], ""),
            Hot::Visuals => (&["Alt+Shift+J"], ""),
            Hot::Rewind => (&["Alt+Left"], ""),
            Hot::CycleRunAhead => (&["Alt+A"], ""),
            Hot::LoadState(n) => {
                const KEYS: [&[&str]; 9] = [
                    &["Alt+L", "Alt+1"],
                    &["Alt+2"],
                    &["Alt+3"],
                    &["Alt+4"],
                    &["Alt+5"],
                    &["Alt+6"],
                    &["Alt+7"],
                    &["Alt+8"],
                    &["Alt+9"],
                ];
                (KEYS[(n.clamp(1, 9) - 1) as usize], "")
            }
        }
    }
}

/// A key chord: modifiers + key.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Chord {
    pub ctrl: bool,
    pub shift: bool,
    pub alt: bool,
    /// Super / Windows / Command key.
    pub logo: bool,
    pub key: KeyCode,
}

impl Chord {
    pub fn new(mods: ModifiersState, key: KeyCode) -> Chord {
        Chord {
            ctrl: mods.control_key(),
            shift: mods.shift_key(),
            alt: mods.alt_key(),
            logo: mods.super_key(),
            key,
        }
    }

    pub fn parse(s: &str) -> Option<Chord> {
        let mut c = Chord {
            ctrl: false,
            shift: false,
            alt: false,
            logo: false,
            key: KeyCode::F12,
        };
        let mut key = None;
        for part in s.split('+').map(str::trim) {
            match part.to_ascii_lowercase().as_str() {
                "ctrl" => c.ctrl = true,
                "shift" => c.shift = true,
                "alt" => c.alt = true,
                "super" | "win" | "cmd" | "meta" | "logo" => c.logo = true,
                _ => key = Some(key_by_name(part)?),
            }
        }
        c.key = key?;
        Some(c)
    }

    pub fn text(&self) -> String {
        let mut s = String::new();
        for (on, m) in [
            (self.logo, "Super+"),
            (self.ctrl, "Ctrl+"),
            (self.alt, "Alt+"),
            (self.shift, "Shift+"),
        ] {
            if on {
                s.push_str(m);
            }
        }
        s.push_str(&key_name(self.key).unwrap_or_else(|| format!("{:?}", self.key)));
        s
    }
}

/// Keys that can carry a hotkey, with their names in the config.
fn named_keys() -> Vec<(String, KeyCode)> {
    use KeyCode::*;
    let mut v: Vec<(String, KeyCode)> = [
        F1, F2, F3, F4, F5, F6, F7, F8, F9, F10, F11, F12, F13, F14, F15, F16, F17, F18, F19, F20,
        F21, F22, F23, F24,
    ]
    .iter()
    .enumerate()
    .map(|(i, &k)| (format!("F{}", i + 1), k))
    .collect();
    let letters = [
        KeyA, KeyB, KeyC, KeyD, KeyE, KeyF, KeyG, KeyH, KeyI, KeyJ, KeyK, KeyL, KeyM, KeyN, KeyO,
        KeyP, KeyQ, KeyR, KeyS, KeyT, KeyU, KeyV, KeyW, KeyX, KeyY, KeyZ,
    ];
    for (i, &k) in letters.iter().enumerate() {
        v.push((((b'A' + i as u8) as char).to_string(), k));
    }
    let digits = [
        Digit0, Digit1, Digit2, Digit3, Digit4, Digit5, Digit6, Digit7, Digit8, Digit9,
    ];
    for (i, &k) in digits.iter().enumerate() {
        v.push((i.to_string(), k));
    }
    for (n, k) in [
        ("Pause", Pause),
        ("ScrollLock", ScrollLock),
        ("PrintScreen", PrintScreen),
        ("Insert", Insert),
        ("Delete", Delete),
        ("Home", Home),
        ("End", End),
        ("PageUp", PageUp),
        ("PageDown", PageDown),
        ("Tab", Tab),
        ("Space", Space),
        ("Enter", Enter),
        ("Backspace", Backspace),
        ("Up", ArrowUp),
        ("Down", ArrowDown),
        ("Left", ArrowLeft),
        ("Right", ArrowRight),
    ] {
        v.push((n.to_string(), k));
    }
    v
}

fn key_by_name(name: &str) -> Option<KeyCode> {
    named_keys()
        .into_iter()
        .find(|(n, _)| n.eq_ignore_ascii_case(name))
        .map(|(_, k)| k)
}

fn key_name(key: KeyCode) -> Option<String> {
    named_keys()
        .into_iter()
        .find(|&(_, k)| k == key)
        .map(|(n, _)| n)
}

/// Keys a text field uses (letters, digits, editing keys): with the overlay open,
/// chords on them go to egui instead of firing hotkeys.
pub fn is_text_key(key: KeyCode) -> bool {
    use KeyCode::*;
    let name = key_name(key).unwrap_or_default();
    (name.len() == 1 && name.chars().all(|c| c.is_ascii_alphanumeric()))
        || matches!(
            key,
            Space
                | Enter
                | Backspace
                | Tab
                | Delete
                | Home
                | End
                | ArrowUp
                | ArrowDown
                | ArrowLeft
                | ArrowRight
                | Insert
        )
}

/// Gamepad buttons by config name (gilrs names).
pub const PAD_BUTTONS: [(&str, gilrs::Button); 13] = [
    ("South", gilrs::Button::South),
    ("East", gilrs::Button::East),
    ("North", gilrs::Button::North),
    ("West", gilrs::Button::West),
    ("L1", gilrs::Button::LeftTrigger),
    ("L2", gilrs::Button::LeftTrigger2),
    ("R1", gilrs::Button::RightTrigger),
    ("R2", gilrs::Button::RightTrigger2),
    ("Select", gilrs::Button::Select),
    ("Start", gilrs::Button::Start),
    ("Mode", gilrs::Button::Mode),
    ("LeftThumb", gilrs::Button::LeftThumb),
    ("RightThumb", gilrs::Button::RightThumb),
];

pub fn pad_button_name(b: gilrs::Button) -> Option<&'static str> {
    PAD_BUTTONS.iter().find(|p| p.1 == b).map(|p| p.0)
}

/// Bindings in the config: `keys.<action> = ["Ctrl+F12"]`, `pad.<action> = "Start"`.
/// Missing actions take their defaults; an empty list / string unbinds.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct HotkeyConfig {
    pub keys: BTreeMap<String, Vec<String>>,
    pub pad: BTreeMap<String, String>,
}

impl HotkeyConfig {
    pub fn chords(&self, h: Hot) -> Vec<String> {
        match self.keys.get(h.id()) {
            Some(v) => v.clone(),
            None => h.defaults().0.iter().map(|s| s.to_string()).collect(),
        }
    }

    pub fn pad_button(&self, h: Hot) -> String {
        match self.pad.get(h.id()) {
            Some(b) => b.clone(),
            None => h.defaults().1.to_string(),
        }
    }

    pub fn set_chords(&mut self, h: Hot, chords: Vec<String>) {
        self.keys.insert(h.id().to_string(), chords);
    }

    pub fn set_pad(&mut self, h: Hot, button: String) {
        self.pad.insert(h.id().to_string(), button);
    }

    /// Back to the defaults.
    pub fn reset(&mut self) {
        self.keys.clear();
        self.pad.clear();
    }

    /// The action a key chord triggers. Exact modifier match, so Ctrl+F12 and F12
    /// are different chords.
    pub fn action_for_key(&self, chord: Chord) -> Option<Hot> {
        Hot::ALL.into_iter().find(|&h| {
            self.chords(h)
                .iter()
                .filter_map(|s| Chord::parse(s))
                .any(|c| c == chord)
        })
    }

    /// The action a pad button triggers.
    pub fn action_for_pad(&self, button: gilrs::Button) -> Option<Hot> {
        let name = pad_button_name(button)?;
        Hot::ALL
            .into_iter()
            .find(|&h| self.pad_button(h).eq_ignore_ascii_case(name))
    }

    /// Whether `key` is part of any binding (such keys never reach the C64 while a
    /// chord with them fires).
    pub fn binds_key(&self, key: KeyCode) -> bool {
        Hot::ALL.into_iter().any(|h| {
            self.chords(h)
                .iter()
                .filter_map(|s| Chord::parse(s))
                .any(|c| c.key == key)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chord_text_round_trip() {
        for s in [
            "F12",
            "Ctrl+F12",
            "Ctrl+Shift+F12",
            "Ctrl+P",
            "Pause",
            "Alt+F11",
            "Ctrl+0",
            "Super+V",
            "Super+Ctrl+X",
        ] {
            assert_eq!(Chord::parse(s).unwrap().text(), s);
        }
        assert_eq!(
            Chord::parse("shift+ctrl+f12").unwrap().text(),
            "Ctrl+Shift+F12"
        );
        assert_eq!(Chord::parse("cmd+v").unwrap().text(), "Super+V");
        assert!(Chord::parse("Ctrl+").is_none());
        assert!(Chord::parse("Hyper+X").is_none());
    }

    #[test]
    fn defaults_and_overrides() {
        let mut c = HotkeyConfig::default();
        let ch = |s| Chord::parse(s).unwrap();
        assert_eq!(c.action_for_key(ch("F12")), Some(Hot::Menu));
        assert_eq!(c.action_for_key(ch("Ctrl+F12")), Some(Hot::Reset));
        assert_eq!(
            c.action_for_key(ch("Ctrl+Shift+F12")),
            Some(Hot::PowerCycle)
        );
        assert_eq!(c.action_for_key(ch("Alt+P")), Some(Hot::Pause));
        assert_eq!(c.action_for_key(ch("Shift+Insert")), Some(Hot::Paste));
        assert_eq!(c.action_for_key(ch("Ctrl+V")), None);
        assert_eq!(c.action_for_key(ch("Ctrl+P")), None);
        assert_eq!(c.action_for_key(ch("F1")), None);
        c.set_chords(Hot::Warp, vec!["Ctrl+W".into()]);
        assert_eq!(c.action_for_key(ch("F10")), None);
        assert_eq!(c.action_for_key(ch("Ctrl+W")), Some(Hot::Warp));
        c.set_chords(Hot::Menu, vec![]);
        assert_eq!(c.action_for_key(ch("F12")), None);
        assert_eq!(c.action_for_pad(gilrs::Button::Mode), Some(Hot::Menu));
        c.set_pad(Hot::Warp, "Select".into());
        assert_eq!(c.action_for_pad(gilrs::Button::Select), Some(Hot::Warp));
        c.reset();
        assert_eq!(c.action_for_key(ch("F10")), Some(Hot::Warp));
    }

    #[test]
    fn config_round_trip() {
        let mut c = HotkeyConfig::default();
        c.set_chords(Hot::Pause, vec!["Ctrl+Space".into()]);
        c.set_pad(Hot::Menu, "Start".into());
        let s = toml::to_string(&c).unwrap();
        let back: HotkeyConfig = toml::from_str(&s).unwrap();
        assert_eq!(back, c);
    }
}
