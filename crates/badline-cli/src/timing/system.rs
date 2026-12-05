//! System changes (M13 S4): which display settings badline may change on this host
//! (mode, VRR), what it proposes to the user, and the exact commands, IPC requests and
//! files each desktop needs. Pure – running them, the journal and elevation live in
//! the GUI's `system` module. See SPEC "Decisions (M13 S4 system changes)".
//!
//! Only Hyprland is checked live; Sway, KDE, GNOME and X11 are covered by the unit
//! tests of the generated commands (verify on real desktops).

use serde_json::Value;

use super::host::{self, Display, Learned, Output, VrrSetting};
use super::{Kind, Prefs, Target, decide};

/// The desktop (or OS) that owns the display settings.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Backend {
    /// Hyprland; `lua` = Lua config (0.55+), else hyprlang (`hyprland.conf`).
    Hyprland {
        lua: bool,
    },
    Sway,
    Kde,
    Gnome,
    X11,
    Windows,
    MacOs,
}

impl Backend {
    pub fn name(self) -> &'static str {
        match self {
            Backend::Hyprland { .. } => "hyprland",
            Backend::Sway => "sway",
            Backend::Kde => "kde",
            Backend::Gnome => "gnome",
            Backend::X11 => "x11",
            Backend::Windows => "windows",
            Backend::MacOs => "macos",
        }
    }

    /// A session mode switch changes the desktop's state (not only ours), so it
    /// needs the user's consent. Windows, macOS and X11 switch for the process (the
    /// OS or our journal reverts it), like a game does.
    pub fn needs_consent(self) -> bool {
        matches!(
            self,
            Backend::Hyprland { .. } | Backend::Sway | Backend::Kde | Backend::Gnome
        )
    }

    /// The desktop can set a refresh rate the display does not list (M20; X11
    /// through a generated CVT modeline).
    pub fn own_modes(self) -> bool {
        matches!(
            self,
            Backend::Hyprland { .. } | Backend::Sway | Backend::X11
        )
    }

    /// badline can turn VRR on here (macOS: system setting without an API).
    pub fn can_vrr(self) -> bool {
        !matches!(self, Backend::MacOs)
    }

    /// VRR can be switched for this session (X11: only a config file, active after
    /// an X restart).
    pub fn vrr_session(self) -> bool {
        !matches!(self, Backend::X11 | Backend::MacOs)
    }

    /// A permanent change is possible (drop-in file, OS registry, compositor config).
    pub fn can_persist(self) -> bool {
        true
    }
}

/// Which backend owns the displays, from the environment (`get` = env lookup) and
/// the OS. `hypr_lua`: `~/.config/hypr/hyprland.lua` exists.
pub fn backend(get: impl Fn(&str) -> Option<String>, hypr_lua: bool) -> Option<Backend> {
    if cfg!(windows) {
        return Some(Backend::Windows);
    }
    if cfg!(target_os = "macos") {
        return Some(Backend::MacOs);
    }
    if get("HYPRLAND_INSTANCE_SIGNATURE").is_some() {
        return Some(Backend::Hyprland { lua: hypr_lua });
    }
    if get("SWAYSOCK").is_some() {
        return Some(Backend::Sway);
    }
    let wayland = get("WAYLAND_DISPLAY").is_some();
    if wayland {
        let desk = get("XDG_CURRENT_DESKTOP")
            .unwrap_or_default()
            .to_uppercase();
        if desk.split(':').any(|d| d == "KDE") {
            return Some(Backend::Kde);
        }
        if desk.split(':').any(|d| d == "GNOME") {
            return Some(Backend::Gnome);
        }
        return None;
    }
    get("DISPLAY").map(|_| Backend::X11)
}

/// A change badline proposes in the display setup.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Proposal {
    /// Switch to this refresh rate (VSync lock there).
    Mode { refresh: f64 },
    /// Turn VRR on (fullscreen only where the desktop has that setting).
    VrrOn,
}

impl Proposal {
    pub fn what(self) -> &'static str {
        match self {
            Proposal::Mode { .. } => "mode",
            Proposal::VrrOn => "vrr",
        }
    }
}

/// How good a strategy kind is for the proposals: even motion first.
fn rank(k: Kind) -> u8 {
    match k {
        Kind::Vrr | Kind::Lock | Kind::ModeSwitch => 2,
        Kind::Cadence => 1,
        Kind::Blend => 0,
    }
}

/// System changes that would give smoother motion than what runs now on `d`
/// (`fullscreen` = the window state to judge). Mode: a rate at the current
/// resolution that allows a VSync lock; VRR: the display has a range but VRR is off.
pub fn proposals(
    target: Target,
    d: &Display,
    fullscreen: bool,
    learned: Option<&Learned>,
    prefs: &Prefs,
    backend: Backend,
) -> Vec<Proposal> {
    let prefs = Prefs {
        mode_switch: false,
        force: None,
        ..prefs.clone()
    };
    // Measured refresh rates belong to the current mode only.
    let other_mode = learned.map(|l| Learned {
        refresh: None,
        ..l.clone()
    });
    let now = decide(&host::facts(target, d, fullscreen, learned, false), &prefs);
    let mut out = Vec::new();
    if rank(now.strategy.kind()) == 2 {
        return out;
    }
    let vrr_range = d
        .os_vrr
        .or_else(|| d.edid.as_ref().and_then(|e| e.vrr_range()));
    if backend.can_vrr() && d.output.vrr_setting == VrrSetting::Off && vrr_range.is_some() {
        let mut on = d.clone();
        on.output.vrr_setting = if fullscreen {
            VrrSetting::Fullscreen
        } else {
            VrrSetting::On
        };
        let with = decide(
            &host::facts(target, &on, fullscreen, learned, false),
            &prefs,
        );
        if with.strategy.kind() == Kind::Vrr {
            out.push(Proposal::VrrOn);
        }
    }
    let cur = d.output.refresh.unwrap_or(0.0);
    let best = d
        .output
        .rates_here()
        .into_iter()
        .filter(|&r| (r - cur).abs() >= 0.01)
        .filter_map(|r| {
            let mut m = d.clone();
            m.output.refresh = Some(r);
            let dec = decide(
                &host::facts(target, &m, fullscreen, other_mode.as_ref(), false),
                &prefs,
            );
            (dec.strategy.kind() == Kind::Lock).then_some((r, dec.speed))
        })
        // Most exact speed, then the higher rate (lower latency).
        .min_by(|a, b| {
            let dev = |x: &(f64, f64)| ((x.1 - 1.0).abs() * 1e4).round();
            dev(a).total_cmp(&dev(b)).then(b.0.total_cmp(&a.0))
        });
    if let Some((refresh, _)) = best {
        out.push(Proposal::Mode { refresh });
    }
    out
}

