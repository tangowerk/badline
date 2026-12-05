//! System changes (M13 S4), the I/O side: display mode and VRR changes through the
//! desktop's own interface (Hyprland/Sway IPC, kscreen-doctor, Mutter over gdbus,
//! xrandr, the Windows registry/GDI, CoreGraphics), a journal that records how to
//! undo every change *before* it is made (restored on exit and on the next start
//! after a crash), drop-in config files for permanent changes, and elevation
//! (pkexec) for the one change that needs root (the Xorg VRR file).
//!
//! The commands and files themselves come from [`crate::timing::system`] (pure,
//! unit-tested). SPEC "Decisions (M13 S4 system changes)".

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};

use crate::timing::system::{self as rules, Backend};

/// How to undo (or redo) one change. Stored in the journal.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "do", rename_all = "kebab-case")]
pub enum Action {
    /// Hyprland socket request (`eval …` / `keyword …`).
    Hypr {
        request: String,
    },
    /// Sway IPC RUN_COMMAND.
    Sway {
        command: String,
    },
    /// Run a program (kscreen-doctor, xrandr).
    Run {
        argv: Vec<String>,
    },
    /// Mutter: put `connector` back on `mode_id`.
    Gnome {
        connector: String,
        mode_id: String,
        persistent: bool,
    },
    /// Remove badline's line `key` from its drop-in config (and the drop-in plus the
    /// include line from `main` once it is empty).
    Dropin {
        dropin: PathBuf,
        main: PathBuf,
        key: String,
    },
    /// Delete a file badline wrote as root.
    RemoveElevated {
        path: PathBuf,
    },
    /// Windows `DirectXUserGlobalSettings` back to `value` (None: delete it).
    WinVrr {
        value: Option<String>,
    },
    /// Windows/macOS display mode, written permanently.
    OsMode {
        device: String,
        w: u32,
        h: u32,
        refresh: f64,
    },
    Steps {
        steps: Vec<Action>,
    },
}

/// One change badline made and has not undone yet.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Entry {
    pub id: u64,
    /// "mode" or "vrr".
    pub what: String,
    /// Output (connector) it applies to.
    pub output: String,
    /// For the setup screen ("DP-2: 100 Hz").
    pub label: String,
    /// Kept until the user resets it in the display setup.
    pub permanent: bool,
    pub undo: Action,
    /// Copy of the main config file taken before the include line went in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backup: Option<PathBuf>,
}

