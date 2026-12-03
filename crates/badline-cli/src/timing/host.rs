//! What the host says about a display (M13 S2a): compositor IPC answers and EDID
//! hints, folded into [`Facts`] for [`super::decide`]. Pure – the I/O (sockets,
//! sysfs) lives in the GUI's `display` module.

use serde_json::Value;

use super::edid::Edid;
use super::{Facts, Kind, Target, VrrRange};

/// The compositor's VRR setting for this output.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum VrrSetting {
    /// Nobody told us.
    #[default]
    Unknown,
    Off,
    On,
    /// Only for fullscreen windows (Hyprland `misc:vrr = 2/3`, GNOME/KDE "automatic").
    Fullscreen,
}

/// One output as the compositor (or winit) reports it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Output {
    /// Connector name (`DP-2`), the key to the EDID in sysfs.
    pub name: String,
    pub description: String,
    pub w: u32,
    pub h: u32,
    /// Current refresh rate (Hz).
    pub refresh: Option<f64>,
    /// Available modes (w, h, Hz).
    pub modes: Vec<(u32, u32, f64)>,
    /// VRR is active on the output right now.
    pub vrr_active: Option<bool>,
    pub vrr_setting: VrrSetting,
    /// Where the data came from (`hyprland`, `sway`, `winit`), for reports.
    pub source: &'static str,
}

impl Output {
    /// Refresh rates offered at the current resolution (sorted, deduplicated to
    /// 0.01 Hz).
    pub fn rates_here(&self) -> Vec<f64> {
        let mut r: Vec<f64> = self
            .modes
            .iter()
            .filter(|m| (m.0, m.1) == (self.w, self.h))
            .map(|m| m.2)
            .collect();
        r.sort_by(f64::total_cmp);
        r.dedup_by(|a, b| (*a - *b).abs() < 0.01);
        r
    }
}

/// Hyprland `j/monitors` → outputs.
pub fn hyprland_monitors(json: &str) -> Vec<Output> {
    let Ok(Value::Array(mons)) = serde_json::from_str::<Value>(json) else {
        return Vec::new();
    };
    mons.iter()
        .map(|m| Output {
            name: str_of(m, "name"),
            description: str_of(m, "description"),
            w: m["width"].as_u64().unwrap_or(0) as u32,
            h: m["height"].as_u64().unwrap_or(0) as u32,
            refresh: m["refreshRate"].as_f64(),
            modes: m["availableModes"]
                .as_array()
                .map(|a| {
                    a.iter()
                        .filter_map(|v| v.as_str().and_then(hypr_mode))
                        .collect()
                })
                .unwrap_or_default(),
            vrr_active: m["vrr"].as_bool(),
            vrr_setting: VrrSetting::Unknown,
            source: "hyprland",
        })
        .collect()
}

/// `3440x1440@99.98Hz` → (3440, 1440, 99.98).
fn hypr_mode(s: &str) -> Option<(u32, u32, f64)> {
    let (res, hz) = s.split_once('@')?;
    let (w, h) = res.split_once('x')?;
    Some((
        w.parse().ok()?,
        h.parse().ok()?,
        hz.trim_end_matches("Hz").parse().ok()?,
    ))
}

/// Hyprland `j/getoption misc:vrr` → setting (0 off, 1 on, 2 fullscreen, 3
/// fullscreen with game/video content type).
pub fn hyprland_vrr_option(json: &str) -> VrrSetting {
    let v: Value = serde_json::from_str(json).unwrap_or(Value::Null);
    match v["int"].as_i64() {
        Some(0) => VrrSetting::Off,
        Some(1) => VrrSetting::On,
        Some(2) | Some(3) => VrrSetting::Fullscreen,
        _ => VrrSetting::Unknown,
    }
}

