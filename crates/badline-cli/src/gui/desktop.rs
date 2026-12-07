//! Desktop integration: the window icon everywhere, and on Linux an app menu entry
//! (`~/.local/share/applications/badline.desktop` + icon) so launchers find badline.
//! The release archives are plain binaries; badline adds the entry itself at
//! start (KC 2026-12-05: automatically, a note, removable on the Machine page) and
//! keeps its `Exec` pointing at the running binary. Package-manager installs and
//! development builds are left alone ([`crate::update::foreign_install`]).

use std::path::{Path, PathBuf};

/// Icon sources (`assets/icon`; the PNG is rendered from the SVG with
/// `rsvg-convert -w 256 -h 256 badline.svg -o badline-256.png`).
pub const ICON_SVG: &str = include_str!("../../assets/icon/badline.svg");
pub const ICON_PNG: &[u8] = include_bytes!("../../assets/icon/badline-256.png");

/// Marks entries badline wrote itself (a package's entry must win over them).
const GENERATED: &str = "X-badline-Generated";

/// Application id: the desktop file's name and the window's Wayland app id /
/// X11 class, so the compositor matches the window to the entry.
pub const APP_ID: &str = "badline";

/// The icon as RGBA for the window (title bars, task switchers on X11/Windows).
pub fn window_icon() -> Option<egui_winit::winit::window::Icon> {
    let mut dec = png::Decoder::new(std::io::Cursor::new(ICON_PNG));
    dec.set_transformations(png::Transformations::EXPAND | png::Transformations::ALPHA);
    let mut r = dec.read_info().ok()?;
    let mut buf = vec![0; r.output_buffer_size()?];
    let info = r.next_frame(&mut buf).ok()?;
    buf.truncate(info.buffer_size());
    if info.color_type != png::ColorType::Rgba || info.bit_depth != png::BitDepth::Eight {
        return None;
    }
    egui_winit::winit::window::Icon::from_rgba(buf, info.width, info.height).ok()
}

/// An `Exec` argument quoted per the Desktop Entry spec.
fn exec_arg(s: &str) -> String {
    let plain = !s.is_empty()
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || "/._-+,:@".contains(c));
    let s = s.replace('%', "%%");
    if plain {
        return s;
    }
    let mut out = String::from("\"");
    for c in s.chars() {
        if matches!(c, '"' | '`' | '$' | '\\') {
            out.push('\\');
        }
        out.push(c);
    }
    out.push('"');
    out
}

/// The desktop file for the binary at `exe`.
pub fn entry_text(exe: &Path) -> String {
    format!(
        "[Desktop Entry]\n\
         Type=Application\n\
         Name=badline\n\
         GenericName=C64 Emulator\n\
         Comment=Cycle-exact Commodore 64 emulator\n\
         Exec={} %f\n\
         Icon={APP_ID}\n\
         Terminal=false\n\
         Categories=Game;Emulator;\n\
         Keywords=C64;Commodore;emulator;6502;SID;\n\
         StartupWMClass={APP_ID}\n\
         {GENERATED}=true\n",
        exec_arg(&exe.to_string_lossy())
    )
}

/// Desktop file and icon files (XDG data home).
fn paths() -> Option<[PathBuf; 3]> {
    let base = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share")))?;
    let icons = base.join("icons/hicolor");
    Some([
        base.join(format!("applications/{APP_ID}.desktop")),
        icons.join(format!("scalable/apps/{APP_ID}.svg")),
        icons.join(format!("256x256/apps/{APP_ID}.png")),
    ])
}

#[derive(Debug, PartialEq)]
pub enum Outcome {
    Unchanged,
    Created,
    /// The entry pointed at another binary (moved or replaced install).
    Updated,
    /// Not for this install (package manager, development build, no Linux).
    Skipped,
}

/// Add or refresh the app menu entry for the running binary.
pub fn ensure() -> Result<Outcome, String> {
    if !cfg!(target_os = "linux") {
        return Ok(Outcome::Skipped);
    }
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let exe = exe.canonicalize().unwrap_or(exe);
    let [desktop, svg, png] = paths().ok_or("no home folder")?;
    match crate::update::foreign_install(&exe) {
        None => {}
        // A cargo build: leave an installed copy's entry alone.
        Some(crate::update::DEV_BUILD) => return Ok(Outcome::Skipped),
        // A package: its own entry (/usr/share/applications) must not be hidden
        // by one badline wrote for an unpacked archive earlier.
        Some(_) => {
            let ours = std::fs::read_to_string(&desktop).is_ok_and(|t| t.contains(GENERATED));
            if ours {
                remove()?;
            }
            return Ok(Outcome::Skipped);
        }
    }
    let text = entry_text(&exe);
    let old = std::fs::read_to_string(&desktop).ok();
    let icons_ok = std::fs::read_to_string(&svg).is_ok_and(|s| s == ICON_SVG) && png.is_file();
    if old.as_deref() == Some(text.as_str()) && icons_ok {
        return Ok(Outcome::Unchanged);
    }
    let write = |p: &Path, data: &[u8]| -> Result<(), String> {
        if let Some(d) = p.parent() {
            std::fs::create_dir_all(d).map_err(|e| format!("{}: {e}", d.display()))?;
        }
        std::fs::write(p, data).map_err(|e| format!("{}: {e}", p.display()))
    };
    write(&svg, ICON_SVG.as_bytes())?;
    write(&png, ICON_PNG)?;
    write(&desktop, text.as_bytes())?;
    Ok(if old.is_some() {
        Outcome::Updated
    } else {
        Outcome::Created
    })
}

/// Remove the entry and the icons (switched off on the Machine page).
pub fn remove() -> Result<(), String> {
    let Some(files) = paths() else {
        return Ok(());
    };
    for p in files {
        match std::fs::remove_file(&p) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(format!("{}: {e}", p.display())),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exec_line_is_quoted_per_spec() {
        let t = entry_text(Path::new("/home/user/.local/bin/badline"));
        assert!(
            t.contains("\nExec=/home/user/.local/bin/badline %f\n"),
            "{t}"
        );
        assert!(t.contains("\nIcon=badline\n"));
        let t = entry_text(Path::new("/home/k c/My $Apps/100%/bad\"line"));
        assert!(
            t.contains(r#"Exec="/home/k c/My \$Apps/100%%/bad\"line" %f"#),
            "{t}"
        );
    }

    #[test]
    fn icon_decodes() {
        let png = png::Decoder::new(std::io::Cursor::new(ICON_PNG))
            .read_info()
            .unwrap();
        assert_eq!((png.info().width, png.info().height), (256, 256));
        assert!(ICON_SVG.starts_with("<svg"));
    }
}