impl Entry {
    fn new(
        what: &str,
        output: &str,
        label: String,
        permanent: bool,
        undo: Action,
        backup: Option<PathBuf>,
    ) -> Entry {
        Entry {
            id: 0,
            what: what.into(),
            output: output.into(),
            label,
            permanent,
            undo,
            backup,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Journal {
    pub next_id: u64,
    pub entries: Vec<Entry>,
}

/// Shared between the GUI and mode guards (which undo on drop).
pub type SystemRef = Arc<Mutex<System>>;

pub struct System {
    pub backend: Option<Backend>,
    path: PathBuf,
    dir: PathBuf,
    journal: Journal,
}

impl System {
    /// Load the journal from `dir` (the config directory).
    pub fn new(dir: &Path) -> System {
        let path = dir.join("system-changes.toml");
        let journal = std::fs::read_to_string(&path)
            .ok()
            .and_then(|s| toml::from_str(&s).ok())
            .unwrap_or_default();
        System {
            backend: detect(),
            path,
            dir: dir.to_path_buf(),
            journal,
        }
    }

    pub fn shared(self) -> SystemRef {
        Arc::new(Mutex::new(self))
    }

    fn save(&self) -> Result<(), String> {
        if self.journal.entries.is_empty() {
            let _ = std::fs::remove_file(&self.path);
            return Ok(());
        }
        let s = toml::to_string(&self.journal).map_err(|e| e.to_string())?;
        std::fs::create_dir_all(&self.dir).map_err(|e| e.to_string())?;
        let tmp = self.path.with_extension("toml.tmp");
        std::fs::write(&tmp, s).map_err(|e| e.to_string())?;
        std::fs::rename(&tmp, &self.path).map_err(|e| e.to_string())
    }

    /// Permanent changes (listed with a Reset button in the setup).
    pub fn permanent(&self) -> Vec<Entry> {
        self.journal
            .entries
            .iter()
            .filter(|e| e.permanent)
            .cloned()
            .collect()
    }

    /// Session changes still applied (VRR, modes chosen "until quit").
    pub fn session(&self) -> Vec<Entry> {
        self.journal
            .entries
            .iter()
            .filter(|e| !e.permanent)
            .cloned()
            .collect()
    }

    /// The display mode can be switched here.
    pub fn can_mode(&self) -> bool {
        self.backend.is_some()
    }

    /// Record `e` (journal first, then the change; `e.id` is assigned here).
    /// `apply` makes the change; if it fails the journal is put back.
    fn record(
        &mut self,
        mut e: Entry,
        apply: impl FnOnce() -> Result<(), String>,
    ) -> Result<u64, String> {
        let before = self.journal.clone();
        e.id = self.journal.next_id;
        self.journal.next_id += 1;
        // A newer change of the same kind replaces the older one: keep the oldest
        // undo (the state before badline touched it).
        if let Some(i) =
            self.journal.entries.iter().position(|o| {
                o.what == e.what && o.output == e.output && o.permanent == e.permanent
            })
        {
            let old = self.journal.entries.remove(i);
            e.undo = old.undo;
            e.backup = old.backup.or(e.backup);
        }
        let id = e.id;
        self.journal.entries.push(e);
        self.save()?;
        if let Err(err) = apply() {
            self.journal = before;
            let e2 = self.save().err();
            return Err(e2.map_or(err.clone(), |e2| format!("{err}; journal: {e2}")));
        }
        Ok(id)
    }

    /// Drop change `id` without undoing it (the user changed the setting since).
    pub fn forget(&mut self, id: u64) -> Result<(), String> {
        self.journal.entries.retain(|e| e.id != id);
        self.save()
    }

    /// Undo change `id` and drop it from the journal.
    pub fn undo(&mut self, id: u64) -> Result<(), String> {
        let Some(e) = self.journal.entries.iter().find(|e| e.id == id).cloned() else {
            return Ok(());
        };
        let r = run(&e.undo);
        // Even a failed undo leaves the journal: retrying forever helps nobody.
        self.forget(id)?;
        r
    }

    /// Undo every session change (exit, next start after a crash). Returns a note
    /// per change for the OSD.
    pub fn restore_session(&mut self) -> Vec<String> {
        let mut notes = Vec::new();
        for e in self.session().into_iter().rev() {
            notes.push(match self.undo(e.id) {
                Ok(()) => format!("restored {}", e.label),
                Err(err) => format!("could not restore {}: {err}", e.label),
            });
        }
        notes
    }

    /// Switch `output` to `refresh` Hz at its current resolution. Session changes
    /// are undone on exit; permanent ones also go into the desktop's config.
    /// `os`: Windows/macOS only – (device, w, h, current Hz) of the monitor (from
    /// [`super::display::current_mode`]); there only permanent switches go through
    /// here (session switches are per process, see [`super::display::switch_mode`]).
    pub fn switch_mode(
        &mut self,
        output: &str,
        refresh: f64,
        permanent: bool,
        os: Option<(String, u32, u32, f64)>,
    ) -> Result<u64, String> {
        let b = self.backend.ok_or("no supported desktop")?;
        let label = format!("{output}: {refresh:.2} Hz");
        let (apply, undo, dropin) = plan_mode(b, output, refresh, permanent, os)?;
        let (undo, backup) = match dropin {
            Some((key, line)) => {
                let (main, file, backup) = self.write_dropin(b, &key, &line)?;
                (
                    Action::Steps {
                        steps: vec![
                            Action::Dropin {
                                dropin: file,
                                main,
                                key,
                            },
                            undo,
                        ],
                    },
                    backup,
                )
            }
            None => (undo, None),
        };
        let e = Entry::new("mode", output, label, permanent, undo, backup);
        self.record(e, || run(&apply))
    }

    /// Turn VRR on for `output` (`fullscreen_only` where the desktop has that
    /// setting).
    pub fn vrr_on(
        &mut self,
        output: &str,
        fullscreen_only: bool,
        permanent: bool,
    ) -> Result<u64, String> {
        let b = self.backend.ok_or("no supported desktop")?;
        let label = format!(
            "{output}: VRR on{}",
            if fullscreen_only { " (fullscreen)" } else { "" }
        );
        if b == Backend::X11 {
            let driver = gpu_driver().ok_or("GPU driver unknown")?;
            let conf = rules::xorg_vrr_conf(&driver)
                .ok_or_else(|| format!("no Xorg VRR option for the {driver} driver"))?;
            let path = PathBuf::from(rules::XORG_VRR_PATH);
            let undo = Action::RemoveElevated { path: path.clone() };
            let e = Entry::new("vrr", output, label, true, undo, None);
            return self.record(e, || elevated_write(&path, &conf));
        }
        let (apply, undo, dropin) = vrr_actions(b, output, fullscreen_only, permanent)?;
        let (undo, backup) = match dropin {
            Some((key, line)) => {
                let (main, file, backup) = self.write_dropin(b, &key, &line)?;
                (
                    Action::Steps {
                        steps: vec![
                            Action::Dropin {
                                dropin: file,
                                main,
                                key,
                            },
                            undo,
                        ],
                    },
                    backup,
                )
            }
            None => (undo, None),
        };
        let e = Entry::new("vrr", output, label, permanent, undo, backup);
        self.record(e, || run(&apply))
    }

    /// Write `line` under `key` into badline's drop-in and include it from the main
    /// config (backup of the main config first). Returns (main, drop-in, backup).
    fn write_dropin(
        &self,
        b: Backend,
        key: &str,
        line: &str,
    ) -> Result<(PathBuf, PathBuf, Option<PathBuf>), String> {
        let (main, file) = dropin_paths(b).ok_or("no config file for permanent changes")?;
        let main_text =
            std::fs::read_to_string(&main).map_err(|e| format!("{}: {e}", main.display()))?;
        let mut backup = None;
        let inc = rules::include_line(&file.to_string_lossy(), b);
        let with = rules::add_include(&main_text, &inc);
        if with != main_text {
            let dir = self.dir.join("backups");
            std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
            let secs = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_secs());
            let name = main
                .file_name()
                .map_or("config".into(), |n| n.to_string_lossy().into_owned());
            let bk = dir.join(format!("{name}.{secs}"));
            std::fs::copy(&main, &bk).map_err(|e| e.to_string())?;
            backup = Some(bk);
        }
        let old = std::fs::read_to_string(&file).unwrap_or_default();
        std::fs::write(&file, rules::dropin_set(&old, key, line, b)).map_err(|e| e.to_string())?;
        if with != main_text {
            std::fs::write(&main, with).map_err(|e| e.to_string())?;
        }
        Ok((main, file, backup))
    }
}

fn detect() -> Option<Backend> {
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_default();
    let cfg = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".config"));
    let b = rules::backend(
        |k| std::env::var(k).ok(),
        cfg.join("hypr/hyprland.lua").exists(),
    )?;
    // The tools some backends need must be there.
    let tool = match b {
        Backend::Kde => Some("kscreen-doctor"),
        Backend::Gnome => Some("gdbus"),
        Backend::X11 => Some("xrandr"),
        _ => None,
    };
    if let Some(t) = tool
        && !in_path(t)
    {
        return None;
    }
    Some(b)
}