/// Sway `GET_OUTPUTS` → outputs (refresh in mHz there).
pub fn sway_outputs(json: &str) -> Vec<Output> {
    let Ok(Value::Array(outs)) = serde_json::from_str::<Value>(json) else {
        return Vec::new();
    };
    let mode = |m: &Value| {
        Some((
            m["width"].as_u64()? as u32,
            m["height"].as_u64()? as u32,
            m["refresh"].as_f64()? / 1000.0,
        ))
    };
    outs.iter()
        .filter(|o| o["active"].as_bool() != Some(false))
        .map(|o| {
            let cur = mode(&o["current_mode"]);
            let vrr = o["adaptive_sync_status"].as_str().map(|s| s == "enabled");
            Output {
                name: str_of(o, "name"),
                description: format!("{} {}", str_of(o, "make"), str_of(o, "model"))
                    .trim()
                    .to_string(),
                w: cur.map_or(0, |c| c.0),
                h: cur.map_or(0, |c| c.1),
                refresh: cur.map(|c| c.2),
                modes: o["modes"]
                    .as_array()
                    .map(|a| a.iter().filter_map(mode).collect())
                    .unwrap_or_default(),
                vrr_active: vrr,
                vrr_setting: match vrr {
                    Some(true) => VrrSetting::On,
                    Some(false) => VrrSetting::Off,
                    None => VrrSetting::Unknown,
                },
                source: "sway",
            }
        })
        .collect()
}

fn str_of(v: &Value, key: &str) -> String {
    v[key].as_str().unwrap_or("").to_string()
}

/// Everything known about the display the window is on.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Display {
    pub output: Output,
    pub edid: Option<Edid>,
}

impl Display {
    /// Environment key for profiles: connector + description, mode, window state.
    pub fn key(&self, fullscreen: bool) -> String {
        let o = &self.output;
        format!(
            "{} {}|{}x{}@{:.2}|{}",
            o.name,
            o.description,
            o.w,
            o.h,
            o.refresh.unwrap_or(0.0),
            if fullscreen { "fullscreen" } else { "window" }
        )
    }

    /// The VRR range that is active (or worth a try) in this window state. With an
    /// unknown compositor setting VRR is only tried in fullscreen – the runtime
    /// check drops it if the display does not follow.
    pub fn vrr(&self, fullscreen: bool) -> Option<VrrRange> {
        let o = &self.output;
        let range = self.edid.as_ref().and_then(Edid::vrr_range);
        let usable = match o.vrr_setting {
            VrrSetting::On => true,
            VrrSetting::Off => false,
            VrrSetting::Fullscreen => fullscreen,
            VrrSetting::Unknown => o.vrr_active == Some(true) || fullscreen,
        };
        let (min, max) = range?;
        // The range can't exceed the current mode's rate.
        let max = o.refresh.map_or(max, |r| max.min(r.round().max(min)));
        usable.then_some(VrrRange { min, max })
    }
}

/// What a profile remembers about an environment (measured facts).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Learned {
    /// Measured refresh rate.
    pub refresh: Option<f64>,
    /// Strategy kinds that failed here.
    pub failed: Vec<Kind>,
}

/// Facts for `decide`: OS/EDID hints, overridden by what was measured before.
/// `mode_switch_ok`: the frontend can switch modes on this host (not on Wayland
/// before S4).
pub fn facts(
    target: Target,
    d: &Display,
    fullscreen: bool,
    learned: Option<&Learned>,
    mode_switch_ok: bool,
) -> Facts {
    let mut f = Facts::new(target);
    f.refresh = d.output.refresh;
    f.fullscreen = fullscreen;
    f.vrr = d.vrr(fullscreen);
    if mode_switch_ok {
        f.modes = d.output.rates_here();
    }
    if let Some(l) = learned {
        if l.refresh.is_some() {
            f.refresh = l.refresh;
        }
        f.failed = l.failed.clone();
    }
    f
}

#[cfg(test)]
mod tests {
    use super::super::{Prefs, decide};
    use super::*;

