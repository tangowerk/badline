//! Gamepad mapping (#15, M25): what each pad button does on the C64, per pad
//! model. Pure – `pads.rs` reads gilrs, this module turns pressed buttons and the
//! left stick into joystick lines, POT buttons and C64 keys.
//!
//! Config: `[pads."<model name>"]` with `buttons = { South = "fire", … }`,
//! `deadzone` (% of the stick travel), `autofire` (shots per second) and
//! `left_stick` (stick moves the joystick). A model without an entry uses
//! [`PadMap::default`].

use std::collections::BTreeMap;

use badline_core::c64::input::{JOY_DOWN, JOY_FIRE, JOY_LEFT, JOY_RIGHT, JOY_UP};
use gilrs::Button;
use serde::{Deserialize, Serialize};

/// Every button a mapping can use, with its config name.
pub const BUTTONS: [(&str, Button); 17] = [
    ("Up", Button::DPadUp),
    ("Down", Button::DPadDown),
    ("Left", Button::DPadLeft),
    ("Right", Button::DPadRight),
    ("South", Button::South),
    ("East", Button::East),
    ("West", Button::West),
    ("North", Button::North),
    ("L1", Button::LeftTrigger),
    ("R1", Button::RightTrigger),
    ("L2", Button::LeftTrigger2),
    ("R2", Button::RightTrigger2),
    ("Select", Button::Select),
    ("Start", Button::Start),
    ("Mode", Button::Mode),
    ("LeftThumb", Button::LeftThumb),
    ("RightThumb", Button::RightThumb),
];

pub fn button_name(b: Button) -> Option<&'static str> {
    BUTTONS.iter().find(|p| p.1 == b).map(|p| p.0)
}

/// What a button does.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PadFn {
    Up,
    Down,
    Left,
    Right,
    Fire,
    /// Joystick Up while held (games that jump with Up).
    Jump,
    /// Fire, switched on and off at the autofire rate while held.
    Autofire,
    /// 2nd fire on POTX, 3rd fire on POTY (two-button joysticks).
    Fire2,
    Fire3,
    /// A C64 key (keymap target name: SPACE, RETURN, RUNSTOP, F1, …).
    Key(String),
}

/// C64 keys offered for pad buttons (keymap target names, menu labels).
pub const KEYS: [(&str, &str); 16] = [
    ("SPACE", "SPACE"),
    ("RETURN", "RETURN"),
    ("RUNSTOP", "RUN/STOP"),
    ("F1", "F1"),
    ("F3", "F3"),
    ("F5", "F5"),
    ("F7", "F7"),
    ("Y", "Y"),
    ("N", "N"),
    ("1", "1"),
    ("2", "2"),
    ("3", "3"),
    ("4", "4"),
    ("CBM", "C="),
    ("LEFT_ARROW", "←"),
    ("RESTORE", "RESTORE"),
];

impl PadFn {
    /// All choices in menu order (keys last).
    pub fn all() -> Vec<PadFn> {
        let mut v = vec![
            PadFn::Fire,
            PadFn::Jump,
            PadFn::Autofire,
            PadFn::Fire2,
            PadFn::Fire3,
            PadFn::Up,
            PadFn::Down,
            PadFn::Left,
            PadFn::Right,
        ];
        v.extend(KEYS.iter().map(|k| PadFn::Key(k.0.to_string())));
        v
    }

    pub fn id(&self) -> String {
        match self {
            PadFn::Up => "up".into(),
            PadFn::Down => "down".into(),
            PadFn::Left => "left".into(),
            PadFn::Right => "right".into(),
            PadFn::Fire => "fire".into(),
            PadFn::Jump => "jump".into(),
            PadFn::Autofire => "autofire".into(),
            PadFn::Fire2 => "fire2".into(),
            PadFn::Fire3 => "fire3".into(),
            PadFn::Key(k) => format!("key:{k}"),
        }
    }

    pub fn parse(s: &str) -> Option<PadFn> {
        let s = s.trim();
        Some(match s.to_ascii_lowercase().as_str() {
            "up" => PadFn::Up,
            "down" => PadFn::Down,
            "left" => PadFn::Left,
            "right" => PadFn::Right,
            "fire" => PadFn::Fire,
            "jump" => PadFn::Jump,
            "autofire" => PadFn::Autofire,
            "fire2" => PadFn::Fire2,
            "fire3" => PadFn::Fire3,
            l => {
                let k = l.strip_prefix("key:")?.to_ascii_uppercase();
                KEYS.iter().find(|x| x.0 == k)?;
                PadFn::Key(k)
            }
        })
    }

