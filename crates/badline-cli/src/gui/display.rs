//! Display detection (M13 S2a/S2b): which output the window is on, its modes and VRR
//! setting – Linux through compositor IPC + sysfs EDID, Windows through DXGI/GDI +
//! registry EDID, macOS through NSScreen + CoreGraphics – with winit as the portable
//! fallback; plus the display mode switch (strategy C) on Windows and macOS. Parsing
//! is in [`crate::timing::host`] / [`crate::timing::edid`].

#[cfg(target_os = "linux")]
use std::io::{Read, Write};
#[cfg(target_os = "linux")]
use std::time::Duration;

use egui_winit::winit;
use winit::monitor::MonitorHandle;

use crate::timing::edid;
#[cfg(target_os = "linux")]
use crate::timing::host;
#[cfg(target_os = "linux")]
use crate::timing::host::VrrSetting;
use crate::timing::host::{Display, Output};

/// IPC answers must come quickly – detection runs on the render thread.
#[cfg(target_os = "linux")]
const IPC_TIMEOUT: Duration = Duration::from_millis(300);

/// Everything known about `monitor` (the window's current monitor).
pub fn detect(monitor: Option<&MonitorHandle>) -> Display {
    let name = monitor.and_then(|m| m.name());
    let mut output = monitor
        .and_then(os_output)
        .or_else(|| name.as_deref().and_then(compositor_output))
        .unwrap_or_else(|| winit_output(monitor));
    if output.name.is_empty() {
        output.name = name.unwrap_or_default();
    }
    let edid = monitor
        .and_then(|m| read_edid(m, &output.name))
        .and_then(|d| edid::parse(&d));
    if output.description.is_empty()
        && let Some(n) = edid.as_ref().and_then(|e| e.name.clone())
    {
        output.description = n;
    }
    let os_vrr = monitor.and_then(os_vrr);
    Display {
        output,
        edid,
        os_vrr,
        // Set by the GUI from the desktop backend (`system::Backend::own_modes`).
        own_modes: false,
    }
}

/// Raw EDID of the monitor (for the test report), if the platform exposes it.
pub fn edid_bytes(monitor: Option<&MonitorHandle>) -> Option<Vec<u8>> {
    let m = monitor?;
    let name = m.name().unwrap_or_default();
    read_edid(m, &name)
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

/// The compositor's live view of an output: refresh (mHz) and whether VRR is
/// active. Cheap enough to poll every few seconds – winit keeps reporting the rate
/// the output had when it appeared, so a mode switch done by the compositor (or VRR
/// turning on a moment after fullscreen) only shows up here.
pub fn live_mode(monitor: Option<&MonitorHandle>) -> Option<(u32, Option<bool>)> {
    let name = monitor?.name()?;
    let o = compositor_output(&name)?;
    Some(((o.refresh? * 1000.0).round() as u32, o.vrr_active))
}

/// The compositor's view of the output called `name` (Hyprland, Sway).
#[cfg(target_os = "linux")]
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
        let json = sway_request(std::path::Path::new(&sock), 3, "")?;
        return host::sway_outputs(&json)
            .into_iter()
            .find(|o| o.name == name);
    }
    // KDE and GNOME (M13 S4): their own tools, only when the desktop is known.
    match crate::timing::system::backend(|k| std::env::var(k).ok(), false) {
        Some(crate::timing::system::Backend::Kde) => {
            let j = super::system::run_argv(&["kscreen-doctor".into(), "-j".into()]).ok()?;
            crate::timing::system::kde_outputs(&j)
                .into_iter()
                .find(|o| o.name == name)
                .map(|o| o.output())
        }
        Some(crate::timing::system::Backend::Gnome) => super::system::gnome_state()
            .ok()?
            .monitors
            .iter()
            .find(|m| m.connector == name)
            .map(|m| m.output()),
        _ => None,
    }
}