// ---------------------------------------------------------------------------------
// Hyprland

/// A Hyprland monitor with what a monitor rule needs to reproduce it.
#[derive(Clone, Debug, PartialEq)]
pub struct HyprMonitor {
    pub name: String,
    pub description: String,
    pub w: u32,
    pub h: u32,
    pub refresh: f64,
    pub x: i64,
    pub y: i64,
    pub scale: f64,
    pub transform: i64,
}

/// Hyprland `j/monitors` → monitors with position, scale and transform.
pub fn hypr_monitors(json: &str) -> Vec<HyprMonitor> {
    let Ok(Value::Array(mons)) = serde_json::from_str::<Value>(json) else {
        return Vec::new();
    };
    mons.iter()
        .map(|m| HyprMonitor {
            name: m["name"].as_str().unwrap_or("").into(),
            description: m["description"].as_str().unwrap_or("").into(),
            w: m["width"].as_u64().unwrap_or(0) as u32,
            h: m["height"].as_u64().unwrap_or(0) as u32,
            refresh: m["refreshRate"].as_f64().unwrap_or(0.0),
            x: m["x"].as_i64().unwrap_or(0),
            y: m["y"].as_i64().unwrap_or(0),
            scale: m["scale"].as_f64().unwrap_or(1.0),
            transform: m["transform"].as_i64().unwrap_or(0),
        })
        .collect()
}

fn lua_str(s: &str) -> String {
    let mut o = String::from("\"");
    for c in s.chars() {
        match c {
            '"' | '\\' => {
                o.push('\\');
                o.push(c);
            }
            '\n' => o.push_str("\\n"),
            c => o.push(c),
        }
    }
    o.push('"');
    o
}

/// Hyprland matches rules by description when one is known (`desc:…`, stable
/// across connector renames), else by connector.
fn hypr_target(m: &HyprMonitor) -> String {
    if m.description.is_empty() {
        m.name.clone()
    } else {
        format!("desc:{}", m.description)
    }
}

/// Number without trailing zeros (`1`, `1.25`).
fn num(v: f64) -> String {
    let s = format!("{v:.3}");
    s.trim_end_matches('0').trim_end_matches('.').to_string()
}

/// The monitor rule for `m` at `refresh` Hz – Lua (`hl.monitor({…})`) or hyprlang
/// (`desc:…, WxH@R, XxY, scale, transform, T`).
pub fn hypr_rule(m: &HyprMonitor, refresh: f64, lua: bool) -> String {
    let mode = format!("{}x{}@{:.2}", m.w, m.h, refresh);
    if lua {
        let mut s = format!(
            "hl.monitor({{ output = {}, mode = \"{mode}\", position = \"{}x{}\", scale = {}",
            lua_str(&hypr_target(m)),
            m.x,
            m.y,
            num(m.scale)
        );
        if m.transform != 0 {
            s.push_str(&format!(", transform = {}", m.transform));
        }
        s.push_str(" })");
        s
    } else {
        let mut s = format!(
            "{}, {mode}, {}x{}, {}",
            hypr_target(m),
            m.x,
            m.y,
            num(m.scale)
        );
        if m.transform != 0 {
            s.push_str(&format!(", transform, {}", m.transform));
        }
        s
    }
}

/// Socket request that applies a monitor rule now (until the config is reloaded).
pub fn hypr_mode_request(m: &HyprMonitor, refresh: f64, lua: bool) -> String {
    if lua {
        format!("eval {}", hypr_rule(m, refresh, true))
    } else {
        format!("keyword monitor {}", hypr_rule(m, refresh, false))
    }
}

/// Socket request that sets `misc:vrr` (0 off, 1 on, 2 fullscreen only).
pub fn hypr_vrr_request(value: i64, lua: bool) -> String {
    if lua {
        format!("eval {}", hypr_vrr_line(value, true))
    } else {
        format!("keyword misc:vrr {value}")
    }
}

/// Config line for `misc:vrr`.
pub fn hypr_vrr_line(value: i64, lua: bool) -> String {
    if lua {
        format!("hl.config({{ misc = {{ vrr = {value} }} }})")
    } else {
        format!("misc:vrr = {value}")
    }
}

/// Config line for a monitor rule.
pub fn hypr_mode_line(m: &HyprMonitor, refresh: f64, lua: bool) -> String {
    if lua {
        hypr_rule(m, refresh, true)
    } else {
        format!("monitor = {}", hypr_rule(m, refresh, false))
    }
}

/// Did the socket accept the request? (`ok`; errors start with `error`.)
pub fn hypr_ok(answer: &str) -> Result<(), String> {
    let a = answer.trim();
    if a == "ok" || a.is_empty() {
        Ok(())
    } else {
        Err(a.to_string())
    }
}

// ---------------------------------------------------------------------------------
// Drop-in config files (Hyprland, Sway): badline writes its own file and adds one
// include line to the main config; a reset removes both.

/// Marker comment on badline's include line.
pub const INCLUDE_MARK: &str = "badline display settings";

/// The include line for the main config. `lua`: Hyprland Lua config.
pub fn include_line(dropin: &str, backend: Backend) -> String {
    match backend {
        Backend::Hyprland { lua: true } => {
            format!("pcall(dofile, {}) -- {INCLUDE_MARK}", lua_str(dropin))
        }
        Backend::Hyprland { lua: false } => format!("source = {dropin} # {INCLUDE_MARK}"),
        _ => format!("include {dropin} # {INCLUDE_MARK}"),
    }
}

/// `main` with badline's include line appended (unchanged if it is there already).
pub fn add_include(main: &str, line: &str) -> String {
    if main.lines().any(|l| l.contains(INCLUDE_MARK)) {
        return main.to_string();
    }
    let mut s = main.to_string();
    if !s.is_empty() && !s.ends_with('\n') {
        s.push('\n');
    }
    s.push_str(line);
    s.push('\n');
    s
}

/// `main` without badline's include line.
pub fn remove_include(main: &str) -> String {
    let mut s: String = main
        .lines()
        .filter(|l| !l.contains(INCLUDE_MARK))
        .map(|l| format!("{l}\n"))
        .collect();
    if !main.ends_with('\n') && s.ends_with('\n') {
        s.pop();
    }
    s
}

/// Set (or replace) the line for `key` in badline's drop-in file. Each setting is
/// one line tagged with a trailing `badline:<key>` comment.
pub fn dropin_set(dropin: &str, key: &str, line: &str, backend: Backend) -> String {
    let tag = format!("badline:{key}");
    let comment = if matches!(backend, Backend::Hyprland { lua: true }) {
        "--"
    } else {
        "#"
    };
    let mut lines: Vec<String> = dropin
        .lines()
        .filter(|l| !l.ends_with(&tag))
        .map(String::from)
        .collect();
    if lines.is_empty() {
        lines.push(format!(
            "{comment} Written by badline (display setup); remove with its Reset button."
        ));
    }
    lines.push(format!("{line} {comment} {tag}"));
    lines.join("\n") + "\n"
}

