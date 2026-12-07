//! Shared helpers: number parsing, loading, formatting.

use badline_core::cpu::Cpu;
use badline_core::cpu::disasm;
use badline_core::machine::Machine;
use std::path::PathBuf;

/// Parse `$C000`, `0xC000`, `%1010` or decimal.
pub fn parse_num(s: &str) -> Result<u32, String> {
    let s = s.trim();
    let r = if let Some(h) = s
        .strip_prefix('$')
        .or_else(|| s.strip_prefix("0x"))
        .or_else(|| s.strip_prefix("0X"))
    {
        u32::from_str_radix(h, 16)
    } else if let Some(b) = s.strip_prefix('%') {
        u32::from_str_radix(b, 2)
    } else {
        s.parse()
    };
    r.map_err(|_| format!("invalid number: {s}"))
}

pub fn parse_addr(s: &str) -> Result<u16, String> {
    let v = parse_num(s)?;
    u16::try_from(v).map_err(|_| format!("address out of range: {s}"))
}

/// Load a file into the machine. `.prg` files use their 2-byte load address unless
/// `addr` is given. Returns (load address, length).
pub fn load_file(
    m: &mut dyn Machine,
    path: &str,
    addr: Option<u16>,
) -> Result<(u16, usize), String> {
    let data = std::fs::read(path).map_err(|e| format!("{path}: {e}"))?;
    let is_prg = path.to_ascii_lowercase().ends_with(".prg");
    let (load, body) = match (addr, is_prg) {
        (Some(a), true) if data.len() >= 2 => (a, &data[2..]),
        (Some(a), _) => (a, &data[..]),
        (None, true) if data.len() >= 2 => (u16::from_le_bytes([data[0], data[1]]), &data[2..]),
        (None, _) => (0, &data[..]),
    };
    m.load(load, body);
    Ok((load, body.len()))
}

pub fn flags_str(p: u8) -> String {
    "NV-BDIZC"
        .chars()
        .enumerate()
        .map(|(i, c)| if p & (0x80 >> i) != 0 { c } else { '.' })
        .collect()
}

pub fn regs_line(cpu: &Cpu) -> String {
    format!(
        "PC={:04X} A={:02X} X={:02X} Y={:02X} SP={:02X} P={:02X} {} CYC={}",
        cpu.pc,
        cpu.a,
        cpu.x,
        cpu.y,
        cpu.s,
        cpu.p,
        flags_str(cpu.p),
        cpu.cycles
    )
}

pub fn disasm_at(m: &dyn Machine, pc: u16) -> (String, u16) {
    disasm::disassemble(pc, |a| m.peek(a))
}

/// VICE-monitor-style hex dump; `read` supplies the bytes (CPU view or raw RAM).
pub fn hex_dump(read: impl Fn(u16) -> u8, addr: u16, len: usize) -> String {
    let mut out = String::new();
    for row in (0..len).step_by(16) {
        let a = addr.wrapping_add(row as u16);
        out.push_str(&format!(">C:{a:04x} "));
        let n = (len - row).min(16);
        for i in 0..n {
            out.push_str(&format!(" {:02x}", read(a.wrapping_add(i as u16))));
        }
        out.push('\n');
    }
    out
}

pub fn parse_hex_bytes(s: &str) -> Result<Vec<u8>, String> {
    let clean: String = s
        .chars()
        .filter(|c| !c.is_whitespace() && *c != ',')
        .collect();
    if !clean.len().is_multiple_of(2) {
        return Err("hex string has odd length".into());
    }
    (0..clean.len())
        .step_by(2)
        .map(|i| {
            u8::from_str_radix(&clean[i..i + 2], 16)
                .map_err(|_| format!("invalid hex: {}", &clean[i..i + 2]))
        })
        .collect()
}

/// Save the disk in drive `device` with all writes to `path`; the extension picks
/// the format (.d64 only if every sector decodes cleanly, else .g64; .scp/.p64 = exact flux;
/// .nib/.nbz = raw track reads).
pub fn save_disk(
    m: &mut badline_core::c64::C64,
    device: u8,
    path: &std::path::Path,
) -> Result<String, String> {
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("");
    let disk = m
        .disk_mut(device)
        .ok_or(format!("no disk in drive {device}"))?;
    let image = disk.to_image(ext)?;
    let dirty = disk.dirty;
    std::fs::write(path, image).map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(format!(
        "disk in drive {device} saved to {}{}\n",
        path.display(),
        if dirty { "" } else { " (unmodified)" }
    ))
}

/// Save the plugged cartridge's flash contents as a CRT image (EasyFlash, Retro
/// Replay); marks the flash as saved.
pub fn save_cart(m: &mut badline_core::c64::C64, path: &std::path::Path) -> Result<String, String> {
    let c = m.bus.cart.as_deref_mut().ok_or("no cartridge plugged in")?;
    let crt = c
        .to_crt()
        .ok_or_else(|| format!("{} cartridges have no flash to save", c.kind.name()))?;
    let dirty = c.dirty();
    std::fs::write(path, crt.to_bytes()).map_err(|e| format!("{}: {e}", path.display()))?;
    c.mark_saved();
    Ok(format!(
        "cartridge saved to {}{}\n",
        path.display(),
        if dirty { "" } else { " (unmodified)" }
    ))
}