/// Hyprland socket request (`j/monitors`, `eval …`); `None` if not on Hyprland.
#[cfg(target_os = "linux")]
pub fn hypr_socket_request(request: &str) -> Option<String> {
    let runtime = std::env::var_os("XDG_RUNTIME_DIR")?;
    let sig = std::env::var_os("HYPRLAND_INSTANCE_SIGNATURE")?;
    let sock = std::path::Path::new(&runtime)
        .join("hypr")
        .join(sig)
        .join(".socket.sock");
    hypr_request(&sock, request)
}

/// Sway IPC message `kind` with `payload`; `None` if not on Sway.
#[cfg(target_os = "linux")]
pub fn sway_socket_request(kind: u32, payload: &str) -> Option<String> {
    let sock = std::env::var_os("SWAYSOCK")?;
    sway_request(std::path::Path::new(&sock), kind, payload)
}

#[cfg(not(target_os = "linux"))]
pub fn hypr_socket_request(_request: &str) -> Option<String> {
    None
}

#[cfg(not(target_os = "linux"))]
pub fn sway_socket_request(_kind: u32, _payload: &str) -> Option<String> {
    None
}

#[cfg(not(target_os = "linux"))]
fn compositor_output(_name: &str) -> Option<Output> {
    None
}

#[cfg(target_os = "linux")]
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
#[cfg(target_os = "linux")]
fn sway_request(sock: &std::path::Path, kind: u32, payload: &str) -> Option<String> {
    let mut s = std::os::unix::net::UnixStream::connect(sock).ok()?;
    s.set_read_timeout(Some(IPC_TIMEOUT)).ok()?;
    s.set_write_timeout(Some(IPC_TIMEOUT)).ok()?;
    let mut msg = b"i3-ipc".to_vec();
    msg.extend_from_slice(&(payload.len() as u32).to_ne_bytes());
    msg.extend_from_slice(&kind.to_ne_bytes());
    msg.extend_from_slice(payload.as_bytes());
    s.write_all(&msg).ok()?;
    let mut head = [0u8; 14];
    s.read_exact(&mut head).ok()?;
    let len = u32::from_ne_bytes(head[6..10].try_into().ok()?) as usize;
    let mut body = vec![0u8; len];
    s.read_exact(&mut body).ok()?;
    String::from_utf8(body).ok()
}