fn in_path(tool: &str) -> bool {
    std::env::var_os("PATH")
        .is_some_and(|p| std::env::split_paths(&p).any(|d| d.join(tool).is_file()))
}

/// Main config and badline's drop-in for permanent changes.
fn dropin_paths(b: Backend) -> Option<(PathBuf, PathBuf)> {
    let home = std::env::var_os("HOME").map(PathBuf::from)?;
    let cfg = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".config"));
    match b {
        Backend::Hyprland { lua: true } => {
            Some((cfg.join("hypr/hyprland.lua"), cfg.join("hypr/badline.lua")))
        }
        Backend::Hyprland { lua: false } => Some((
            cfg.join("hypr/hyprland.conf"),
            cfg.join("hypr/badline.conf"),
        )),
        Backend::Sway => Some((cfg.join("sway/config"), cfg.join("sway/badline"))),
        _ => None,
    }
}

type Planned = (Action, Action, Option<(String, String)>);

/// Mode change on `b`: (apply, undo, drop-in line for permanent changes).
fn plan_mode(
    b: Backend,
    output: &str,
    refresh: f64,
    permanent: bool,
    os: Option<(String, u32, u32, f64)>,
) -> Result<Planned, String> {
    match b {
        Backend::Hyprland { lua } => {
            let m = hypr_monitor(output)?;
            let apply = Action::Hypr {
                request: rules::hypr_mode_request(&m, refresh, lua),
            };
            let undo = Action::Hypr {
                request: rules::hypr_mode_request(&m, m.refresh, lua),
            };
            let line = permanent.then(|| {
                (
                    format!("mode:{output}"),
                    rules::hypr_mode_line(&m, refresh, lua),
                )
            });
            Ok((apply, undo, line))
        }
        Backend::Sway => {
            let o = sway_output(output)?;
            let old = o.refresh.ok_or("current mode unknown")?;
            let custom = |r: f64| !o.rates_here().iter().any(|l| (l - r).abs() < 0.01);
            let apply = Action::Sway {
                command: rules::sway_mode_cmd(output, o.w, o.h, refresh, custom(refresh)),
            };
            let undo = Action::Sway {
                command: rules::sway_mode_cmd(output, o.w, o.h, old, custom(old)),
            };
            let line = permanent.then(|| {
                (
                    format!("mode:{output}"),
                    rules::sway_mode_cmd(output, o.w, o.h, refresh, custom(refresh)),
                )
            });
            Ok((apply, undo, line))
        }
        Backend::Kde => {
            let o = kde_output(output)?;
            let id = o
                .mode_id(refresh)
                .ok_or_else(|| format!("no {refresh:.2} Hz mode"))?;
            let apply = Action::Run {
                argv: kscreen(rules::kde_mode_args(output, &id)),
            };
            let undo = Action::Run {
                argv: kscreen(rules::kde_mode_args(output, &o.current)),
            };
            Ok((apply, undo, None))
        }
        Backend::Gnome => {
            let st = gnome_state()?;
            let m = st
                .monitors
                .iter()
                .find(|m| m.connector == output)
                .ok_or("monitor not found")?;
            let cur = m.current().ok_or("current mode unknown")?;
            let id = m
                .mode_id(refresh, cur.variable)
                .ok_or_else(|| format!("no {refresh:.2} Hz mode"))?;
            let apply = Action::Gnome {
                connector: output.into(),
                mode_id: id,
                persistent: permanent,
            };
            let undo = Action::Gnome {
                connector: output.into(),
                mode_id: cur.id.clone(),
                persistent: permanent,
            };
            Ok((apply, undo, None))
        }
        Backend::X11 => {
            let o = xrandr_output(output)?;
            let (w, h, old) = o.current().ok_or("current mode unknown")?;
            let back = Action::Run {
                argv: xrandr(rules::xrandr_args(output, w, h, old)),
            };
            let listed = o
                .modes
                .iter()
                .any(|m| (m.0, m.1) == (w, h) && (m.2 - refresh).abs() < 0.01);
            if listed {
                let apply = Action::Run {
                    argv: xrandr(rules::xrandr_args(output, w, h, refresh)),
                };
                return Ok((apply, back, None));
            }
            // An unlisted rate (M20): add a CVT mode, remove it again on undo.
            if permanent {
                return Err("own modes are temporary on X11".into());
            }
            let m = rules::cvt(w, h, refresh).ok_or("no CVT timing for this width")?;
            let run = |steps: Vec<Vec<String>>| {
                steps
                    .into_iter()
                    .map(|a| Action::Run { argv: xrandr(a) })
                    .collect::<Vec<_>>()
            };
            let apply = Action::Steps {
                steps: run(rules::xrandr_own_mode_args(output, &m)),
            };
            let mut undo = vec![back];
            undo.extend(run(rules::xrandr_remove_mode_args(output, &m)));
            Ok((apply, Action::Steps { steps: undo }, None))
        }
        Backend::Windows | Backend::MacOs => {
            if !permanent {
                return Err("session switches are per process here".into());
            }
            let (device, w, h, old) = os.ok_or("current mode unknown")?;
            let apply = Action::OsMode {
                device: device.clone(),
                w,
                h,
                refresh,
            };
            let undo = Action::OsMode {
                device,
                w,
                h,
                refresh: old,
            };
            Ok((apply, undo, None))
        }
    }
}

