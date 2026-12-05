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

/// Windows: registry key of a monitor's `Device Parameters` (holds `EDID`) from its
/// device interface path (`EnumDisplayDevicesW` with `EDD_GET_DEVICE_INTERFACE_NAME`):
/// `\\?\DISPLAY#GSM5B7F#5&2c3b&0&UID4352#{e6f07b5f-…}` →
/// `SYSTEM\CurrentControlSet\Enum\DISPLAY\GSM5B7F\5&2c3b&0&UID4352\Device Parameters`.
pub fn windows_edid_key(interface: &str) -> Option<String> {
    let mut parts = interface.split('#');
    let class = parts.next()?.rsplit('\\').next()?;
    let hw = parts.next()?;
    let inst = parts.next()?;
    if class.is_empty() || hw.is_empty() || inst.is_empty() || parts.next().is_none() {
        return None;
    }
    Some(format!(
        "SYSTEM\\CurrentControlSet\\Enum\\{class}\\{hw}\\{inst}\\Device Parameters"
    ))
}

/// Windows: the user's "Variable refresh rate" setting for windowed games
/// (`HKCU\Software\Microsoft\DirectX\UserGpuPreferences` value
/// `DirectXUserGlobalSettings`, e.g. `SwapEffectUpgradeEnable=1;VRROptimizeEnable=1;`).
/// On = VRR in windows too; off = only fullscreen (driver); missing = unknown.
pub fn windows_vrr_setting(value: Option<&str>) -> VrrSetting {
    let Some(v) = value else {
        return VrrSetting::Unknown;
    };
    match v
        .split(';')
        .filter_map(|kv| kv.split_once('='))
        .find(|(k, _)| k.trim() == "VRROptimizeEnable")
        .map(|(_, v)| v.trim())
    {
        Some("1") => VrrSetting::On,
        Some("0") => VrrSetting::Fullscreen,
        _ => VrrSetting::Unknown,
    }
}

/// The exact rate (from DXGI's rational mode list) behind an integer refresh as GDI
/// reports it (59 or 60 for 59.94 Hz): the nearest rate within 1 Hz.
pub fn exact_rate(rates: &[f64], integer_hz: u32) -> Option<f64> {
    let want = integer_hz as f64;
    rates
        .iter()
        .copied()
        .filter(|r| (r - want).abs() < 1.0)
        .min_by(|a, b| (a - want).abs().total_cmp(&(b - want).abs()))
}

/// The mode to switch to for `refresh` at `w`×`h`: index into `modes` of the one
/// with the nearest rate (within 0.5 Hz).
pub fn mode_for(modes: &[(u32, u32, f64)], w: u32, h: u32, refresh: f64) -> Option<usize> {
    modes
        .iter()
        .enumerate()
        .filter(|(_, m)| (m.0, m.1) == (w, h) && (m.2 - refresh).abs() < 0.5)
        .min_by(|a, b| (a.1.2 - refresh).abs().total_cmp(&(b.1.2 - refresh).abs()))
        .map(|(i, _)| i)
}

/// macOS: VRR range from `NSScreen` refresh intervals (equal = fixed rate).
pub fn macos_vrr(min_interval: f64, max_interval: f64) -> Option<(f64, f64)> {
    if min_interval <= 0.0 || max_interval <= 0.0 {
        return None;
    }
    let (lo, hi) = (1.0 / max_interval, 1.0 / min_interval);
    (hi - lo > 1.0).then_some((lo, hi))
}

fn str_of(v: &Value, key: &str) -> String {
    v[key].as_str().unwrap_or("").to_string()
}

/// Everything known about the display the window is on.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Display {
    pub output: Output,
    pub edid: Option<Edid>,
    /// VRR range the OS reports directly (macOS `NSScreen`), preferred over EDID.
    pub os_vrr: Option<(f64, f64)>,
    /// The desktop can set refresh rates the display does not list (M20: Hyprland,
    /// Sway, X11).
    pub own_modes: bool,
}

impl Display {
    /// The display itself, whatever mode it runs and whoever reported it (M20:
    /// rates tried on it): connector + EDID monitor name.
    pub fn id(&self) -> String {
        let name = self
            .edid
            .as_ref()
            .and_then(|e| e.name.clone())
            .unwrap_or_else(|| self.output.description.clone());
        format!("{} {name}", self.output.name)
    }