/// EDID of connector `name` from `/sys/class/drm/card*-<name>/edid` (Linux).
#[cfg(target_os = "linux")]
fn read_edid(_monitor: &MonitorHandle, name: &str) -> Option<Vec<u8>> {
    if name.is_empty() {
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

/// Can the frontend switch display modes here? Windows and macOS per process (S2b);
/// Linux through the desktop (S4) – on Wayland only with the user's consent for the
/// environment (`consent`), on X11 like Windows.
pub fn mode_switch_ok(sys: &super::system::SystemRef, consent: bool) -> bool {
    if cfg!(any(windows, target_os = "macos")) {
        return true;
    }
    let s = sys.lock().unwrap();
    s.can_mode() && (consent || !s.backend.is_some_and(|b| b.needs_consent()))
}

/// A switched display mode; dropping it restores the previous one.
pub struct ModeGuard {
    /// Monitor name the switch applies to.
    pub monitor: String,
    /// Rate switched to (Hz).
    pub refresh: f64,
    /// Rate before the switch (Hz), if known.
    pub from: Option<f64>,
    /// When the switch was made.
    pub at: std::time::Instant,
    #[allow(dead_code)]
    inner: os::Restore,
}

/// Switch `monitor` to `refresh` Hz at its current resolution for this session
/// (restored on drop; on Windows/macOS also by the OS when the process ends, on
/// Linux by the journal at the next start).
pub fn switch_mode(
    monitor: &MonitorHandle,
    refresh: f64,
    sys: &super::system::SystemRef,
) -> Result<ModeGuard, String> {
    let from = live_mode(Some(monitor))
        .map(|(mhz, _)| mhz as f64 / 1000.0)
        .or_else(|| monitor.refresh_rate_millihertz().map(|m| m as f64 / 1000.0));
    let inner = os::switch(monitor, refresh, sys)?;
    Ok(ModeGuard {
        monitor: monitor.name().unwrap_or_default(),
        refresh,
        from,
        at: std::time::Instant::now(),
        inner,
    })
}

impl ModeGuard {
    /// The user set another mode since: keep it, drop the undo (M20).
    pub fn forget(self) {
        self.inner.forget();
    }
}

/// Linux: through the desktop, journaled (`super::system`).
#[cfg(not(any(windows, target_os = "macos")))]
mod os {
    use super::MonitorHandle;
    use crate::gui::system::SystemRef;

    /// Undoes the journaled switch on drop.
    pub struct Restore(SystemRef, u64);

    impl Restore {
        /// Out of the journal: the drop then finds nothing to undo.
        pub fn forget(self) {
            if let Ok(mut s) = self.0.lock() {
                let _ = s.forget(self.1);
            }
        }
    }

    impl Drop for Restore {
        fn drop(&mut self) {
            if let Ok(mut s) = self.0.lock() {
                let _ = s.undo(self.1);
            }
        }
    }

    pub fn switch(
        monitor: &MonitorHandle,
        refresh: f64,
        sys: &SystemRef,
    ) -> Result<Restore, String> {
        let name = monitor.name().ok_or("monitor has no name")?;
        let id = sys
            .lock()
            .unwrap()
            .switch_mode(&name, refresh, false, None)?;
        Ok(Restore(sys.clone(), id))
    }
}

/// (device, w, h, Hz) of `monitor`'s current mode – Windows/macOS, for permanent
/// switches through the journal.
#[cfg(not(any(windows, target_os = "macos")))]
pub fn current_mode(_monitor: &MonitorHandle) -> Option<(String, u32, u32, f64)> {
    None
}

#[cfg(not(any(windows, target_os = "macos")))]
pub fn set_mode_permanent(_device: &str, _w: u32, _h: u32, _refresh: f64) -> Result<(), String> {
    Err("not supported here".into())
}

#[cfg(not(windows))]
pub fn windows_vrr_get() -> Option<String> {
    None
}

#[cfg(not(windows))]
pub fn windows_vrr_set(_value: Option<&str>) -> Result<(), String> {
    Err("not supported here".into())
}

#[cfg(not(any(windows, target_os = "macos")))]
fn os_output(_monitor: &MonitorHandle) -> Option<Output> {
    None
}

#[cfg(not(target_os = "macos"))]
fn os_vrr(_monitor: &MonitorHandle) -> Option<(f64, f64)> {
    None
}

#[cfg(not(any(windows, target_os = "linux")))]
fn read_edid(_monitor: &MonitorHandle, _name: &str) -> Option<Vec<u8>> {
    None
}

#[cfg(windows)]
use win as os;
#[cfg(windows)]
pub use win::{current_mode, set_mode_permanent, windows_vrr_get, windows_vrr_set};
#[cfg(windows)]
use win::{os_output, read_edid};

/// Windows: DXGI for exact (rational) refresh rates, GDI for the current mode and the
/// switch, the registry for EDID and the VRR setting.
#[cfg(windows)]
mod win {
    use egui_winit::winit::platform::windows::MonitorHandleExtWindows;
    use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R8G8B8A8_UNORM;
    use windows::Win32::Graphics::Dxgi::{
        CreateDXGIFactory1, DXGI_ENUM_MODES, IDXGIFactory1, IDXGIOutput,
    };
    use windows::Win32::Graphics::Gdi::{
        CDS_FULLSCREEN, CDS_TYPE, CDS_UPDATEREGISTRY, ChangeDisplaySettingsExW, DEVMODEW,
        DISP_CHANGE_SUCCESSFUL, DISPLAY_DEVICEW, DM_DISPLAYFREQUENCY, DM_PELSHEIGHT, DM_PELSWIDTH,
        ENUM_CURRENT_SETTINGS, ENUM_DISPLAY_SETTINGS_MODE, EnumDisplayDevicesW,
        EnumDisplaySettingsW,
    };
    use windows::Win32::System::Registry::{
        HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, REG_SZ, RRF_RT_REG_BINARY, RRF_RT_REG_SZ,
        RegDeleteKeyValueW, RegGetValueW, RegSetKeyValueW,
    };
    use windows::Win32::UI::WindowsAndMessaging::EDD_GET_DEVICE_INTERFACE_NAME;
    use windows::core::{HSTRING, PCWSTR};

    use super::{MonitorHandle, Output};
    use crate::timing::host;

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(Some(0)).collect()
    }

    fn from_wide(w: &[u16]) -> String {
        let n = w.iter().position(|&c| c == 0).unwrap_or(w.len());
        String::from_utf16_lossy(&w[..n])
    }

    fn devmode() -> DEVMODEW {
        DEVMODEW {
            dmSize: std::mem::size_of::<DEVMODEW>() as u16,
            ..Default::default()
        }
    }

    /// GDI modes of device `name` (`\\.\DISPLAY1`): (w, h, integer Hz, DEVMODEW).
    fn gdi_modes(name: &[u16]) -> Vec<(u32, u32, u32, DEVMODEW)> {
        let mut out = Vec::new();
        for i in 0.. {
            let mut dm = devmode();
            // SAFETY: `name` is NUL-terminated, `dm` is a sized DEVMODEW.
            let ok = unsafe {
                EnumDisplaySettingsW(
                    PCWSTR(name.as_ptr()),
                    ENUM_DISPLAY_SETTINGS_MODE(i),
                    &mut dm,
                )
            };
            if !ok.as_bool() {
                break;
            }
            if dm.dmBitsPerPel == 32 {
                out.push((dm.dmPelsWidth, dm.dmPelsHeight, dm.dmDisplayFrequency, dm));
            }
        }
        out
    }

    /// The DXGI output for GDI device `name`.
    fn dxgi_output(name: &str) -> Option<IDXGIOutput> {
        // SAFETY: plain COM calls; every out value is checked.
        unsafe {
            let factory: IDXGIFactory1 = CreateDXGIFactory1().ok()?;
            for a in 0.. {
                let Ok(adapter) = factory.EnumAdapters1(a) else {
                    break;
                };
                for o in 0.. {
                    let Ok(output) = adapter.EnumOutputs(o) else {
                        break;
                    };
                    if let Ok(desc) = output.GetDesc()
                        && from_wide(&desc.DeviceName) == name
                    {
                        return Some(output);
                    }
                }
            }
        }
        None
    }

    /// DXGI modes (w, h, exact Hz) of `output`.
    fn dxgi_modes(output: &IDXGIOutput) -> Vec<(u32, u32, f64)> {
        let fmt = DXGI_FORMAT_R8G8B8A8_UNORM;
        let mut n = 0u32;
        // SAFETY: first call asks for the count, second fills `n` entries.
        unsafe {
            if output
                .GetDisplayModeList(fmt, DXGI_ENUM_MODES(0), &mut n, None)
                .is_err()
                || n == 0
            {
                return Vec::new();
            }
            let mut modes = vec![Default::default(); n as usize];
            if output
                .GetDisplayModeList(fmt, DXGI_ENUM_MODES(0), &mut n, Some(modes.as_mut_ptr()))
                .is_err()
            {
                return Vec::new();
            }
            modes.truncate(n as usize);
            modes
                .iter()
                .filter(|m| m.RefreshRate.Denominator != 0)
                .map(|m| {
                    (
                        m.Width,
                        m.Height,
                        m.RefreshRate.Numerator as f64 / m.RefreshRate.Denominator as f64,
                    )
                })
                .collect()
        }
    }

    pub fn os_output(monitor: &MonitorHandle) -> Option<Output> {
        let name = monitor.native_id();
        let wname = wide(&name);
        let mut cur = devmode();
        // SAFETY: as in `gdi_modes`.
        let ok = unsafe {
            EnumDisplaySettingsW(PCWSTR(wname.as_ptr()), ENUM_CURRENT_SETTINGS, &mut cur)
        };
        if !ok.as_bool() {
            return None;
        }
        let (w, h) = (cur.dmPelsWidth, cur.dmPelsHeight);
        let mut modes = dxgi_output(&name)
            .map(|o| dxgi_modes(&o))
            .unwrap_or_default();
        if modes.is_empty() {
            modes = gdi_modes(&wname)
                .into_iter()
                .map(|m| (m.0, m.1, m.2 as f64))
                .collect();
        }
        let here: Vec<f64> = modes
            .iter()
            .filter(|m| (m.0, m.1) == (w, h))
            .map(|m| m.2)
            .collect();
        let hz = cur.dmDisplayFrequency;
        let refresh = host::exact_rate(&here, hz).or((hz > 1).then_some(hz as f64));
        Some(Output {
            name,
            description: monitor_device(&wname)
                .map(|d| from_wide(&d.DeviceString))
                .unwrap_or_default(),
            w,
            h,
            refresh,
            modes,
            vrr_active: None,
            vrr_setting: host::windows_vrr_setting(
                reg_string(
                    HKEY_CURRENT_USER,
                    "Software\\Microsoft\\DirectX\\UserGpuPreferences",
                    "DirectXUserGlobalSettings",
                )
                .as_deref(),
            ),
            source: "windows",
        })
    }

    /// The monitor behind adapter device `name` (first one attached to it).
    fn monitor_device(name: &[u16]) -> Option<DISPLAY_DEVICEW> {
        let mut dd = DISPLAY_DEVICEW {
            cb: std::mem::size_of::<DISPLAY_DEVICEW>() as u32,
            ..Default::default()
        };
        // SAFETY: `dd.cb` is set, `name` NUL-terminated.
        let ok = unsafe {
            EnumDisplayDevicesW(
                PCWSTR(name.as_ptr()),
                0,
                &mut dd,
                EDD_GET_DEVICE_INTERFACE_NAME,
            )
        };
        ok.as_bool().then_some(dd)
    }

    fn reg_string(root: HKEY, key: &str, value: &str) -> Option<String> {
        let (k, v) = (HSTRING::from(key), HSTRING::from(value));
        let mut len = 0u32;
        // SAFETY: size query, then a buffer of that size.
        unsafe {
            RegGetValueW(root, &k, &v, RRF_RT_REG_SZ, None, None, Some(&mut len))
                .ok()
                .ok()?;
            let mut buf = vec![0u16; (len as usize).div_ceil(2)];
            RegGetValueW(
                root,
                &k,
                &v,
                RRF_RT_REG_SZ,
                None,
                Some(buf.as_mut_ptr().cast()),
                Some(&mut len),
            )
            .ok()
            .ok()?;
            Some(from_wide(&buf))
        }
    }

    pub fn read_edid(monitor: &MonitorHandle, _name: &str) -> Option<Vec<u8>> {
        let dd = monitor_device(&wide(&monitor.native_id()))?;
        let key = HSTRING::from(host::windows_edid_key(&from_wide(&dd.DeviceID))?);
        let v = HSTRING::from("EDID");
        let mut len = 0u32;
        // SAFETY: size query, then a buffer of that size.
        unsafe {
            RegGetValueW(
                HKEY_LOCAL_MACHINE,
                &key,
                &v,
                RRF_RT_REG_BINARY,
                None,
                None,
                Some(&mut len),
            )
            .ok()
            .ok()?;
            let mut buf = vec![0u8; len as usize];
            RegGetValueW(
                HKEY_LOCAL_MACHINE,
                &key,
                &v,
                RRF_RT_REG_BINARY,
                None,
                Some(buf.as_mut_ptr().cast()),
                Some(&mut len),
            )
            .ok()
            .ok()?;
            buf.truncate(len as usize);
            Some(buf)
        }
    }

    /// Restores the registry mode of the device on drop.
    pub struct Restore(Vec<u16>);

    impl Restore {
        /// Keep the current mode (the user set it): no restore on drop.
        pub fn forget(self) {
            std::mem::forget(self);
        }
    }

    impl Drop for Restore {
        fn drop(&mut self) {
            // SAFETY: NULL mode = back to the registry settings.
            unsafe {
                ChangeDisplaySettingsExW(PCWSTR(self.0.as_ptr()), None, None, CDS_TYPE(0), None);
            }
        }
    }

    pub fn switch(
        monitor: &MonitorHandle,
        refresh: f64,
        _sys: &crate::gui::system::SystemRef,
    ) -> Result<Restore, String> {
        let name = wide(&monitor.native_id());
        let mut cur = devmode();
        // SAFETY: as in `gdi_modes`.
        if !unsafe { EnumDisplaySettingsW(PCWSTR(name.as_ptr()), ENUM_CURRENT_SETTINGS, &mut cur) }
            .as_bool()
        {
            return Err("current display mode unknown".into());
        }
        let gdi = gdi_modes(&name);
        let list: Vec<(u32, u32, f64)> = gdi.iter().map(|m| (m.0, m.1, m.2 as f64)).collect();
        let i = host::mode_for(&list, cur.dmPelsWidth, cur.dmPelsHeight, refresh.round())
            .ok_or_else(|| format!("no {refresh:.2} Hz mode"))?;
        let mut dm = gdi[i].3;
        dm.dmFields = DM_PELSWIDTH | DM_PELSHEIGHT | DM_DISPLAYFREQUENCY;
        // SAFETY: a mode from the device's own list; CDS_FULLSCREEN = not saved,
        // reverted by Windows when the process ends.
        let r = unsafe {
            ChangeDisplaySettingsExW(PCWSTR(name.as_ptr()), Some(&dm), None, CDS_FULLSCREEN, None)
        };
        if r != DISP_CHANGE_SUCCESSFUL {
            return Err(format!("mode switch refused ({})", r.0));
        }
        Ok(Restore(name))
    }

    /// (device, w, h, Hz) of the current mode.
    pub fn current_mode(monitor: &MonitorHandle) -> Option<(String, u32, u32, f64)> {
        let name = monitor.native_id();
        let mut cur = devmode();
        // SAFETY: as in `gdi_modes`.
        let ok = unsafe {
            EnumDisplaySettingsW(
                PCWSTR(wide(&name).as_ptr()),
                ENUM_CURRENT_SETTINGS,
                &mut cur,
            )
        };
        ok.as_bool().then(|| {
            (
                name,
                cur.dmPelsWidth,
                cur.dmPelsHeight,
                cur.dmDisplayFrequency as f64,
            )
        })
    }

    /// Switch `device` to w×h@refresh and store it in the registry (survives
    /// badline; undone through the journal).
    pub fn set_mode_permanent(device: &str, w: u32, h: u32, refresh: f64) -> Result<(), String> {
        let name = wide(device);
        let gdi = gdi_modes(&name);
        let list: Vec<(u32, u32, f64)> = gdi.iter().map(|m| (m.0, m.1, m.2 as f64)).collect();
        let i = host::mode_for(&list, w, h, refresh.round())
            .ok_or_else(|| format!("no {refresh:.2} Hz mode"))?;
        let mut dm = gdi[i].3;
        dm.dmFields = DM_PELSWIDTH | DM_PELSHEIGHT | DM_DISPLAYFREQUENCY;
        // SAFETY: a mode from the device's own list.
        let r = unsafe {
            ChangeDisplaySettingsExW(
                PCWSTR(name.as_ptr()),
                Some(&dm),
                None,
                CDS_UPDATEREGISTRY,
                None,
            )
        };
        if r != DISP_CHANGE_SUCCESSFUL {
            return Err(format!("mode switch refused ({})", r.0));
        }
        Ok(())
    }

    const GPU_PREFS: &str = "Software\\Microsoft\\DirectX\\UserGpuPreferences";
    const GPU_GLOBAL: &str = "DirectXUserGlobalSettings";

    pub fn windows_vrr_get() -> Option<String> {
        reg_string(HKEY_CURRENT_USER, GPU_PREFS, GPU_GLOBAL)
    }

    /// Write (or delete, `None`) the user's global DirectX settings string.
    pub fn windows_vrr_set(value: Option<&str>) -> Result<(), String> {
        let (k, v) = (HSTRING::from(GPU_PREFS), HSTRING::from(GPU_GLOBAL));
        // SAFETY: NUL-terminated UTF-16 data with its byte length.
        let r = unsafe {
            match value {
                Some(val) => {
                    let data = wide(val);
                    RegSetKeyValueW(
                        HKEY_CURRENT_USER,
                        &k,
                        &v,
                        REG_SZ.0,
                        Some(data.as_ptr().cast()),
                        (data.len() * 2) as u32,
                    )
                }
                None => RegDeleteKeyValueW(HKEY_CURRENT_USER, &k, &v),
            }
        };
        r.ok().map_err(|e| e.to_string())
    }
}

#[cfg(target_os = "macos")]
use mac as os;
#[cfg(target_os = "macos")]
pub use mac::{current_mode, set_mode_permanent};
#[cfg(target_os = "macos")]
use mac::{os_output, os_vrr};

/// macOS: NSScreen for the refresh range (VRR), CoreGraphics for modes and the
/// switch. No EDID (not reachable on Apple Silicon without private IOKit keys).
#[cfg(target_os = "macos")]
mod mac {
    use egui_winit::winit::platform::macos::MonitorHandleExtMacOS;
    use objc2_app_kit::NSScreen;
    use objc2_core_foundation::{CFArray, CFRetained};
    use objc2_core_graphics::{
        CGBeginDisplayConfiguration, CGCompleteDisplayConfiguration,
        CGConfigureDisplayWithDisplayMode, CGConfigureOption, CGDisplayConfigRef,
        CGDisplayCopyAllDisplayModes, CGDisplayCopyDisplayMode, CGDisplayMode, CGError,
    };

    use super::{MonitorHandle, Output};
    use crate::timing::host::{self, VrrSetting};

    fn screen(monitor: &MonitorHandle) -> Option<&NSScreen> {
        let p = monitor.ns_screen()?;
        // SAFETY: winit hands out a valid NSScreen pointer for the monitor's lifetime.
        Some(unsafe { &*(p as *const NSScreen) })
    }

    /// Modes in pixels: (w, h, Hz, mode). Built-in panels report 0 Hz – take `fallback`.
    fn modes(display: u32, fallback: f64) -> Vec<(u32, u32, f64, CFRetained<CGDisplayMode>)> {
        // SAFETY: no options dictionary.
        let Some(arr) = (unsafe { CGDisplayCopyAllDisplayModes(display, None) }) else {
            return Vec::new();
        };
        // SAFETY: the array holds CGDisplayModes.
        let arr: CFRetained<CFArray<CGDisplayMode>> = unsafe { CFRetained::cast_unchecked(arr) };
        (0..arr.len())
            .filter_map(|i| arr.get(i))
            .map(|m| {
                let hz = CGDisplayMode::refresh_rate(Some(&m));
                (
                    CGDisplayMode::pixel_width(Some(&m)) as u32,
                    CGDisplayMode::pixel_height(Some(&m)) as u32,
                    if hz > 0.0 { hz } else { fallback },
                    m,
                )
            })
            .collect()
    }

    fn intervals(monitor: &MonitorHandle) -> Option<(f64, f64)> {
        let s = screen(monitor)?;
        Some((s.minimumRefreshInterval(), s.maximumRefreshInterval()))
    }

    pub fn os_vrr(monitor: &MonitorHandle) -> Option<(f64, f64)> {
        let (min, max) = intervals(monitor)?;
        host::macos_vrr(min, max)
    }

    pub fn os_output(monitor: &MonitorHandle) -> Option<Output> {
        let id = monitor.native_id();
        let cur = CGDisplayCopyDisplayMode(id)?;
        let fallback = intervals(monitor)
            .filter(|i| i.0 > 0.0)
            .map_or(60.0, |i| 1.0 / i.0);
        let hz = CGDisplayMode::refresh_rate(Some(&cur));
        let refresh = if hz > 0.0 { hz } else { fallback };
        let vrr = os_vrr(monitor);
        Some(Output {
            name: monitor.name().unwrap_or_default(),
            description: screen(monitor)
                .map(|s| s.localizedName().to_string())
                .unwrap_or_default(),
            w: CGDisplayMode::pixel_width(Some(&cur)) as u32,
            h: CGDisplayMode::pixel_height(Some(&cur)) as u32,
            refresh: Some(refresh),
            modes: modes(id, fallback)
                .into_iter()
                .map(|m| (m.0, m.1, m.2))
                .collect(),
            vrr_active: Some(vrr.is_some()),
            // NSScreen reports the range of the *active* mode: a range = VRR on.
            vrr_setting: if vrr.is_some() {
                VrrSetting::On
            } else {
                VrrSetting::Off
            },
            source: "macos",
        })
    }

    fn configure(display: u32, mode: &CGDisplayMode) -> Result<(), String> {
        configure_with(display, mode, CGConfigureOption::ForAppOnly)
    }

    fn configure_with(
        display: u32,
        mode: &CGDisplayMode,
        option: CGConfigureOption,
    ) -> Result<(), String> {
        let mut cfg: CGDisplayConfigRef = std::ptr::null_mut();
        // SAFETY: standard begin/configure/complete sequence; ForAppOnly = reverted
        // when the process ends.
        unsafe {
            if CGBeginDisplayConfiguration(&mut cfg) != CGError::Success {
                return Err("display configuration refused".into());
            }
            CGConfigureDisplayWithDisplayMode(cfg, display, Some(mode), None);
            if CGCompleteDisplayConfiguration(cfg, option) != CGError::Success {
                return Err("mode switch refused".into());
            }
        }
        Ok(())
    }

    /// The mode before the switch; set again on drop.
    pub struct Restore(u32, CFRetained<CGDisplayMode>);

    impl Restore {
        /// Keep the current mode (the user set it): no restore on drop.
        pub fn forget(self) {
            std::mem::forget(self);
        }
    }

    impl Drop for Restore {
        fn drop(&mut self) {
            let _ = configure(self.0, &self.1);
        }
    }

    pub fn switch(
        monitor: &MonitorHandle,
        refresh: f64,
        _sys: &crate::gui::system::SystemRef,
    ) -> Result<Restore, String> {
        let id = monitor.native_id();
        let cur = CGDisplayCopyDisplayMode(id).ok_or("current display mode unknown")?;
        let (w, h) = (
            CGDisplayMode::pixel_width(Some(&cur)) as u32,
            CGDisplayMode::pixel_height(Some(&cur)) as u32,
        );
        let all = modes(id, 0.0);
        let list: Vec<(u32, u32, f64)> = all.iter().map(|m| (m.0, m.1, m.2)).collect();
        let i = host::mode_for(&list, w, h, refresh)
            .ok_or_else(|| format!("no {refresh:.2} Hz mode"))?;
        configure(id, &all[i].3)?;
        Ok(Restore(id, cur))
    }
    /// (display id, w, h, Hz) of the current mode.
    pub fn current_mode(monitor: &MonitorHandle) -> Option<(String, u32, u32, f64)> {
        let id = monitor.native_id();
        let cur = CGDisplayCopyDisplayMode(id)?;
        Some((
            id.to_string(),
            CGDisplayMode::pixel_width(Some(&cur)) as u32,
            CGDisplayMode::pixel_height(Some(&cur)) as u32,
            CGDisplayMode::refresh_rate(Some(&cur)),
        ))
    }

    /// Switch display `device` (id) permanently (undone through the journal).
    pub fn set_mode_permanent(device: &str, w: u32, h: u32, refresh: f64) -> Result<(), String> {
        let id: u32 = device.parse().map_err(|_| "bad display id")?;
        let all = modes(id, 0.0);
        let list: Vec<(u32, u32, f64)> = all.iter().map(|m| (m.0, m.1, m.2)).collect();
        let i = host::mode_for(&list, w, h, refresh)
            .ok_or_else(|| format!("no {refresh:.2} Hz mode"))?;
        configure_with(id, &all[i].3, CGConfigureOption::Permanently)
    }
}
