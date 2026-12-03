//! Display detection (M13 S2a): which output the window is on, its modes and VRR
//! setting (compositor IPC), EDID hints (Linux sysfs), with winit as the portable
//! fallback. Parsing is in [`crate::timing::host`] / [`crate::timing::edid`].

use std::io::{Read, Write};
use std::time::Duration;

use egui_winit::winit;
use winit::monitor::MonitorHandle;

use crate::timing::edid;
use crate::timing::host::{self, Display, Output, VrrSetting};

/// IPC answers must come quickly – detection runs on the render thread.
const IPC_TIMEOUT: Duration = Duration::from_millis(300);

/// Everything known about `monitor` (the window's current monitor).
pub fn detect(monitor: Option<&MonitorHandle>) -> Display {
    let name = monitor.and_then(|m| m.name());
    let mut output = name
        .as_deref()
        .and_then(compositor_output)
        .unwrap_or_else(|| winit_output(monitor));
    if output.name.is_empty() {
        output.name = name.unwrap_or_default();
    }
    let edid = read_edid(&output.name).and_then(|d| edid::parse(&d));
    if output.description.is_empty()
        && let Some(n) = edid.as_ref().and_then(|e| e.name.clone())
    {
        output.description = n;
    }
    Display { output, edid }
}

/// Portable data: name, size, refresh and the video modes winit lists (complete on
/// X11/Windows/macOS; Wayland usually only reports the current mode).
fn winit_output(monitor: Option<&MonitorHandle>) -> Output {
    let Some(m) = monitor else {
        return Output {
            source: "none",
            ..Output::default()
        };
    };
    let size = m.size();
    Output {
        name: m.name().unwrap_or_default(),
        w: size.width,
        h: size.height,
        refresh: m.refresh_rate_millihertz().map(|r| r as f64 / 1000.0),
        modes: m
            .video_modes()
            .map(|v| {
                let s = v.size();
                (
                    s.width,
                    s.height,
                    v.refresh_rate_millihertz() as f64 / 1000.0,
                )
            })
            .collect(),
        source: "winit",
        ..Output::default()
    }
}

/// The compositor's view of the output called `name` (Hyprland, Sway).
#[cfg(unix)]
fn compositor_output(name: &str) -> Option<Output> {
    let runtime = std::env::var_os("XDG_RUNTIME_DIR")?;
    if let Some(sig) = std::env::var_os("HYPRLAND_INSTANCE_SIGNATURE") {
        let sock = std::path::Path::new(&runtime)
            .join("hypr")
            .join(sig)
            .join(".socket.sock");
        let mons = hypr_request(&sock, "j/monitors")?;
        let mut o = host::hyprland_monitors(&mons)
            .into_iter()
            .find(|o| o.name == name)?;
        o.vrr_setting = hypr_request(&sock, "j/getoption misc:vrr")
            .map_or(VrrSetting::Unknown, |j| host::hyprland_vrr_option(&j));
        return Some(o);
    }
    if let Some(sock) = std::env::var_os("SWAYSOCK") {
        let json = sway_request(std::path::Path::new(&sock), 3)?;
        return host::sway_outputs(&json)
            .into_iter()
            .find(|o| o.name == name);
    }
    None
}

#[cfg(not(unix))]
fn compositor_output(_name: &str) -> Option<Output> {
    None
}

#[cfg(unix)]
fn hypr_request(sock: &std::path::Path, cmd: &str) -> Option<String> {
    let mut s = std::os::unix::net::UnixStream::connect(sock).ok()?;
    s.set_read_timeout(Some(IPC_TIMEOUT)).ok()?;
    s.set_write_timeout(Some(IPC_TIMEOUT)).ok()?;
    s.write_all(cmd.as_bytes()).ok()?;
    let mut out = String::new();
    s.read_to_string(&mut out).ok()?;
    Some(out)
}

/// i3/Sway IPC: magic, length, type, payload; answer in the same framing.
#[cfg(unix)]
fn sway_request(sock: &std::path::Path, kind: u32) -> Option<String> {
    let mut s = std::os::unix::net::UnixStream::connect(sock).ok()?;
    s.set_read_timeout(Some(IPC_TIMEOUT)).ok()?;
    s.set_write_timeout(Some(IPC_TIMEOUT)).ok()?;
    let mut msg = b"i3-ipc".to_vec();
    msg.extend_from_slice(&0u32.to_ne_bytes());
    msg.extend_from_slice(&kind.to_ne_bytes());
    s.write_all(&msg).ok()?;
    let mut head = [0u8; 14];
    s.read_exact(&mut head).ok()?;
    let len = u32::from_ne_bytes(head[6..10].try_into().ok()?) as usize;
    let mut body = vec![0u8; len];
    s.read_exact(&mut body).ok()?;
    String::from_utf8(body).ok()
}

/// EDID of connector `name` from `/sys/class/drm/card*-<name>/edid` (Linux).
fn read_edid(name: &str) -> Option<Vec<u8>> {
    if name.is_empty() || !cfg!(target_os = "linux") {
        return None;
    }
    let dir = std::fs::read_dir("/sys/class/drm").ok()?;
    let suffix = format!("-{name}");
    let mut entries: Vec<_> = dir.flatten().map(|e| e.path()).collect();
    entries.sort();
    entries
        .into_iter()
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with("card") && n.ends_with(&suffix))
        })
        .find_map(|p| std::fs::read(p.join("edid")).ok().filter(|d| !d.is_empty()))
}

/// Can the frontend switch display modes itself here? Not yet anywhere: Windows and
/// macOS come with M13 S2b, Wayland needs the compositor (a system change, S4).
pub fn mode_switch_ok() -> bool {
    false
}