/// VRR on (`b` not X11): (apply, undo, drop-in line for permanent changes).
fn vrr_actions(
    b: Backend,
    output: &str,
    fullscreen_only: bool,
    permanent: bool,
) -> Result<Planned, String> {
    match b {
        Backend::Hyprland { lua } => {
            let old = hypr("j/getoption misc:vrr")
                .ok()
                .and_then(|j| serde_json::from_str::<serde_json::Value>(&j).ok())
                .and_then(|v| v["int"].as_i64())
                .ok_or("misc:vrr unknown")?;
            let new = if fullscreen_only { 2 } else { 1 };
            let apply = Action::Hypr {
                request: rules::hypr_vrr_request(new, lua),
            };
            let undo = Action::Hypr {
                request: rules::hypr_vrr_request(old, lua),
            };
            let line = permanent.then(|| ("vrr".to_string(), rules::hypr_vrr_line(new, lua)));
            Ok((apply, undo, line))
        }
        Backend::Sway => {
            let o = sway_output(output)?;
            let was = o.vrr_setting == crate::timing::host::VrrSetting::On;
            let apply = Action::Sway {
                command: rules::sway_vrr_cmd(output, true),
            };
            let undo = Action::Sway {
                command: rules::sway_vrr_cmd(output, was),
            };
            let line =
                permanent.then(|| (format!("vrr:{output}"), rules::sway_vrr_cmd(output, true)));
            Ok((apply, undo, line))
        }
        Backend::Kde => {
            let o = kde_output(output)?;
            let new = if fullscreen_only { 2 } else { 1 };
            let apply = Action::Run {
                argv: kscreen(rules::kde_vrr_args(output, new)),
            };
            let undo = Action::Run {
                argv: kscreen(rules::kde_vrr_args(output, o.vrr_policy.unwrap_or(0))),
            };
            Ok((apply, undo, None))
        }
        Backend::Gnome => {
            let st = gnome_state()?;
            let m = st
                .monitors
                .iter()
                .find(|m| m.connector == output)
                .ok_or("monitor not found")?;
            let cur = m.current().ok_or("current mode unknown")?;
            let id = m
                .mode_id(cur.refresh, true)
                .ok_or("no VRR mode (Mutter's variable-refresh-rate feature off?)")?;
            Ok((
                Action::Gnome {
                    connector: output.into(),
                    mode_id: id,
                    persistent: permanent,
                },
                Action::Gnome {
                    connector: output.into(),
                    mode_id: cur.id.clone(),
                    persistent: permanent,
                },
                None,
            ))
        }
        Backend::Windows => {
            let old = super::display::windows_vrr_get();
            Ok((
                Action::WinVrr {
                    value: Some(rules::windows_vrr_value(old.as_deref(), true)),
                },
                Action::WinVrr { value: old },
                None,
            ))
        }
        Backend::X11 | Backend::MacOs => Err("VRR can't be switched here".into()),
    }
}