/// Storage for a virtual drive: a directory becomes a host directory, a file a disk
/// image (D64, or G64/SCP decoded to sectors).
pub fn vdrive_storage(
    path: &std::path::Path,
    write_protect: bool,
) -> Result<badline_core::vdrive::Storage, String> {
    use badline_core::vdrive::{Storage, host::HostDir};
    if path.is_dir() {
        let mut files = Vec::new();
        for e in std::fs::read_dir(path).map_err(|e| format!("{}: {e}", path.display()))? {
            let e = e.map_err(|e| e.to_string())?;
            let meta = e.metadata().map_err(|e| e.to_string())?;
            let name = e.file_name().to_string_lossy().into_owned();
            if !meta.is_file() || name.starts_with('.') || meta.len() > 16 << 20 {
                continue;
            }
            let data = std::fs::read(e.path()).map_err(|e| format!("{name}: {e}"))?;
            files.push((name, data));
        }
        let title = path
            .canonicalize()
            .ok()
            .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
            .unwrap_or_else(|| "HOST".into());
        return Ok(Storage::Host(HostDir::new(&title, files)));
    }
    let data = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
    Storage::from_image(&data, write_protect).map_err(|e| format!("{}: {e}", path.display()))
}

/// Write the changes a program made to the host directory on `device` back to `dir`.
pub fn apply_host_changes(
    m: &mut badline_core::c64::C64,
    device: u8,
    dir: &std::path::Path,
) -> Result<String, String> {
    use badline_core::vdrive::host::HostChange;
    let mut out = String::new();
    for c in m.take_host_changes(device) {
        let r = match &c {
            HostChange::Write { host_name, data } => std::fs::write(dir.join(host_name), data)
                .map(|_| format!("wrote {host_name} ({} bytes)\n", data.len())),
            HostChange::Delete { host_name } => {
                std::fs::remove_file(dir.join(host_name)).map(|_| format!("deleted {host_name}\n"))
            }
            HostChange::Rename { from, to } => std::fs::rename(dir.join(from), dir.join(to))
                .map(|_| format!("renamed {from} -> {to}\n")),
        };
        out.push_str(&r.map_err(|e| format!("{}: {c:?}: {e}", dir.display()))?);
    }
    Ok(out)
}

/// Save the image in virtual drive `device` to `path` (.d64/.g64/.scp/.p64/.nib/.nbz).
pub fn save_vdrive_disk(
    m: &mut badline_core::c64::C64,
    device: u8,
    path: &std::path::Path,
) -> Result<String, String> {
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("");
    let v = m
        .vdrive_mut(device)
        .ok_or(format!("no virtual drive {device}"))?;
    let image = v
        .dos
        .storage
        .to_image(ext)
        .ok_or(format!("virtual drive {device} holds no disk image"))??;
    std::fs::write(path, image).map_err(|e| format!("{}: {e}", path.display()))?;
    if let badline_core::vdrive::Storage::Image { dirty, .. } = &mut v.dos.storage {
        *dirty = false;
    }
    Ok(format!(
        "virtual drive {device}: image saved to {}\n",
        path.display()
    ))
}

/// Read a .crt file into a pluggable cartridge.
pub fn load_cartridge(
    path: &std::path::Path,
) -> Result<badline_core::c64::cart::Cartridge, String> {
    let data = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let crt = badline_core::media::crt::Crt::parse(&data)
        .map_err(|e| format!("{}: {e}", path.display()))?;
    badline_core::c64::cart::Cartridge::from_crt(&crt)
        .map_err(|e| format!("{}: {e}", path.display()))
}

/// Entry `n` of a T64 archive as PRG, plus a listing of all entries.
pub fn t64_entry(path: &std::path::Path, n: usize) -> Result<(Vec<u8>, String), String> {
    let data = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let t = badline_core::media::t64::T64::parse(&data)
        .map_err(|e| format!("{}: {e}", path.display()))?;
    let mut list = format!("T64 \"{}\":\n", t.name);
    for (i, e) in t.entries.iter().enumerate() {
        list.push_str(&format!(
            "  {i}: \"{}\" ${:04X}-${:04X}\n",
            e.display_name(),
            e.start,
            (e.start as usize + e.data.len()).saturating_sub(1)
        ));
    }
    let e = t
        .entries
        .get(n)
        .ok_or(format!("{}: no entry {n}", path.display()))?;
    Ok((e.to_prg(), list))
}

/// Platform config directory for badline.
pub fn config_dir() -> PathBuf {
    let env = |k: &str| std::env::var_os(k).map(PathBuf::from);
    let home = || env("HOME").unwrap_or_default();
    let base = if cfg!(windows) {
        env("APPDATA").unwrap_or_default()
    } else if cfg!(target_os = "macos") {
        home().join("Library/Application Support")
    } else {
        env("XDG_CONFIG_HOME").unwrap_or_else(|| home().join(".config"))
    };
    base.join("badline")
}

/// Platform data directory for badline (saved states): `$XDG_DATA_HOME/badline`
/// (`~/.local/share/badline`) on Linux, the config folder elsewhere.
pub fn data_dir() -> PathBuf {
    if cfg!(any(windows, target_os = "macos")) {
        return config_dir();
    }
    let env = |k: &str| {
        std::env::var_os(k)
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
    };
    env("XDG_DATA_HOME")
        .unwrap_or_else(|| env("HOME").unwrap_or_default().join(".local/share"))
        .join("badline")
}