    /// Menu label.
    pub fn label(&self) -> String {
        match self {
            PadFn::Up => "Joystick up".into(),
            PadFn::Down => "Joystick down".into(),
            PadFn::Left => "Joystick left".into(),
            PadFn::Right => "Joystick right".into(),
            PadFn::Fire => "Fire".into(),
            PadFn::Jump => "Jump (= up)".into(),
            PadFn::Autofire => "Autofire".into(),
            PadFn::Fire2 => "2nd fire (POTX)".into(),
            PadFn::Fire3 => "3rd fire (POTY)".into(),
            PadFn::Key(k) => {
                let l = KEYS.iter().find(|x| x.0 == k).map_or(k.as_str(), |x| x.1);
                format!("Key {l}")
            }
        }
    }
}

/// One pad model's mapping as stored in the config.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PadMap {
    /// Button name → function id ("" = nothing).
    pub buttons: BTreeMap<String, String>,
    /// Stick dead zone in % of the full travel.
    pub deadzone: u8,
    /// Autofire rate in shots per second.
    pub autofire: u8,
    /// The left stick moves the joystick.
    pub left_stick: bool,
}

pub const DEADZONE_DEFAULT: u8 = 35;
pub const AUTOFIRE_DEFAULT: u8 = 10;

impl Default for PadMap {
    fn default() -> Self {
        let buttons = [
            ("Up", "up"),
            ("Down", "down"),
            ("Left", "left"),
            ("Right", "right"),
            ("South", "fire"),
            ("East", "jump"),
            ("West", "autofire"),
            ("North", "key:SPACE"),
        ]
        .into_iter()
        .map(|(b, f)| (b.to_string(), f.to_string()))
        .collect();
        PadMap {
            buttons,
            deadzone: DEADZONE_DEFAULT,
            autofire: AUTOFIRE_DEFAULT,
            left_stick: true,
        }
    }
}

impl PadMap {
    pub fn function(&self, button: &str) -> Option<PadFn> {
        PadFn::parse(self.buttons.get(button)?)
    }

    pub fn set(&mut self, button: &str, f: Option<&PadFn>) {
        self.buttons
            .insert(button.to_string(), f.map(PadFn::id).unwrap_or_default());
    }
}

/// What the pad does on the C64 right now.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PadOut {
    pub joy: u8,
    /// 2nd/3rd fire (POTX/POTY).
    pub pot: [bool; 2],
    /// Keymap target names of the held key buttons.
    pub keys: Vec<String>,
}

/// Joystick bits of a stick position (x right, y up, both -1..1): 8 directions
/// by angle outside a round dead zone (`deadzone` in %).
pub fn stick_bits(x: f32, y: f32, deadzone: u8) -> u8 {
    let r = x.hypot(y);
    if r < deadzone as f32 / 100.0 || r == 0.0 {
        return 0;
    }
    // Sector of 45° centred on each direction.
    let a = y.atan2(x).to_degrees();
    let sector = (((a + 22.5).rem_euclid(360.0)) / 45.0) as u8 % 8;
    match sector {
        0 => JOY_RIGHT,
        1 => JOY_RIGHT | JOY_UP,
        2 => JOY_UP,
        3 => JOY_UP | JOY_LEFT,
        4 => JOY_LEFT,
        5 => JOY_LEFT | JOY_DOWN,
        6 => JOY_DOWN,
        _ => JOY_DOWN | JOY_RIGHT,
    }
}

