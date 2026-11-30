//! Shared helpers: number parsing, loading, formatting.

use badline_core::cpu::Cpu;
use badline_core::cpu::disasm;
use badline_core::machine::Machine;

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
/// the format (.d64 only if every sector decodes cleanly, else .g64; .scp = exact flux).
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