    /// Rates the display lists at the current resolution. winit (the fallback when
    /// the compositor does not answer) only reports the mode in use – possibly one
    /// badline set – so the EDID's timings count there.
    pub fn listed_rates(&self) -> Vec<f64> {
        if self.output.source != "winit" {
            return self.output.rates_here();
        }
        let (w, h) = (self.output.w, self.output.h);
        self.edid.as_ref().map_or_else(Vec::new, |e| {
            e.timings
                .iter()
                .filter(|t| (t.w, t.h) == (w, h))
                .map(|t| t.hz)
                .collect()
        })
    }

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
        let r = self.vrr_full(fullscreen)?;
        // The range can't exceed the current mode's rate.
        let max = self
            .output
            .refresh
            .map_or(r.max, |hz| r.max.min(hz.round().max(r.min)));
        Some(VrrRange { min: r.min, max })
    }

    /// The usable VRR range, not cut to the current mode's rate.
    pub fn vrr_full(&self, fullscreen: bool) -> Option<VrrRange> {
        let o = &self.output;
        let range = self
            .os_vrr
            .or_else(|| self.edid.as_ref().and_then(Edid::vrr_range))
            // The compositor has VRR on for this output, so the connector supports
            // it: the range descriptor is the driver's range (laptop eDP panels
            // have no FreeSync block – KC's panel: 40-60 Hz, fullscreen only).
            .or_else(|| {
                (o.vrr_active == Some(true))
                    .then(|| self.edid.as_ref()?.range)
                    .flatten()
            });
        let usable = match o.vrr_setting {
            VrrSetting::On => true,
            VrrSetting::Off => false,
            VrrSetting::Fullscreen => fullscreen,
            VrrSetting::Unknown => o.vrr_active == Some(true) || fullscreen,
        };
        let (min, max) = range?;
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
    /// Strategy the user confirmed in the setup screen when it differs from the
    /// automatic choice (used whenever it is possible here).
    pub force: Option<Kind>,
    /// Deadline margin before the VSync (s), tuned in the setup screen.
    pub margin: Option<f64>,
    /// Strategy kinds the user judged as judder/tearing in the test assistant (kept
    /// out of the automatic choice here).
    pub excluded: Vec<Kind>,
    /// Refresh rates that did not work on this display (not confirmed, or the
    /// display did not run at them – M20).
    pub bad_modes: Vec<f64>,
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
    f.vrr_full = d.vrr_full(fullscreen);
    if mode_switch_ok {
        f.modes = d.output.rates_here();
        if d.own_modes {
            f.modes.extend(own_rates(d, target));
        }
        if let Some(l) = learned {
            f.modes
                .retain(|m| !l.bad_modes.iter().any(|b| (m - b).abs() < 0.05));
        }
    }
    if let Some(l) = learned {
        if l.refresh.is_some() {
            f.refresh = l.refresh;
        }
        f.failed = l.failed.clone();
        for &k in &l.excluded {
            if !f.failed.contains(&k) {
                f.failed.push(k);
            }
        }
    }
    f
}