/// Carry out `a`.
pub fn run(a: &Action) -> Result<(), String> {
    match a {
        Action::Hypr { request } => rules::hypr_ok(&hypr(request)?),
        Action::Sway { command } => rules::sway_ok(&sway(0, command)?),
        Action::Run { argv } => run_argv(argv).map(|_| ()),
        Action::Gnome {
            connector,
            mode_id,
            persistent,
        } => {
            let st = gnome_state()?;
            run_argv(&gdbus(rules::gnome_apply_args(
                &st,
                connector,
                mode_id,
                *persistent,
            )))
            .map(|_| ())
        }
        Action::Dropin { dropin, main, key } => {
            let old = std::fs::read_to_string(dropin).unwrap_or_default();
            match rules::dropin_remove(&old, key) {
                Some(rest) => std::fs::write(dropin, rest).map_err(|e| e.to_string()),
                None => {
                    let _ = std::fs::remove_file(dropin);
                    let m = std::fs::read_to_string(main).map_err(|e| e.to_string())?;
                    std::fs::write(main, rules::remove_include(&m)).map_err(|e| e.to_string())
                }
            }
        }
        Action::RemoveElevated { path } => elevated_remove(path),
        Action::WinVrr { value } => super::display::windows_vrr_set(value.as_deref()),
        Action::OsMode {
            device,
            w,
            h,
            refresh,
        } => super::display::set_mode_permanent(device, *w, *h, *refresh),
        Action::Steps { steps } => {
            // Do every step; report the first failure.
            let mut first = Ok(());
            for s in steps {
                let r = run(s);
                if first.is_ok() {
                    first = r;
                }
            }
            first
        }
    }
}

