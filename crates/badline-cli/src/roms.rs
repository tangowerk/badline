//! ROM discovery, verification and optional download.
//!
//! badline ships no ROMs. `badline roms fetch` downloads the original Commodore images
//! from zimmers.net on explicit user request and verifies them by SHA-256.

use std::path::{Path, PathBuf};

use badline_core::c64::Roms;
use badline_core::drive::DosRom;
use sha2::{Digest, Sha256};

pub struct RomInfo {
    pub slot: &'static str,
    pub part: &'static str,
    pub size: usize,
    pub sha256: &'static str,
    /// File names we recognise (first one is used when downloading).
    pub names: &'static [&'static str],
    pub url: &'static str,
}

/// The stock PAL C64 ROM set (CRC32 dbe3e7c7 / f833d117 / ec4272ee).
pub const STOCK: [RomInfo; 3] = [
    RomInfo {
        slot: "basic",
        part: "901226-01",
        size: 0x2000,
        sha256: "89878cea0a268734696de11c4bae593eaaa506465d2029d619c0e0cbccdfa62d",
        names: &["basic.901226-01.bin", "basic-901226-01.bin", "basic"],
        url: "https://www.zimmers.net/anonftp/pub/cbm/firmware/computers/c64/basic.901226-01.bin",
    },
    RomInfo {
        slot: "kernal",
        part: "901227-03",
        size: 0x2000,
        sha256: "83c60d47047d7beab8e5b7bf6f67f80daa088b7a6a27de0d7e016f6484042721",
        names: &["kernal.901227-03.bin", "kernal-901227-03.bin", "kernal"],
        url: "https://www.zimmers.net/anonftp/pub/cbm/firmware/computers/c64/kernal.901227-03.bin",
    },
    RomInfo {
        slot: "chargen",
        part: "901225-01",
        size: 0x1000,
        sha256: "fd0d53b8480e86163ac98998976c72cc58d5dd8eb824ed7b829774e74213b420",
        names: &[
            "characters.901225-01.bin",
            "chargen-901225-01.bin",
            "chargen",
        ],
        url: "https://www.zimmers.net/anonftp/pub/cbm/firmware/computers/c64/characters.901225-01.bin",
    },
];

/// 1541 DOS ROMs: the 1541-II image (default) and the two halves of the original
/// 1541 (CRC32 899fa3c5 / 29ae9752 / 361c9f37).
pub const DRIVE: [RomInfo; 3] = [
    RomInfo {
        slot: "1541-II",
        part: "251968-03",
        size: 0x4000,
        sha256: "326c289c38753323d7e8167897447cf61ef35189d82eb8d75210ece949adda7c",
        names: &["1541-II.251968-03.bin", "dos1541-II"],
        url: "https://www.zimmers.net/anonftp/pub/cbm/firmware/drives/new/1541/1541-II.251968-03.bin",
    },
    RomInfo {
        slot: "1541-lo",
        part: "325302-01",
        size: 0x2000,
        sha256: "6fa7b07aff92da66b0a28a52bb3c82ffe310ab0fad2cc473b40137a8d299c7e5",
        names: &["1541-c000.325302-01.bin"],
        url: "https://www.zimmers.net/anonftp/pub/cbm/firmware/drives/new/1541/1541-c000.325302-01.bin",
    },
    RomInfo {
        slot: "1541-hi",
        part: "901229-05",
        size: 0x2000,
        sha256: "f973fe75aa79efc863a2f24e3bf7a90dba802a2049a32283182c2924a3d45935",
        names: &["1541-e000.901229-05.bin"],
        url: "https://www.zimmers.net/anonftp/pub/cbm/firmware/drives/new/1541/1541-e000.901229-05.bin",
    },
];

/// Drive ROM variant.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DriveModel {
    /// 1541-II (251968-03), the default.
    Ii,
    /// Original 1541 (325302-01 + 901229-05).
    Original,
}

impl DriveModel {
    pub fn by_name(name: &str) -> Result<Self, String> {
        match name {
            "ii" | "1541-ii" | "1541ii" => Ok(DriveModel::Ii),
            "original" | "1541" => Ok(DriveModel::Original),
            _ => Err(format!("unknown drive ROM {name} (ii, original)")),
        }
    }
}

fn read_slot(dir: &Path, info: &RomInfo) -> Result<Vec<u8>, String> {
    let path = match find(dir, info) {
        Found::Stock(p) | Found::Custom(p, _) => p,
        Found::WrongSize(p, n) => {
            return Err(format!(
                "{}: {n} bytes, expected {}",
                p.display(),
                info.size
            ));
        }
        Found::Missing => {
            return Err(format!(
                "{} ROM not found in {} – run `badline roms fetch` (downloads the \
                 original Commodore ROMs from zimmers.net) or point --roms/BADLINE_ROMS \
                 at your own copies",
                info.slot,
                dir.display()
            ));
        }
    };
    std::fs::read(&path).map_err(|e| format!("{}: {e}", path.display()))
}