/// The drop-in without `key`'s line; `None` when nothing but the header is left.
pub fn dropin_remove(dropin: &str, key: &str) -> Option<String> {
    let tag = format!("badline:{key}");
    let lines: Vec<&str> = dropin.lines().filter(|l| !l.ends_with(&tag)).collect();
    lines
        .iter()
        .any(|l| l.contains("badline:"))
        .then(|| lines.join("\n") + "\n")
}

// ---------------------------------------------------------------------------------
// Sway (IPC RUN_COMMAND)

fn sway_quote(s: &str) -> String {
    format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
}

/// `custom`: a rate the output does not list (`--custom` builds the timing).
pub fn sway_mode_cmd(output: &str, w: u32, h: u32, refresh: f64, custom: bool) -> String {
    let flag = if custom { "--custom " } else { "" };
    format!(
        "output {} mode {flag}{w}x{h}@{refresh:.3}Hz",
        sway_quote(output)
    )
}

pub fn sway_vrr_cmd(output: &str, on: bool) -> String {
    format!(
        "output {} adaptive_sync {}",
        sway_quote(output),
        if on { "on" } else { "off" }
    )
}

/// Sway answers RUN_COMMAND with `[{"success": true}, …]`.
pub fn sway_ok(answer: &str) -> Result<(), String> {
    let v: Value = serde_json::from_str(answer).map_err(|e| e.to_string())?;
    let all = v.as_array().ok_or("unexpected answer")?;
    for r in all {
        if r["success"].as_bool() != Some(true) {
            return Err(r["error"].as_str().unwrap_or("command failed").to_string());
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------------
// KDE Plasma (kscreen-doctor; its changes are saved by KScreen, so a session change
// is reverted by badline)

#[derive(Clone, Debug, PartialEq)]
pub struct KdeOutput {
    pub name: String,
    pub current: String,
    /// (mode id, w, h, Hz)
    pub modes: Vec<(String, u32, u32, f64)>,
    /// 0 never, 1 always, 2 automatic (fullscreen).
    pub vrr_policy: Option<i64>,
}

fn json_id(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
        _ => String::new(),
    }
}

/// `kscreen-doctor -j` → enabled outputs (verify against a real Plasma 6).
pub fn kde_outputs(json: &str) -> Vec<KdeOutput> {
    let v: Value = serde_json::from_str(json).unwrap_or(Value::Null);
    let Some(outs) = v["outputs"].as_array() else {
        return Vec::new();
    };
    outs.iter()
        .filter(|o| o["enabled"].as_bool() != Some(false))
        .map(|o| KdeOutput {
            name: o["name"].as_str().unwrap_or("").into(),
            current: json_id(&o["currentModeId"]),
            modes: o["modes"]
                .as_array()
                .map(|a| {
                    a.iter()
                        .filter_map(|m| {
                            Some((
                                json_id(&m["id"]),
                                m["size"]["width"].as_u64()? as u32,
                                m["size"]["height"].as_u64()? as u32,
                                m["refreshRate"].as_f64()?,
                            ))
                        })
                        .collect()
                })
                .unwrap_or_default(),
            vrr_policy: o["vrrPolicy"].as_i64(),
        })
        .collect()
}

impl KdeOutput {
    /// As a host [`Output`] (modes for the decision).
    pub fn output(&self) -> Output {
        let cur = self.modes.iter().find(|m| m.0 == self.current);
        Output {
            name: self.name.clone(),
            w: cur.map_or(0, |m| m.1),
            h: cur.map_or(0, |m| m.2),
            refresh: cur.map(|m| m.3),
            modes: self.modes.iter().map(|m| (m.1, m.2, m.3)).collect(),
            vrr_active: None,
            vrr_setting: match self.vrr_policy {
                Some(0) => VrrSetting::Off,
                Some(1) => VrrSetting::On,
                Some(2) => VrrSetting::Fullscreen,
                _ => VrrSetting::Unknown,
            },
            source: "kde",
            ..Output::default()
        }
    }

    /// Mode id for `refresh` at the current resolution.
    pub fn mode_id(&self, refresh: f64) -> Option<String> {
        let cur = self.modes.iter().find(|m| m.0 == self.current)?;
        let list: Vec<(u32, u32, f64)> = self.modes.iter().map(|m| (m.1, m.2, m.3)).collect();
        host::mode_for(&list, cur.1, cur.2, refresh).map(|i| self.modes[i].0.clone())
    }
}

pub fn kde_mode_args(output: &str, mode_id: &str) -> Vec<String> {
    vec![format!("output.{output}.mode.{mode_id}")]
}

pub fn kde_vrr_args(output: &str, policy: i64) -> Vec<String> {
    let p = match policy {
        0 => "never",
        1 => "always",
        _ => "automatic",
    };
    vec![format!("output.{output}.vrrpolicy.{p}")]
}

// ---------------------------------------------------------------------------------
// GNOME (Mutter DisplayConfig over D-Bus, through `gdbus call`; GVariant text)

/// A parsed GVariant text value (the subset `gdbus` prints).
#[derive(Clone, Debug, PartialEq)]
pub enum GVar {
    Str(String),
    Num(f64),
    Bool(bool),
    Tuple(Vec<GVar>),
    Array(Vec<GVar>),
    Dict(Vec<(GVar, GVar)>),
    Variant(Box<GVar>),
    Nothing,
}

impl GVar {
    pub fn at(&self, i: usize) -> &GVar {
        match self {
            GVar::Tuple(v) | GVar::Array(v) => v.get(i).unwrap_or(&GVar::Nothing),
            _ => &GVar::Nothing,
        }
    }

    pub fn items(&self) -> &[GVar] {
        match self {
            GVar::Tuple(v) | GVar::Array(v) => v,
            _ => &[],
        }
    }

    pub fn str(&self) -> &str {
        match self {
            GVar::Str(s) => s,
            GVar::Variant(v) => v.str(),
            _ => "",
        }
    }

    pub fn num(&self) -> f64 {
        match self {
            GVar::Num(n) => *n,
            GVar::Variant(v) => v.num(),
            _ => 0.0,
        }
    }

    pub fn bool(&self) -> bool {
        match self {
            GVar::Bool(b) => *b,
            GVar::Variant(v) => v.bool(),
            _ => false,
        }
    }

    /// Value of `key` in a dictionary.
    pub fn get(&self, key: &str) -> &GVar {
        match self {
            GVar::Dict(d) => d
                .iter()
                .find(|(k, _)| k.str() == key)
                .map_or(&GVar::Nothing, |(_, v)| v),
            _ => &GVar::Nothing,
        }
    }
}

/// Parse GVariant text as `gdbus call` prints it.
pub fn gvariant(s: &str) -> Option<GVar> {
    let mut p = GParser {
        s: s.as_bytes(),
        i: 0,
    };
    let v = p.value()?;
    p.ws();
    Some(v)
}

struct GParser<'a> {
    s: &'a [u8],
    i: usize,
}

impl GParser<'_> {
    fn ws(&mut self) {
        while self.i < self.s.len() && self.s[self.i].is_ascii_whitespace() {
            self.i += 1;
        }
    }

    fn peek(&mut self) -> Option<u8> {
        self.ws();
        self.s.get(self.i).copied()
    }

    fn eat(&mut self, c: u8) -> bool {
        if self.peek() == Some(c) {
            self.i += 1;
            true
        } else {
            false
        }
    }

    fn word(&mut self) -> &str {
        self.ws();
        let st = self.i;
        while self.i < self.s.len()
            && (self.s[self.i].is_ascii_alphanumeric() || b"_-+.".contains(&self.s[self.i]))
        {
            self.i += 1;
        }
        std::str::from_utf8(&self.s[st..self.i]).unwrap_or("")
    }

    fn seq(&mut self, close: u8) -> Option<Vec<GVar>> {
        let mut v = Vec::new();
        if self.eat(close) {
            return Some(v);
        }
        loop {
            v.push(self.value()?);
            if self.eat(close) {
                return Some(v);
            }
            if !self.eat(b',') {
                return None;
            }
            // `(x,)` = one-element tuple.
            if self.eat(close) {
                return Some(v);
            }
        }
    }

    fn string(&mut self, q: u8) -> Option<GVar> {
        self.i += 1;
        let mut out = Vec::new();
        while let Some(&c) = self.s.get(self.i) {
            self.i += 1;
            match c {
                b'\\' => {
                    let e = *self.s.get(self.i)?;
                    self.i += 1;
                    out.push(match e {
                        b'n' => b'\n',
                        b't' => b'\t',
                        e => e,
                    });
                }
                c if c == q => return Some(GVar::Str(String::from_utf8_lossy(&out).into())),
                c => out.push(c),
            }
        }
        None
    }

    fn value(&mut self) -> Option<GVar> {
        match self.peek()? {
            b'(' => {
                self.i += 1;
                self.seq(b')').map(GVar::Tuple)
            }
            b'[' => {
                self.i += 1;
                self.seq(b']').map(GVar::Array)
            }
            b'<' => {
                self.i += 1;
                let v = self.value()?;
                self.eat(b'>').then(|| GVar::Variant(Box::new(v)))
            }
            b'{' => {
                self.i += 1;
                let mut d = Vec::new();
                if self.eat(b'}') {
                    return Some(GVar::Dict(d));
                }
                loop {
                    let k = self.value()?;
                    if !self.eat(b':') {
                        return None;
                    }
                    d.push((k, self.value()?));
                    if self.eat(b'}') {
                        return Some(GVar::Dict(d));
                    }
                    if !self.eat(b',') {
                        return None;
                    }
                }
            }
            q @ (b'\'' | b'"') => self.string(q),
            b'@' => {
                // Type annotation (`@a{sv} {}`): skip the signature.
                while self.i < self.s.len() && !self.s[self.i].is_ascii_whitespace() {
                    self.i += 1;
                }
                self.value()
            }
            _ => {
                let w = self.word().to_string();
                match w.as_str() {
                    "true" => Some(GVar::Bool(true)),
                    "false" => Some(GVar::Bool(false)),
                    "nothing" => Some(GVar::Nothing),
                    "byte" | "int16" | "uint16" | "int32" | "uint32" | "int64" | "uint64"
                    | "double" | "handle" | "objectpath" | "signature" | "just" => self.value(),
                    w => w.parse().ok().map(GVar::Num),
                }
            }
        }
    }
}