    const HYPR: &str = r#"[{"id":0,"name":"eDP-1","description":"Panel","width":1920,"height":1200,
        "refreshRate":60.00300,"vrr":false,"availableModes":["1920x1200@60.00Hz","1280x720@60.00Hz"]},
        {"id":1,"name":"DP-2","description":"Ultrawide","width":3440,"height":1440,"refreshRate":99.98200,
        "vrr":false,"availableModes":["3440x1440@59.97Hz","3440x1440@120.00Hz","3440x1440@99.98Hz",
        "2560x1440@120.00Hz"]}]"#;

    fn ultrawide(setting: VrrSetting) -> Display {
        let mut o = hyprland_monitors(HYPR).remove(1);
        o.vrr_setting = setting;
        Display {
            output: o,
            edid: Some(Edid {
                range: Some((55.0, 120.0)),
                freesync: Some((48.0, 120.0)),
                ..Edid::default()
            }),
        }
    }

    #[test]
    fn parses_hyprland() {
        let m = hyprland_monitors(HYPR);
        assert_eq!(m.len(), 2);
        assert_eq!(m[1].name, "DP-2");
        assert_eq!((m[1].w, m[1].h), (3440, 1440));
        assert_eq!(m[1].refresh, Some(99.982));
        assert_eq!(m[1].rates_here(), vec![59.97, 99.98, 120.0]);
        assert_eq!(m[0].vrr_active, Some(false));
        assert_eq!(
            hyprland_vrr_option(r#"{"option":"misc:vrr","int":2,"set":true}"#),
            VrrSetting::Fullscreen
        );
        assert_eq!(hyprland_vrr_option("garbage"), VrrSetting::Unknown);
    }

    #[test]
    fn parses_sway() {
        let json = r#"[{"name":"DP-1","make":"Acme","model":"X","active":true,
            "adaptive_sync_status":"enabled",
            "current_mode":{"width":2560,"height":1440,"refresh":144000},
            "modes":[{"width":2560,"height":1440,"refresh":144000},{"width":2560,"height":1440,"refresh":60000}]},
            {"name":"HDMI-A-1","active":false}]"#;
        let o = sway_outputs(json);
        assert_eq!(o.len(), 1);
        assert_eq!(o[0].refresh, Some(144.0));
        assert_eq!(o[0].vrr_setting, VrrSetting::On);
        assert_eq!(o[0].rates_here(), vec![60.0, 144.0]);
    }

    #[test]
    fn fullscreen_only_vrr_on_the_ultrawide() {
        let d = ultrawide(VrrSetting::Fullscreen);
        let p = Prefs {
            mode_switch: false,
            ..Prefs::default()
        };
        // Window: no VRR → lock on 99.982 Hz, two refreshes per frame.
        let f = facts(Target::PAL, &d, false, None, false);
        assert_eq!(f.vrr, None);
        assert_eq!(decide(&f, &p).to_string(), "lock2");
        // Fullscreen at 99.98 Hz: VRR can't exceed the mode, LFC needs 100.25 Hz → lock.
        let f = facts(Target::PAL, &d, true, None, false);
        assert_eq!(
            f.vrr,
            Some(VrrRange {
                min: 55.0,
                max: 100.0
            })
        );
        assert_eq!(decide(&f, &p).to_string(), "lock2");
        // Fullscreen at 120 Hz: VRR 55-120 → LFC, each frame twice at 100.25 Hz.
        let mut d120 = d.clone();
        d120.output.refresh = Some(120.0);
        let f = facts(Target::PAL, &d120, true, None, false);
        assert_eq!(decide(&f, &p).to_string(), "vrr2");
        let f = facts(Target::PAL, &d120, false, None, false);
        assert_eq!(decide(&f, &p).to_string(), "blend", "120 Hz window, no VRR");
        // VRR failed here before → lock.
        let l = Learned {
            refresh: Some(120.0),
            failed: vec![Kind::Vrr],
        };
        let f = facts(Target::PAL, &d120, true, Some(&l), false);
        assert_eq!(decide(&f, &p).to_string(), "blend");
        assert_ne!(d.key(true), d.key(false));
    }

    #[test]
    fn vrr_needs_a_freesync_hint_and_a_setting() {
        let mut d = ultrawide(VrrSetting::Off);
        assert_eq!(d.vrr(true), None);
        d.output.vrr_setting = VrrSetting::Unknown;
        assert!(d.vrr(true).is_some(), "unknown setting: try in fullscreen");
        assert_eq!(d.vrr(false), None);
        d.edid.as_mut().unwrap().freesync = None;
        assert_eq!(d.vrr(true), None);
    }
}