/// Load the DOS ROM of a 1541 from `dir`.
pub fn load_dos(dir: &Path, model: DriveModel) -> Result<DosRom, String> {
    match model {
        DriveModel::Ii => DosRom::new(&read_slot(dir, &DRIVE[0])?),
        DriveModel::Original => {
            let mut d = read_slot(dir, &DRIVE[1])?;
            d.extend(read_slot(dir, &DRIVE[2])?);
            DosRom::new(&d)
        }
    }
}

fn sha256_hex(data: &[u8]) -> String {
    Sha256::digest(data)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// Platform data directory for ROMs.
pub fn default_dir() -> PathBuf {
    let home = || {
        std::env::var_os("HOME")
            .map(PathBuf::from)
            .unwrap_or_default()
    };
    let base = if cfg!(windows) {
        std::env::var_os("APPDATA")
            .map(PathBuf::from)
            .unwrap_or_default()
    } else if cfg!(target_os = "macos") {
        home().join("Library/Application Support")
    } else {
        std::env::var_os("XDG_DATA_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| home().join(".local/share"))
    };
    base.join("badline").join("roms")
}

/// ROM directory: `--roms`, then `$BADLINE_ROMS`, then `./roms` if present, else the
/// platform data directory.
pub fn resolve_dir(explicit: Option<&Path>) -> PathBuf {
    if let Some(p) = explicit {
        return p.to_path_buf();
    }
    if let Some(p) = std::env::var_os("BADLINE_ROMS") {
        return PathBuf::from(p);
    }
    let local = PathBuf::from("roms");
    if local.is_dir() {
        return local;
    }
    default_dir()
}

/// Status of one ROM slot in a directory.
pub enum Found {
    Stock(PathBuf),
    /// Right size but unknown checksum (e.g. a custom KERNAL).
    Custom(PathBuf, String),
    WrongSize(PathBuf, usize),
    Missing,
}

pub fn find(dir: &Path, info: &RomInfo) -> Found {
    for name in info.names {
        let path = dir.join(name);
        if let Ok(data) = std::fs::read(&path) {
            if data.len() != info.size {
                return Found::WrongSize(path, data.len());
            }
            let sum = sha256_hex(&data);
            return if sum == info.sha256 {
                Found::Stock(path)
            } else {
                Found::Custom(path, sum)
            };
        }
    }
    Found::Missing
}

/// Load the ROM set from `dir`. Custom images of the right size are accepted.
pub fn load(dir: &Path) -> Result<Roms, String> {
    let mut images = Vec::new();
    for info in &STOCK {
        images.push(read_slot(dir, info)?);
    }
    Roms::new(&images[0], &images[1], &images[2])
}

pub fn status(dir: &Path) -> String {
    let mut out = format!("ROM directory: {}\n", dir.display());
    for info in STOCK.iter().chain(&DRIVE) {
        let s = match find(dir, info) {
            Found::Stock(p) => format!("ok ({}, {})", info.part, p.display()),
            Found::Custom(p, sum) => format!("custom image {} (sha256 {sum})", p.display()),
            Found::WrongSize(p, n) => format!("WRONG SIZE {} ({n} bytes)", p.display()),
            Found::Missing => "missing".into(),
        };
        out.push_str(&format!("  {:<8} {s}\n", info.slot));
    }
    out
}

/// Download missing stock ROMs into `dir`, verifying each by SHA-256.
pub fn fetch(dir: &Path) -> Result<String, String> {
    std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let mut out = String::new();
    for info in STOCK.iter().chain(&DRIVE) {
        if !matches!(find(dir, info), Found::Missing) {
            out.push_str(&format!("{}: present, skipped\n", info.slot));
            continue;
        }
        let data = ureq::get(info.url)
            .call()
            .map_err(|e| format!("{}: {e}", info.url))?
            .body_mut()
            .read_to_vec()
            .map_err(|e| format!("{}: {e}", info.url))?;
        let sum = sha256_hex(&data);
        if data.len() != info.size || sum != info.sha256 {
            return Err(format!(
                "{}: checksum mismatch ({} bytes, sha256 {sum}) – not saved",
                info.url,
                data.len()
            ));
        }
        let path = dir.join(info.names[0]);
        std::fs::write(&path, &data).map_err(|e| format!("{}: {e}", path.display()))?;
        out.push_str(&format!(
            "{}: {} verified -> {}\n",
            info.slot,
            info.part,
            path.display()
        ));
    }
    Ok(out)
}