/// Rates the display does not list but takes (M20): every multiple of the
/// machine's frame rate inside its continuous or VRR range that no listed mode
/// already locks (within the lock tolerance – a listed 60 Hz mode serves NTSC).
pub fn own_rates(d: &Display, target: Target) -> Vec<f64> {
    let Some((min, max)) = d.edid.as_ref().and_then(Edid::own_mode_range) else {
        return Vec::new();
    };
    let listed = d.output.rates_here();
    (1..=8)
        .map(|k| k as f64 * target.hz)
        // A range limit of 60 means the 60.00 Hz mode: allow rounding.
        .filter(|&r| r >= min - 0.5 && r <= max + 0.5)
        .filter(|r| {
            !listed
                .iter()
                .any(|l| (l / r - 1.0).abs() <= super::MAX_SPEED_DEV)
        })
        .map(|r| (r * 1000.0).round() / 1000.0)
        .collect()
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
            os_vrr: None,
            own_modes: false,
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
            ..Learned::default()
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

    /// KC's laptop panel: 60 Hz listed, continuous 40-60 Hz, no FreeSync block,
    /// Hyprland VRR fullscreen only.
    fn panel() -> Display {
        let mut d = ultrawide(VrrSetting::Fullscreen);
        d.output.refresh = Some(60.003);
        d.output.modes = vec![(d.output.w, d.output.h, 60.0)];
        let e = d.edid.as_mut().unwrap();
        (e.freesync, e.range, e.continuous) = (None, Some((40.0, 60.0)), true);
        d.own_modes = true;
        d
    }

    #[test]
    fn own_modes_inside_a_continuous_range() {
        let d = panel();
        assert_eq!(own_rates(&d, Target::PAL), vec![50.125]);
        assert_eq!(
            own_rates(&d, Target::NTSC),
            Vec::<f64>::new(),
            "60 Hz is listed"
        );
        let window = Prefs {
            window_modes: true,
            ..Prefs::default()
        };
        // Window: the panel switches to 50.125 Hz and locks every frame once.
        let f = facts(Target::PAL, &d, false, None, true);
        assert_eq!(decide(&f, &window).to_string(), "mode50/1");
        assert_eq!(
            decide(&f, &Prefs::default()).to_string(),
            "blend",
            "window switching off"
        );
        // Without the continuous flag or a backend for own modes: listed modes only.
        let mut no = panel();
        no.edid.as_mut().unwrap().continuous = false;
        assert_eq!(
            decide(&facts(Target::PAL, &no, false, None, true), &window).to_string(),
            "blend"
        );
        let mut no = panel();
        no.own_modes = false;
        assert_eq!(
            decide(&facts(Target::PAL, &no, false, None, true), &window).to_string(),
            "blend"
        );
        // A rate that failed before is not tried again.
        let l = Learned {
            bad_modes: vec![50.125],
            ..Learned::default()
        };
        let f = facts(Target::PAL, &d, false, Some(&l), true);
        assert_eq!(decide(&f, &window).to_string(), "blend");
    }

    #[test]
    fn a_wide_continuous_range_offers_every_multiple() {
        // 48-144 Hz desktop monitor listing 60/120/144: PAL gets 50.125, 100.25.
        let mut d = panel();
        d.output.refresh = Some(144.0);
        d.output.modes = [60.0, 120.0, 144.0]
            .map(|r| (d.output.w, d.output.h, r))
            .to_vec();
        d.edid.as_mut().unwrap().range = Some((48.0, 144.0));
        assert_eq!(own_rates(&d, Target::PAL), vec![50.125, 100.249]);
    }

    #[test]
    fn active_vrr_takes_the_range_descriptor() {
        // Laptop panel: range 40-60 Hz, no FreeSync block, VRR in fullscreen only.
        let mut d = ultrawide(VrrSetting::Fullscreen);
        d.output.refresh = Some(60.003);
        let e = d.edid.as_mut().unwrap();
        (e.freesync, e.range) = (None, Some((40.0, 60.0)));
        assert_eq!(
            d.vrr(true),
            None,
            "no hint until the compositor switched it on"
        );
        d.output.vrr_active = Some(true);
        assert_eq!(
            d.vrr(true),
            Some(VrrRange {
                min: 40.0,
                max: 60.0
            })
        );
        assert_eq!(d.vrr(false), None, "window: fullscreen-only setting");
        let f = facts(Target::PAL, &d, true, None, false);
        assert_eq!(decide(&f, &Prefs::default()).to_string(), "vrr1");
    }

    #[test]
    fn windows_helpers() {
        assert_eq!(
            windows_edid_key(
                r"\\?\DISPLAY#GSM5B7F#5&2c3b6c1&0&UID4352#{e6f07b5f-ee97-4a90-b076-33f57bf4eaa7}"
            )
            .as_deref(),
            Some(
                r"SYSTEM\CurrentControlSet\Enum\DISPLAY\GSM5B7F\5&2c3b6c1&0&UID4352\Device Parameters"
            )
        );
        assert_eq!(windows_edid_key(r"\\?\DISPLAY#GSM5B7F"), None);
        assert_eq!(windows_edid_key(""), None);
        assert_eq!(
            windows_vrr_setting(Some("SwapEffectUpgradeEnable=1;VRROptimizeEnable=1;")),
            VrrSetting::On
        );
        assert_eq!(
            windows_vrr_setting(Some("VRROptimizeEnable=0;")),
            VrrSetting::Fullscreen
        );
        assert_eq!(
            windows_vrr_setting(Some("AutoHDREnable=1;")),
            VrrSetting::Unknown
        );
        assert_eq!(windows_vrr_setting(None), VrrSetting::Unknown);
        let rates = [50.0, 59.94, 60.0, 100.0, 119.88];
        assert_eq!(exact_rate(&rates, 59), Some(59.94));
        assert_eq!(exact_rate(&rates, 60), Some(60.0));
        assert_eq!(exact_rate(&rates, 119), Some(119.88));
        assert_eq!(exact_rate(&rates, 75), None);
        let modes = [
            (1920, 1080, 60.0),
            (1920, 1080, 50.0),
            (1280, 720, 50.0),
            (1920, 1080, 100.0),
        ];
        assert_eq!(mode_for(&modes, 1920, 1080, 50.0), Some(1));
        assert_eq!(mode_for(&modes, 1920, 1080, 100.25), Some(3));
        assert_eq!(mode_for(&modes, 1280, 720, 60.0), None);
    }

    #[test]
    fn macos_range_and_os_vrr_wins() {
        assert_eq!(macos_vrr(1.0 / 60.0, 1.0 / 60.0), None);
        let (lo, hi) = macos_vrr(1.0 / 120.0, 1.0 / 48.0).unwrap();
        assert!((lo - 48.0).abs() < 1e-9 && (hi - 120.0).abs() < 1e-9);
        assert_eq!(macos_vrr(0.0, 0.0), None);
        let d = Display {
            output: Output {
                refresh: Some(120.0),
                vrr_setting: VrrSetting::On,
                ..Output::default()
            },
            edid: None,
            os_vrr: Some((48.0, 120.0)),
            own_modes: false,
        };
        assert_eq!(
            d.vrr(false),
            Some(VrrRange {
                min: 48.0,
                max: 120.0
            })
        );
        let f = facts(Target::PAL, &d, false, None, false);
        assert_eq!(decide(&f, &Prefs::default()).to_string(), "vrr1");
    }
}