/// Evaluate a pad: `held` = names of the pressed buttons (buttons bound to a
/// hotkey already left out), `stick` = left stick, `t` = seconds (autofire phase).
pub fn eval<'a>(
    map: &PadMap,
    held: impl IntoIterator<Item = &'a str>,
    stick: (f32, f32),
    t: f64,
) -> PadOut {
    let mut o = PadOut::default();
    if map.left_stick {
        o.joy |= stick_bits(stick.0, stick.1, map.deadzone);
    }
    for b in held {
        let Some(f) = map.function(b) else { continue };
        match f {
            PadFn::Up | PadFn::Jump => o.joy |= JOY_UP,
            PadFn::Down => o.joy |= JOY_DOWN,
            PadFn::Left => o.joy |= JOY_LEFT,
            PadFn::Right => o.joy |= JOY_RIGHT,
            PadFn::Fire => o.joy |= JOY_FIRE,
            PadFn::Autofire => {
                let hz = map.autofire.max(1) as f64;
                if (t * hz).fract() < 0.5 {
                    o.joy |= JOY_FIRE;
                }
            }
            PadFn::Fire2 => o.pot[0] = true,
            PadFn::Fire3 => o.pot[1] = true,
            PadFn::Key(k) => {
                if !o.keys.contains(&k) {
                    o.keys.push(k);
                }
            }
        }
    }
    o
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_map_drives_the_joystick() {
        let m = PadMap::default();
        let o = eval(&m, ["South", "East"], (0.0, 0.0), 0.0);
        assert_eq!(o.joy, JOY_FIRE | JOY_UP);
        let o = eval(&m, ["North"], (0.0, 0.0), 0.0);
        assert_eq!(o.keys, vec!["SPACE".to_string()]);
        assert_eq!(o.joy, 0);
    }

    #[test]
    fn stick_has_eight_directions_and_a_dead_zone() {
        assert_eq!(stick_bits(0.2, 0.2, 35), 0);
        assert_eq!(stick_bits(1.0, 0.0, 35), JOY_RIGHT);
        assert_eq!(stick_bits(0.7, 0.7, 35), JOY_RIGHT | JOY_UP);
        assert_eq!(stick_bits(0.0, -0.9, 35), JOY_DOWN);
        assert_eq!(stick_bits(-0.6, -0.6, 35), JOY_LEFT | JOY_DOWN);
        // 20° off the horizontal is still plain right (no accidental diagonal)
        let a = 20f32.to_radians();
        assert_eq!(stick_bits(a.cos(), a.sin(), 35), JOY_RIGHT);
        // a smaller dead zone lets a light push through
        assert_eq!(stick_bits(0.3, 0.0, 20), JOY_RIGHT);
        let m = PadMap {
            left_stick: false,
            ..Default::default()
        };
        assert_eq!(eval(&m, [], (1.0, 0.0), 0.0).joy, 0);
    }

    #[test]
    fn autofire_toggles_at_its_rate() {
        let m = PadMap::default(); // West = autofire, 10/s
        let fire = |t: f64| eval(&m, ["West"], (0.0, 0.0), t).joy & JOY_FIRE != 0;
        assert!(fire(0.00));
        assert!(fire(0.04));
        assert!(!fire(0.06));
        assert!(fire(0.10));
        let shots = (0..1000)
            .map(|i| fire(i as f64 / 1000.0))
            .collect::<Vec<_>>()
            .windows(2)
            .filter(|w| !w[0] && w[1])
            .count();
        assert_eq!(shots, 9); // rising edges within one second after the first
    }

    #[test]
    fn pot_buttons_keys_and_config_round_trip() {
        let mut m = PadMap::default();
        m.set("R1", Some(&PadFn::Fire2));
        m.set("L1", Some(&PadFn::Fire3));
        m.set("Start", Some(&PadFn::Key("RUNSTOP".into())));
        m.set("South", None);
        let o = eval(&m, ["R1", "L1", "Start", "South"], (0.0, 0.0), 0.0);
        assert_eq!(o.pot, [true, true]);
        assert_eq!(o.keys, vec!["RUNSTOP".to_string()]);
        assert_eq!(o.joy, 0, "unmapped South does nothing");
        for f in PadFn::all() {
            assert_eq!(PadFn::parse(&f.id()), Some(f.clone()), "{f:?}");
            if let PadFn::Key(k) = &f {
                assert!(
                    crate::gui::keymap::parse_target(k).is_some(),
                    "{k} is a keymap target"
                );
            }
        }
        assert_eq!(PadFn::parse("key:BOGUS"), None);
        let toml = toml::to_string(&m).unwrap();
        assert_eq!(toml::from_str::<PadMap>(&toml).unwrap(), m);
    }
}