fn hypr(request: &str) -> Result<String, String> {
    super::display::hypr_socket_request(request)
        .ok_or_else(|| "Hyprland socket not reachable".into())
}

fn hypr_monitor(output: &str) -> Result<rules::HyprMonitor, String> {
    rules::hypr_monitors(&hypr("j/monitors")?)
        .into_iter()
        .find(|m| m.name == output)
        .ok_or_else(|| format!("monitor {output} not found"))
}

fn sway(kind: u32, payload: &str) -> Result<String, String> {
    super::display::sway_socket_request(kind, payload)
        .ok_or_else(|| "Sway socket not reachable".into())
}

fn sway_output(output: &str) -> Result<crate::timing::host::Output, String> {
    crate::timing::host::sway_outputs(&sway(3, "")?)
        .into_iter()
        .find(|o| o.name == output)
        .ok_or_else(|| format!("output {output} not found"))
}

fn kscreen(args: Vec<String>) -> Vec<String> {
    std::iter::once("kscreen-doctor".to_string())
        .chain(args)
        .collect()
}

fn xrandr(args: Vec<String>) -> Vec<String> {
    std::iter::once("xrandr".to_string()).chain(args).collect()
}

fn gdbus(args: Vec<String>) -> Vec<String> {
    std::iter::once("gdbus".to_string()).chain(args).collect()
}

fn kde_output(output: &str) -> Result<rules::KdeOutput, String> {
    rules::kde_outputs(&run_argv(&kscreen(vec!["-j".into()]))?)
        .into_iter()
        .find(|o| o.name == output)
        .ok_or_else(|| format!("output {output} not found"))
}

pub fn gnome_state() -> Result<rules::GnomeState, String> {
    rules::gnome_state(&run_argv(&gdbus(rules::gnome_state_args()))?)
        .ok_or_else(|| "unexpected Mutter answer".into())
}

fn xrandr_output(output: &str) -> Result<rules::XrandrOutput, String> {
    rules::xrandr_outputs(&run_argv(&xrandr(vec!["--query".into()]))?)
        .into_iter()
        .find(|o| o.name == output)
        .ok_or_else(|| format!("output {output} not found"))
}

/// Run `argv`, return stdout; a non-zero exit is an error with stderr.
pub fn run_argv(argv: &[String]) -> Result<String, String> {
    let (cmd, args) = argv.split_first().ok_or("empty command")?;
    let out = std::process::Command::new(cmd)
        .args(args)
        .stdin(std::process::Stdio::null())
        .output()
        .map_err(|e| format!("{cmd}: {e}"))?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    } else {
        let err = String::from_utf8_lossy(&out.stderr);
        Err(format!("{cmd}: {}", err.trim()))
    }
}

/// Kernel driver of the first GPU (`amdgpu`, `i915`, …).
fn gpu_driver() -> Option<String> {
    let mut cards: Vec<PathBuf> = std::fs::read_dir("/sys/class/drm")
        .ok()?
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with("card") && !n.contains('-'))
        })
        .collect();
    cards.sort();
    cards.iter().find_map(|c| {
        std::fs::read_link(c.join("device/driver"))
            .ok()?
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
    })
}

/// Write `content` to `path` as root (pkexec shows the system's password prompt).
pub fn elevated_write(path: &Path, content: &str) -> Result<(), String> {
    use std::io::Write;
    if !cfg!(target_os = "linux") {
        return Err("elevation is only needed on Linux".into());
    }
    let mut child = std::process::Command::new("pkexec")
        .arg("/usr/bin/tee")
        .arg(path)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .map_err(|e| format!("pkexec: {e}"))?;
    child
        .stdin
        .take()
        .ok_or("pkexec: no stdin")?
        .write_all(content.as_bytes())
        .map_err(|e| e.to_string())?;
    let out = child.wait_with_output().map_err(|e| e.to_string())?;
    elevated_status(out)
}

/// Delete `path` as root.
pub fn elevated_remove(path: &Path) -> Result<(), String> {
    if !cfg!(target_os = "linux") {
        return Err("elevation is only needed on Linux".into());
    }
    let out = std::process::Command::new("pkexec")
        .arg("/usr/bin/rm")
        .arg("-f")
        .arg("--")
        .arg(path)
        .stdin(std::process::Stdio::null())
        .output()
        .map_err(|e| format!("pkexec: {e}"))?;
    elevated_status(out)
}