/// One mode of a GNOME monitor.
#[derive(Clone, Debug, PartialEq)]
pub struct GnomeMode {
    pub id: String,
    pub w: u32,
    pub h: u32,
    pub refresh: f64,
    pub current: bool,
    /// `refresh-rate-mode` = `variable` (Mutter VRR modes, GNOME 46+, verify).
    pub variable: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct GnomeMonitor {
    pub connector: String,
    pub modes: Vec<GnomeMode>,
}

/// A logical monitor as `ApplyMonitorsConfig` wants it back.
#[derive(Clone, Debug, PartialEq)]
pub struct GnomeLogical {
    pub x: i64,
    pub y: i64,
    pub scale: f64,
    pub transform: u32,
    pub primary: bool,
    pub connectors: Vec<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct GnomeState {
    pub serial: u32,
    pub monitors: Vec<GnomeMonitor>,
    pub logical: Vec<GnomeLogical>,
}

/// `GetCurrentState` answer → state.
pub fn gnome_state(text: &str) -> Option<GnomeState> {
    let v = gvariant(text)?;
    let monitors = v
        .at(1)
        .items()
        .iter()
        .map(|m| GnomeMonitor {
            connector: m.at(0).at(0).str().to_string(),
            modes: m
                .at(1)
                .items()
                .iter()
                .map(|md| GnomeMode {
                    id: md.at(0).str().to_string(),
                    w: md.at(1).num() as u32,
                    h: md.at(2).num() as u32,
                    refresh: md.at(3).num(),
                    current: md.at(6).get("is-current").bool(),
                    variable: md.at(6).get("refresh-rate-mode").str() == "variable",
                })
                .collect(),
        })
        .collect();
    let logical = v
        .at(2)
        .items()
        .iter()
        .map(|l| GnomeLogical {
            x: l.at(0).num() as i64,
            y: l.at(1).num() as i64,
            scale: l.at(2).num(),
            transform: l.at(3).num() as u32,
            primary: l.at(4).bool(),
            connectors: l
                .at(5)
                .items()
                .iter()
                .map(|c| c.at(0).str().into())
                .collect(),
        })
        .collect();
    Some(GnomeState {
        serial: v.at(0).num() as u32,
        monitors,
        logical,
    })
}

impl GnomeMonitor {
    pub fn current(&self) -> Option<&GnomeMode> {
        self.modes.iter().find(|m| m.current)
    }

    pub fn output(&self) -> Output {
        let cur = self.current();
        let has_vrr = self.modes.iter().any(|m| m.variable);
        Output {
            name: self.connector.clone(),
            w: cur.map_or(0, |m| m.w),
            h: cur.map_or(0, |m| m.h),
            refresh: cur.map(|m| m.refresh),
            modes: self
                .modes
                .iter()
                .filter(|m| !m.variable)
                .map(|m| (m.w, m.h, m.refresh))
                .collect(),
            vrr_active: cur.map(|m| m.variable),
            vrr_setting: match cur {
                Some(m) if m.variable => VrrSetting::On,
                Some(_) if has_vrr => VrrSetting::Off,
                _ => VrrSetting::Unknown,
            },
            source: "gnome",
            ..Output::default()
        }
    }