fn elevated_status(out: std::process::Output) -> Result<(), String> {
    match out.status.code() {
        Some(0) => Ok(()),
        // pkexec: 126 = dialog dismissed / not authorized, 127 = no agent.
        Some(126) => Err("not authorized".into()),
        Some(127) => Err("no authentication agent".into()),
        _ => Err(String::from_utf8_lossy(&out.stderr).trim().to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("badline-sys-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn sys(dir: &Path) -> System {
        let mut s = System::new(dir);
        s.backend = None;
        s
    }

    #[test]
    fn journal_records_before_applying_and_survives_a_crash() {
        let dir = tmp("journal");
        let flag = dir.join("flag");
        let undo = Action::Run {
            argv: vec!["rm".into(), "-f".into(), flag.to_string_lossy().into()],
        };
        let mut s = sys(&dir);
        let path = s.path.clone();
        let id = s
            .record(
                Entry::new("vrr", "DP-2", "DP-2: VRR on".into(), false, undo, None),
                || {
                    // The journal is on disk before the change happens.
                    assert!(path.exists());
                    std::fs::write(&flag, "x").map_err(|e| e.to_string())
                },
            )
            .unwrap();
        // "Crash": a new instance finds the entry and restores it.
        drop(s);
        let mut s = sys(&dir);
        assert_eq!(s.session().len(), 1);
        assert_eq!(s.session()[0].id, id);
        let notes = s.restore_session();
        assert_eq!(notes, vec!["restored DP-2: VRR on"]);
        assert!(!flag.exists());
        assert!(!s.path.exists(), "empty journal → no file");
    }

    #[test]
    fn failed_change_leaves_no_entry_and_older_undo_wins() {
        let dir = tmp("fail");
        let mut s = sys(&dir);
        let a = |n: &str| Action::Hypr { request: n.into() };
        let e = |label: &str, perm: bool, undo: &str| {
            Entry::new("mode", "DP-2", label.into(), perm, a(undo), None)
        };
        assert!(
            s.record(e("x", false, "u1"), || Err("refused".into()))
                .is_err()
        );
        assert!(s.session().is_empty());
        s.record(e("100 Hz", false, "back to 99.98"), || Ok(()))
            .unwrap();
        s.record(e("120 Hz", false, "back to 100"), || Ok(()))
            .unwrap();
        let es = s.session();
        assert_eq!(es.len(), 1);
        assert_eq!(es[0].label, "120 Hz");
        assert_eq!(es[0].undo, a("back to 99.98"), "the state before badline");
        // A failing switch on top keeps the entry with the original undo.
        assert!(
            s.record(e("144 Hz", false, "x"), || Err("no".into()))
                .is_err()
        );
        assert_eq!(s.session()[0].undo, a("back to 99.98"));
        // Permanent entries are separate and stay over a session restore.
        s.record(e("perm", true, "p"), || Ok(())).unwrap();
        assert_eq!(s.permanent().len(), 1);
        let toml = std::fs::read_to_string(&s.path).unwrap();
        assert!(toml.contains("do = \"hypr\""), "{toml}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn dropin_undo_removes_line_file_and_include() {
        let dir = tmp("dropin");
        let main = dir.join("hyprland.lua");
        let file = dir.join("badline.lua");
        let b = Backend::Hyprland { lua: true };
        let inc = rules::include_line(&file.to_string_lossy(), b);
        std::fs::write(&main, rules::add_include("require(\"x\")\n", &inc)).unwrap();
        let d = rules::dropin_set("", "vrr", "hl.config({ misc = { vrr = 2 } })", b);
        std::fs::write(
            &file,
            rules::dropin_set(&d, "mode:DP-2", "hl.monitor({})", b),
        )
        .unwrap();
        let undo = |key: &str| Action::Dropin {
            dropin: file.clone(),
            main: main.clone(),
            key: key.into(),
        };
        run(&undo("vrr")).unwrap();
        assert!(file.exists());
        assert!(
            std::fs::read_to_string(&main)
                .unwrap()
                .contains("badline display")
        );
        run(&undo("mode:DP-2")).unwrap();
        assert!(!file.exists());
        assert_eq!(std::fs::read_to_string(&main).unwrap(), "require(\"x\")\n");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