    /// Mode id at the current resolution for `refresh` (`variable`: a VRR mode).
    pub fn mode_id(&self, refresh: f64, variable: bool) -> Option<String> {
        let cur = self.current()?;
        self.modes
            .iter()
            .filter(|m| (m.w, m.h) == (cur.w, cur.h) && m.variable == variable)
            .filter(|m| (m.refresh - refresh).abs() < 0.5)
            .min_by(|a, b| {
                (a.refresh - refresh)
                    .abs()
                    .total_cmp(&(b.refresh - refresh).abs())
            })
            .map(|m| m.id.clone())
    }
}

fn gv_str(s: &str) -> String {
    format!("'{}'", s.replace('\\', "\\\\").replace('\'', "\\'"))
}

/// `gdbus call` arguments for `ApplyMonitorsConfig` with `connector` set to
/// `mode_id` and everything else as it is. `persistent`: method 2 (saved to
/// monitors.xml), else 1 (temporary).
pub fn gnome_apply_args(
    st: &GnomeState,
    connector: &str,
    mode_id: &str,
    persistent: bool,
) -> Vec<String> {
    let logical: Vec<String> = st
        .logical
        .iter()
        .map(|l| {
            let mons: Vec<String> = l
                .connectors
                .iter()
                .map(|c| {
                    let id = if c == connector {
                        mode_id.to_string()
                    } else {
                        st.monitors
                            .iter()
                            .find(|m| &m.connector == c)
                            .and_then(|m| m.current())
                            .map_or(String::new(), |m| m.id.clone())
                    };
                    format!("({}, {}, @a{{sv}} {{}})", gv_str(c), gv_str(&id))
                })
                .collect();
            format!(
                "({}, {}, {}, uint32 {}, {}, [{}])",
                l.x,
                l.y,
                l.scale,
                l.transform,
                l.primary,
                mons.join(", ")
            )
        })
        .collect();
    let mut a: Vec<String> = [
        "call",
        "--session",
        "--dest",
        "org.gnome.Mutter.DisplayConfig",
        "--object-path",
        "/org/gnome/Mutter/DisplayConfig",
        "--method",
        "org.gnome.Mutter.DisplayConfig.ApplyMonitorsConfig",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    a.push(st.serial.to_string());
    a.push(if persistent { "2" } else { "1" }.into());
    a.push(format!("[{}]", logical.join(", ")));
    a.push("{}".into());
    a
}

pub fn gnome_state_args() -> Vec<String> {
    [
        "call",
        "--session",
        "--dest",
        "org.gnome.Mutter.DisplayConfig",
        "--object-path",
        "/org/gnome/Mutter/DisplayConfig",
        "--method",
        "org.gnome.Mutter.DisplayConfig.GetCurrentState",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect()
}

// ---------------------------------------------------------------------------------
// X11 (XRandR command line; VRR = an Xorg config file, needs root and an X restart)

#[derive(Clone, Debug, PartialEq)]
pub struct XrandrOutput {
    pub name: String,
    /// (w, h, Hz, current)
    pub modes: Vec<(u32, u32, f64, bool)>,
}

impl XrandrOutput {
    pub fn current(&self) -> Option<(u32, u32, f64)> {
        self.modes.iter().find(|m| m.3).map(|m| (m.0, m.1, m.2))
    }
}

/// `xrandr --query` → connected outputs with their modes.
pub fn xrandr_outputs(text: &str) -> Vec<XrandrOutput> {
    let mut out: Vec<XrandrOutput> = Vec::new();
    let mut cur: Option<XrandrOutput> = None;
    for line in text.lines() {
        if !line.starts_with(' ') {
            out.extend(cur.take());
            let mut it = line.split_whitespace();
            if let (Some(name), Some("connected")) = (it.next(), it.next()) {
                cur = Some(XrandrOutput {
                    name: name.into(),
                    modes: Vec::new(),
                });
            }
            continue;
        }
        let Some(o) = cur.as_mut() else {
            continue;
        };
        let mut it = line.split_whitespace();
        let Some((w, h)) = it.next().and_then(|r| r.split_once('x')) else {
            continue;
        };
        let (Ok(w), Ok(h)) = (w.parse::<u32>(), h.trim_end_matches('i').parse::<u32>()) else {
            continue;
        };
        for r in it {
            let current = r.contains('*');
            let hz = r.trim_end_matches(['*', '+']);
            if let Ok(hz) = hz.parse::<f64>() {
                o.modes.push((w, h, hz, current));
            }
        }
    }
    out.extend(cur);
    out
}

/// A video timing for X11 (`xrandr --newmode`): VESA CVT with normal blanking
/// (the formula of the public CVT standard; same timings as the `cvt` tool), but
/// with the pixel clock taken exactly from the wanted rate (`cvt` rounds it to
/// 0.25 MHz: 50.125 Hz would run at 50.01 Hz).
#[derive(Clone, Debug, PartialEq)]
pub struct Modeline {
    pub name: String,
    pub clock_khz: u64,
    /// Active, sync start, sync end, total.
    pub h: [u32; 4],
    pub v: [u32; 4],
}

impl Modeline {
    /// The refresh rate the timing really gives.
    pub fn hz(&self) -> f64 {
        self.clock_khz as f64 * 1000.0 / (self.h[3] as f64 * self.v[3] as f64)
    }
}

/// CVT timing for `w`×`h` at `hz`. `None` when the width is no multiple of 8 (CVT
/// would change it, and the mode would not fit the output).
pub fn cvt(w: u32, h: u32, hz: f64) -> Option<Modeline> {
    const MIN_VSYNC_BP: f64 = 550.0; // µs
    const V_FRONT: u32 = 3;
    const MIN_V_BACK: u32 = 6;
    if !w.is_multiple_of(8) || w == 0 || h == 0 || hz <= 0.0 {
        return None;
    }
    // Vertical sync width by aspect ratio.
    let vsync = [(4, 3, 4), (16, 9, 5), (16, 10, 6), (5, 4, 7), (15, 9, 7)]
        .iter()
        .find(|&&(a, b, _)| h * a / b == w)
        .map_or(10, |&(_, _, v)| v);
    let h_period = (1.0 / hz - MIN_VSYNC_BP / 1e6) / (h + V_FRONT) as f64 * 1e6;
    let vsync_bp = ((MIN_VSYNC_BP / h_period).floor() as u32 + 1).max(vsync + MIN_V_BACK);
    let v_total = h + vsync_bp + V_FRONT;
    let duty = (30.0 - 300.0 * h_period / 1000.0).max(20.0);
    let h_blank = ((w as f64 * duty / (100.0 - duty) / 16.0).floor() as u32) * 16;
    let h_total = w + h_blank;
    let h_sync = ((h_total as f64 * 0.08 / 8.0).floor() as u32) * 8;
    let h_sync_end = w + h_blank / 2;
    let clock_khz = (hz * h_total as f64 * v_total as f64 / 1000.0).round() as u64;
    Some(Modeline {
        name: format!("badline_{w}x{h}_{hz:.2}"),
        clock_khz,
        h: [w, h_sync_end - h_sync, h_sync_end, h_total],
        v: [h, h + V_FRONT, h + V_FRONT + vsync, v_total],
    })
}

/// xrandr steps that add `m` and switch `output` to it.
pub fn xrandr_own_mode_args(output: &str, m: &Modeline) -> Vec<Vec<String>> {
    let mut newmode = vec![
        "--newmode".to_string(),
        m.name.clone(),
        format!("{:.3}", m.clock_khz as f64 / 1000.0),
    ];
    newmode.extend(m.h.iter().chain(&m.v).map(|n| n.to_string()));
    newmode.extend(["-hsync".to_string(), "+vsync".to_string()]);
    vec![
        newmode,
        vec!["--addmode".into(), output.into(), m.name.clone()],
        vec![
            "--output".into(),
            output.into(),
            "--mode".into(),
            m.name.clone(),
        ],
    ]
}

/// xrandr steps that remove an added mode again (after switching away from it).
pub fn xrandr_remove_mode_args(output: &str, m: &Modeline) -> Vec<Vec<String>> {
    vec![
        vec!["--delmode".into(), output.into(), m.name.clone()],
        vec!["--rmmode".into(), m.name.clone()],
    ]
}

pub fn xrandr_args(output: &str, w: u32, h: u32, refresh: f64) -> Vec<String> {
    vec![
        "--output".into(),
        output.into(),
        "--mode".into(),
        format!("{w}x{h}"),
        "--rate".into(),
        format!("{refresh:.2}"),
    ]
}

/// Where badline's Xorg VRR file goes.
pub const XORG_VRR_PATH: &str = "/etc/X11/xorg.conf.d/90-badline-vrr.conf";

/// Xorg snippet that turns VRR on for `driver` (the kernel driver of the GPU:
/// `amdgpu` → the amdgpu DDX; `i915`/`xe` → modesetting). None: no Xorg option
/// (NVIDIA: nvidia-settings).
pub fn xorg_vrr_conf(driver: &str) -> Option<String> {
    let ddx = match driver {
        "amdgpu" => "amdgpu",
        "i915" | "xe" => "modesetting",
        _ => return None,
    };
    Some(format!(
        "# Written by badline (display setup): variable refresh rate.\n\
         # Remove with the Reset button in badline's display setup.\n\
         Section \"Device\"\n    Identifier \"badline-vrr\"\n    Driver \"{ddx}\"\n    \
         Option \"VariableRefresh\" \"true\"\nEndSection\n"
    ))
}

// ---------------------------------------------------------------------------------
// Windows (HKCU UserGpuPreferences → DirectXUserGlobalSettings)

/// The settings string with `VRROptimizeEnable` set (other keys kept).
pub fn windows_vrr_value(old: Option<&str>, on: bool) -> String {
    let mut parts: Vec<String> = old
        .unwrap_or("")
        .split(';')
        .map(str::trim)
        .filter(|kv| !kv.is_empty())
        .filter(|kv| kv.split('=').next().map(str::trim) != Some("VRROptimizeEnable"))
        .map(String::from)
        .collect();
    parts.push(format!("VRROptimizeEnable={};", u8::from(on)));
    let mut s = parts.join(";");
    if !s.ends_with(';') {
        s.push(';');
    }
    s
}

#[cfg(test)]
mod tests {
    use super::super::edid::Edid;
    use super::*;

    fn env<'a>(vars: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Option<String> + 'a {
        move |k| vars.iter().find(|v| v.0 == k).map(|v| v.1.to_string())
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn detects_the_backend() {
        assert_eq!(
            backend(
                env(&[
                    ("HYPRLAND_INSTANCE_SIGNATURE", "x"),
                    ("WAYLAND_DISPLAY", "w")
                ]),
                true
            ),
            Some(Backend::Hyprland { lua: true })
        );
        assert_eq!(
            backend(env(&[("SWAYSOCK", "/s"), ("WAYLAND_DISPLAY", "w")]), false),
            Some(Backend::Sway)
        );
        assert_eq!(
            backend(
                env(&[("XDG_CURRENT_DESKTOP", "KDE"), ("WAYLAND_DISPLAY", "w")]),
                false
            ),
            Some(Backend::Kde)
        );
        assert_eq!(
            backend(
                env(&[
                    ("XDG_CURRENT_DESKTOP", "ubuntu:GNOME"),
                    ("WAYLAND_DISPLAY", "w")
                ]),
                false
            ),
            Some(Backend::Gnome)
        );
        assert_eq!(
            backend(
                env(&[("XDG_CURRENT_DESKTOP", "KDE"), ("DISPLAY", ":0")]),
                false
            ),
            Some(Backend::X11)
        );
        assert_eq!(backend(env(&[("WAYLAND_DISPLAY", "w")]), false), None);
        assert_eq!(backend(env(&[]), false), None);
        assert!(Backend::Kde.needs_consent() && !Backend::X11.needs_consent());
        assert!(!Backend::X11.vrr_session() && Backend::X11.can_vrr());
    }

    const HYPR: &str = r#"[{"id":1,"name":"DP-2","description":"iiyama Corporation PL3493WQ 1256061200008",
        "width":3440,"height":1440,"refreshRate":99.98200,"x":0,"y":0,"scale":1.00,"transform":0},
        {"id":0,"name":"eDP-1","description":"","width":1920,"height":1200,"refreshRate":60.003,
        "x":0,"y":1440,"scale":1.25,"transform":1}]"#;

    #[test]
    fn hyprland_requests() {
        let m = hypr_monitors(HYPR);
        assert_eq!(
            hypr_mode_request(&m[0], 120.0, true),
            "eval hl.monitor({ output = \"desc:iiyama Corporation PL3493WQ 1256061200008\", \
             mode = \"3440x1440@120.00\", position = \"0x0\", scale = 1 })"
        );
        assert_eq!(
            hypr_mode_request(&m[1], 99.982, false),
            "keyword monitor eDP-1, 1920x1200@99.98, 0x1440, 1.25, transform, 1"
        );
        assert_eq!(
            hypr_mode_line(&m[1], 60.003, true),
            "hl.monitor({ output = \"eDP-1\", mode = \"1920x1200@60.00\", position = \"0x1440\", \
             scale = 1.25, transform = 1 })"
        );
        assert_eq!(
            hypr_vrr_request(2, true),
            "eval hl.config({ misc = { vrr = 2 } })"
        );
        assert_eq!(hypr_vrr_request(0, false), "keyword misc:vrr 0");
        assert_eq!(hypr_vrr_line(1, false), "misc:vrr = 1");
        assert_eq!(hypr_ok("ok"), Ok(()));
        assert!(hypr_ok("error: [string]:1: syntax error").is_err());
        let mut q = m[0].clone();
        q.description = "Evil \"quote\" \\".into();
        assert!(hypr_rule(&q, 60.0, true).contains(r#"output = "desc:Evil \"quote\" \\""#));
    }

    #[test]
    fn dropin_and_include() {
        let b = Backend::Hyprland { lua: true };
        let inc = include_line("/home/u/.config/hypr/badline.lua", b);
        assert_eq!(
            inc,
            "pcall(dofile, \"/home/u/.config/hypr/badline.lua\") -- badline display settings"
        );
        let main = "require(\"hypr.monitors\")";
        let with = add_include(main, &inc);
        assert_eq!(with, format!("{main}\n{inc}\n"));
        assert_eq!(add_include(&with, &inc), with, "only once");
        assert_eq!(remove_include(&with), format!("{main}\n"));
        assert_eq!(remove_include("a\nb"), "a\nb");
        assert_eq!(
            include_line("/x/badline.conf", Backend::Hyprland { lua: false }),
            "source = /x/badline.conf # badline display settings"
        );
        assert_eq!(
            include_line("/x/badline", Backend::Sway),
            "include /x/badline # badline display settings"
        );

        let d = dropin_set("", "vrr", &hypr_vrr_line(2, true), b);
        assert!(d.starts_with("-- Written by badline"));
        assert!(d.ends_with("hl.config({ misc = { vrr = 2 } }) -- badline:vrr\n"));
        let d2 = dropin_set(&d, "mode:DP-2", "hl.monitor({})", b);
        let d3 = dropin_set(&d2, "vrr", &hypr_vrr_line(1, true), b);
        assert_eq!(d3.matches("badline:vrr").count(), 1);
        assert!(d3.contains("vrr = 1"));
        let rest = dropin_remove(&d3, "vrr").unwrap();
        assert!(!rest.contains("badline:vrr") && rest.contains("badline:mode:DP-2"));
        assert_eq!(
            dropin_remove(&rest, "mode:DP-2"),
            None,
            "empty → delete the file"
        );
    }

    #[test]
    fn sway_commands() {
        assert_eq!(
            sway_mode_cmd("DP-1", 2560, 1440, 100.0, false),
            "output \"DP-1\" mode 2560x1440@100.000Hz"
        );
        assert_eq!(
            sway_mode_cmd("eDP-1", 1920, 1200, 50.125, true),
            "output \"eDP-1\" mode --custom 1920x1200@50.125Hz"
        );
        assert_eq!(
            sway_vrr_cmd("DP-1", true),
            "output \"DP-1\" adaptive_sync on"
        );
        assert_eq!(sway_ok(r#"[{"success":true}]"#), Ok(()));
        assert_eq!(
            sway_ok(r#"[{"success":false,"error":"Invalid mode"}]"#),
            Err("Invalid mode".into())
        );
    }

    #[test]
    fn kde_parsing_and_args() {
        let json = r#"{"outputs":[{"name":"DP-1","enabled":true,"currentModeId":"2",
            "vrrPolicy":0,"modes":[
            {"id":"1","name":"2560x1440@60","refreshRate":59.951,"size":{"width":2560,"height":1440}},
            {"id":"2","name":"2560x1440@144","refreshRate":143.912,"size":{"width":2560,"height":1440}},
            {"id":"3","name":"2560x1440@100","refreshRate":99.946,"size":{"width":2560,"height":1440}}]},
            {"name":"HDMI-A-1","enabled":false,"modes":[]}]}"#;
        let o = kde_outputs(json);
        assert_eq!(o.len(), 1);
        let out = o[0].output();
        assert_eq!(out.refresh, Some(143.912));
        assert_eq!(out.vrr_setting, VrrSetting::Off);
        assert_eq!(out.rates_here(), vec![59.951, 99.946, 143.912]);
        assert_eq!(o[0].mode_id(99.95), Some("3".into()));
        assert_eq!(kde_mode_args("DP-1", "3"), vec!["output.DP-1.mode.3"]);
        assert_eq!(
            kde_vrr_args("DP-1", 2),
            vec!["output.DP-1.vrrpolicy.automatic"]
        );
        assert_eq!(kde_vrr_args("DP-1", 0), vec!["output.DP-1.vrrpolicy.never"]);
    }

    const GNOME: &str = "(uint32 7, [(('DP-1', 'DEL', 'DELL U2720Q', '1234'), \
        [('2560x1440@59.951', 2560, 1440, 59.951, 1.0, [1.0, 2.0], {'is-current': <true>, 'is-preferred': <true>}), \
         ('2560x1440@99.946', 2560, 1440, 99.946, 1.0, [1.0, 2.0], @a{sv} {}), \
         ('2560x1440@143.912+vrr', 2560, 1440, 143.912, 1.0, [1.0], {'refresh-rate-mode': <'variable'>})], \
        {'is-builtin': <false>, 'display-name': <'Dell 27\\''>})], \
        [(0, 0, 1.0, uint32 0, true, [('DP-1', 'DEL', 'DELL U2720Q', '1234')], @a{sv} {})], \
        {'layout-mode': <uint32 1>, 'supports-changing-layout-mode': <false>})";

    #[test]
    fn gnome_state_and_apply() {
        assert_eq!(
            gvariant("(1, ['a', \"b\"], {'k': <true>}, @as [], (2,))"),
            Some(GVar::Tuple(vec![
                GVar::Num(1.0),
                GVar::Array(vec![GVar::Str("a".into()), GVar::Str("b".into())]),
                GVar::Dict(vec![(
                    GVar::Str("k".into()),
                    GVar::Variant(Box::new(GVar::Bool(true)))
                )]),
                GVar::Array(vec![]),
                GVar::Tuple(vec![GVar::Num(2.0)]),
            ]))
        );
        let st = gnome_state(GNOME).unwrap();
        assert_eq!(st.serial, 7);
        let m = &st.monitors[0];
        assert_eq!(m.connector, "DP-1");
        assert_eq!(m.modes.len(), 3);
        assert!(m.modes[2].variable && m.modes[0].current);
        let out = m.output();
        assert_eq!(out.refresh, Some(59.951));
        assert_eq!(out.vrr_setting, VrrSetting::Off);
        assert_eq!(out.rates_here(), vec![59.951, 99.946]);
        assert_eq!(m.mode_id(100.0, false), Some("2560x1440@99.946".into()));
        assert_eq!(m.mode_id(143.9, true), Some("2560x1440@143.912+vrr".into()));
        assert_eq!(st.logical[0].connectors, vec!["DP-1"]);
        let a = gnome_apply_args(&st, "DP-1", "2560x1440@99.946", false);
        assert_eq!(
            &a[a.len() - 4..a.len() - 1],
            &[
                "7".to_string(),
                "1".to_string(),
                "[(0, 0, 1, uint32 0, true, [('DP-1', '2560x1440@99.946', @a{sv} {})])]"
                    .to_string()
            ]
        );
        assert_eq!(gnome_apply_args(&st, "DP-1", "x", true)[9], "2");
    }

    #[test]
    fn cvt_matches_the_cvt_tool() {
        // Timings from `cvt W H R` (xorg); the clock is exact here instead of rounded.
        let m = cvt(1920, 1080, 60.0).unwrap();
        assert_eq!(
            (m.h, m.v),
            ([1920, 2048, 2248, 2576], [1080, 1083, 1088, 1120])
        );
        let m = cvt(1920, 1200, 50.125).unwrap();
        assert_eq!(
            (m.h, m.v),
            ([1920, 2040, 2240, 2560], [1200, 1203, 1209, 1238])
        );
        assert!((m.hz() - 50.125).abs() < 0.001, "{}", m.hz());
        let m = cvt(3440, 1440, 100.249).unwrap();
        assert_eq!(
            (m.h, m.v),
            ([3440, 3728, 4104, 4768], [1440, 1443, 1453, 1528])
        );
        let m = cvt(1368, 768, 50.125).unwrap();
        assert_eq!((m.h, m.v), ([1368, 1424, 1560, 1752], [768, 771, 781, 793]));
        assert_eq!(cvt(1366, 768, 50.125), None, "CVT would widen it to 1368");
        let steps = xrandr_own_mode_args("eDP-1", &cvt(1920, 1200, 50.125).unwrap());
        assert_eq!(
            steps[0].join(" "),
            "--newmode badline_1920x1200_50.12 158.860 1920 2040 2240 2560 1200 1203 1209 1238 -hsync +vsync"
        );
        assert_eq!(
            steps[1].join(" "),
            "--addmode eDP-1 badline_1920x1200_50.12"
        );
        assert_eq!(
            steps[2].join(" "),
            "--output eDP-1 --mode badline_1920x1200_50.12"
        );
    }

    #[test]
    fn xrandr_parsing() {
        let q = "Screen 0: minimum 8 x 8, current 2560 x 1440, maximum 32767 x 32767\n\
                 DP-1 connected primary 2560x1440+0+0 (normal left inverted right x axis y axis) 597mm x 336mm\n   \
                 2560x1440     59.95 +  99.95*   143.91  \n   \
                 1920x1080     60.00    50.00  \n\
                 HDMI-1 disconnected (normal left inverted right x axis y axis)\n";
        let o = xrandr_outputs(q);
        assert_eq!(o.len(), 1);
        assert_eq!(o[0].current(), Some((2560, 1440, 99.95)));
        assert_eq!(o[0].modes.len(), 5);
        assert_eq!(
            xrandr_args("DP-1", 2560, 1440, 100.0),
            vec![
                "--output",
                "DP-1",
                "--mode",
                "2560x1440",
                "--rate",
                "100.00"
            ]
        );
        assert!(
            xorg_vrr_conf("amdgpu")
                .unwrap()
                .contains("Driver \"amdgpu\"")
        );
        assert!(xorg_vrr_conf("i915").unwrap().contains("modesetting"));
        assert_eq!(xorg_vrr_conf("nvidia"), None);
    }

    #[test]
    fn windows_vrr_string() {
        assert_eq!(windows_vrr_value(None, true), "VRROptimizeEnable=1;");
        assert_eq!(
            windows_vrr_value(Some("SwapEffectUpgradeEnable=1;VRROptimizeEnable=0;"), true),
            "SwapEffectUpgradeEnable=1;VRROptimizeEnable=1;"
        );
        assert_eq!(
            windows_vrr_value(Some("SwapEffectUpgradeEnable=1;"), false),
            "SwapEffectUpgradeEnable=1;VRROptimizeEnable=0;"
        );
    }

    fn display(refresh: f64, rates: &[f64], vrr: VrrSetting, range: bool) -> Display {
        Display {
            output: Output {
                name: "DP-2".into(),
                w: 3440,
                h: 1440,
                refresh: Some(refresh),
                modes: rates.iter().map(|&r| (3440, 1440, r)).collect(),
                vrr_setting: vrr,
                ..Output::default()
            },
            edid: range.then(|| Edid {
                range: Some((48.0, 120.0)),
                freesync: Some((48.0, 120.0)),
                ..Edid::default()
            }),
            os_vrr: None,
            own_modes: false,
        }
    }

    #[test]
    fn proposals_only_when_they_help() {
        let p = Prefs::default();
        let b = Backend::Hyprland { lua: true };
        let t = Target::PAL;
        // 99.98 Hz already locks: nothing to propose.
        let d = display(99.982, &[59.97, 99.982, 120.0], VrrSetting::Off, true);
        assert!(proposals(t, &d, false, None, &p, b).is_empty());
        // 120 Hz window, VRR off: VRR on (window → "on"), or 99.98 Hz for a lock.
        let d = display(120.0, &[59.97, 99.982, 120.0], VrrSetting::Off, true);
        assert_eq!(
            proposals(t, &d, false, None, &p, b),
            vec![Proposal::VrrOn, Proposal::Mode { refresh: 99.982 }]
        );
        // VRR fullscreen-only in a window: no VRR proposal (setting is not off).
        let d = display(120.0, &[59.97, 99.982, 120.0], VrrSetting::Fullscreen, true);
        assert_eq!(
            proposals(t, &d, false, None, &p, b),
            vec![Proposal::Mode { refresh: 99.982 }]
        );
        // … and in fullscreen VRR runs already.
        assert!(proposals(t, &d, true, None, &p, b).is_empty());
        // No VRR range, no lockable mode: nothing.
        let d = display(60.0, &[60.0, 75.0], VrrSetting::Off, false);
        assert!(proposals(t, &d, false, None, &p, b).is_empty());
        // The best of several lockable rates: most exact speed, then the higher one.
        let d = display(60.0, &[50.0, 60.0, 100.0], VrrSetting::Unknown, false);
        assert_eq!(
            proposals(t, &d, true, None, &p, b),
            vec![Proposal::Mode { refresh: 100.0 }]
        );
        // macOS has no VRR switch.
        let d = display(120.0, &[120.0], VrrSetting::Off, true);
        assert!(proposals(t, &d, false, None, &p, Backend::MacOs).is_empty());
    }
}
