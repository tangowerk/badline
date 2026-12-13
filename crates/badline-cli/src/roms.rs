//! ROM discovery, verification and optional download.
//!
//! badline ships no ROMs. `badline roms fetch` downloads the original Commodore images
//! from zimmers.net on explicit user request and verifies them by SHA-256;
//! `badline roms fetch dolphindos|speeddos` the parallel-cable speeders' KERNAL and
//! 1541 DOS ROMs from a GitHub repository, pinned to one commit, verified the same
//! way.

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

/// GitHub repository with the unmodified DolphinDOS 2 and SpeedDOS Plus images (its
/// `rom/` folder; the stock 1541-II ROM there is bit-identical to zimmers.net's),
/// pinned to one commit so the checksums stay valid.
macro_rules! ramboard {
    ($file:literal) => {
        concat!(
            "https://raw.githubusercontent.com/ytmytm/1541-RAMBOardII/",
            "8a4e9820cf0ae461effec796d61257b9e1b94d24/rom/",
            $file
        )
    };
}

/// DolphinDOS 2 (parallel cable): C64 KERNAL and the 1541 DOS for a drive with 8K
/// RAM at $8000-$9FFF (32K image, $A000-$FFFF visible).
pub const DOLPHIN: [RomInfo; 2] = [
    RomInfo {
        slot: "dolphin-kernal",
        part: "DolphinDOS 2",
        size: 0x2000,
        sha256: "ae23018d0d515da7e3ce93bd0acde56cf96d507f356317963aa936d4f9a37433",
        names: &["DolphinDOS2-Kernal-C64.rom"],
        url: ramboard!("DolphinDOS2-Kernal-C64.rom"),
    },
    RomInfo {
        slot: "dolphin-1541",
        part: "DolphinDOS 2",
        size: 0x8000,
        sha256: "7eaaa16459236adf94438aa7f2cef5d46394932dcfb5660ebb969e551870cfa0",
        names: &["DolphinDOS2-1541-II.bin"],
        url: ramboard!("DolphinDOS2-1541-II.bin"),
    },
];

/// SpeedDOS Plus (parallel cable): C64 KERNAL and the 35-track 1541-II DOS.
pub const SPEEDDOS: [RomInfo; 2] = [
    RomInfo {
        slot: "speeddos-kernal",
        part: "SpeedDOS Plus",
        size: 0x2000,
        sha256: "8053d4877d4a3bf0da6829835d7843bf3e1f63fdc761418edc986aa5ac22f9f8",
        names: &["C64-SpeedDOS-Plus.rom"],
        url: ramboard!("C64-SpeedDOS-Plus.rom"),
    },
    RomInfo {
        slot: "speeddos-1541",
        part: "SpeedDOS Plus",
        size: 0x4000,
        sha256: "072898cfddd5875721519c8f858150bea82059ea942f18a85797e8a87619ee19",
        names: &["1541-II-SpeedDOS-35.rom"],
        url: ramboard!("1541-II-SpeedDOS-35.rom"),
    },
];

/// A set of ROMs to download.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RomSet {
    /// KERNAL, BASIC, character ROM and the 1541 DOS ROMs (Commodore originals).
    Stock,
    DolphinDos,
    SpeedDos,
}

impl RomSet {
    pub const ALL: [RomSet; 3] = [RomSet::Stock, RomSet::DolphinDos, RomSet::SpeedDos];

    pub fn by_name(name: &str) -> Result<Self, String> {
        match name.to_ascii_lowercase().as_str() {
            "stock" => Ok(RomSet::Stock),
            "dolphindos" | "dolphin" => Ok(RomSet::DolphinDos),
            "speeddos" => Ok(RomSet::SpeedDos),
            _ => Err(format!(
                "unknown ROM set {name} (stock, dolphindos, speeddos)"
            )),
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            RomSet::Stock => "stock",
            RomSet::DolphinDos => "DolphinDOS 2",
            RomSet::SpeedDos => "SpeedDOS Plus",
        }
    }

    pub fn infos(self) -> Vec<&'static RomInfo> {
        match self {
            RomSet::Stock => STOCK.iter().chain(&DRIVE).collect(),
            RomSet::DolphinDos => DOLPHIN.iter().collect(),
            RomSet::SpeedDos => SPEEDDOS.iter().collect(),
        }
    }

    /// Every ROM of the set is in `dir` (any content of the right size).
    pub fn present(self, dir: &Path) -> bool {
        self.infos().iter().all(|i| {
            i.names
                .iter()
                .any(|n| std::fs::metadata(dir.join(n)).is_ok_and(|m| m.len() == i.size as u64))
        })
    }
}

/// Drive ROM variant.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DriveModel {
    /// 1541-II (251968-03), the default.
    Ii,
    /// Original 1541 (325302-01 + 901229-05).
    Original,
    /// DolphinDOS 2: 32K drive ROM + 8K RAM expansion, own KERNAL, parallel cable.
    DolphinDos,
    /// SpeedDOS Plus: 16K drive ROM, own KERNAL, parallel cable.
    SpeedDos,
}

impl DriveModel {
    pub fn by_name(name: &str) -> Result<Self, String> {
        match name {
            "ii" | "1541-ii" | "1541ii" => Ok(DriveModel::Ii),
            "original" | "1541" => Ok(DriveModel::Original),
            "dolphindos" | "dolphin" => Ok(DriveModel::DolphinDos),
            "speeddos" => Ok(DriveModel::SpeedDos),
            _ => Err(format!(
                "unknown drive ROM {name} (ii, original, dolphindos, speeddos)"
            )),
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

/// A parallel-cable speeder needs its own KERNAL and the cable.
impl DriveModel {
    pub fn speeder(self) -> bool {
        matches!(self, DriveModel::DolphinDos | DriveModel::SpeedDos)
    }

    fn set(self) -> Option<RomSet> {
        match self {
            DriveModel::DolphinDos => Some(RomSet::DolphinDos),
            DriveModel::SpeedDos => Some(RomSet::SpeedDos),
            _ => None,
        }
    }
}

#[derive(Clone)]
/// A drive's ROMs: the DOS, the RAM/ROM expansion (DolphinDOS 2) and the C64 KERNAL
/// the speeder needs.
pub struct DriveRoms {
    pub dos: DosRom,
    pub exp: Option<badline_core::drive::Expansion>,
    pub kernal: Option<Vec<u8>>,
}

impl std::fmt::Debug for DriveRoms {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DriveRoms")
            .field("expansion", &self.exp.is_some())
            .field("kernal", &self.kernal.is_some())
            .finish()
    }
}

/// Load everything drive model `model` needs from `dir`.
pub fn load_drive(dir: &Path, model: DriveModel) -> Result<DriveRoms, String> {
    let Some(set) = model.set() else {
        return Ok(DriveRoms {
            dos: load_dos(dir, model)?,
            exp: None,
            kernal: None,
        });
    };
    let infos = set.infos();
    let read = |i: &RomInfo| {
        read_slot(dir, i).map_err(|e| {
            format!(
                "{e} (the {} ROMs: `badline roms fetch {}` or SYSTEM → OPTIONAL ROMS)",
                set.name(),
                if set == RomSet::DolphinDos {
                    "dolphindos"
                } else {
                    "speeddos"
                }
            )
        })
    };
    let kernal = read(infos[0])?;
    let drive = read(infos[1])?;
    let (dos, exp) = if drive.len() == 0x8000 {
        let (e, d) = badline_core::drive::Expansion::from_image(&drive)?;
        (d, Some(e))
    } else {
        (DosRom::new(&drive)?, None)
    };
    Ok(DriveRoms {
        dos,
        exp,
        kernal: Some(kernal),
    })
}

/// Load the DOS ROM of a 1541 from `dir`.
pub fn load_dos(dir: &Path, model: DriveModel) -> Result<DosRom, String> {
    match model {
        DriveModel::Ii => DosRom::new(&read_slot(dir, &DRIVE[0])?),
        DriveModel::DolphinDos | DriveModel::SpeedDos => Ok(load_drive(dir, model)?.dos),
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
    for set in RomSet::ALL {
        if set != RomSet::Stock {
            out.push_str(&format!(
                "{} (optional, parallel cable – `badline roms fetch {}`):\n",
                set.name(),
                if set == RomSet::DolphinDos {
                    "dolphindos"
                } else {
                    "speeddos"
                }
            ));
        }
        for info in set.infos() {
            let s = match find(dir, info) {
                Found::Stock(p) => format!("ok ({}, {})", info.part, p.display()),
                Found::Custom(p, sum) => {
                    format!("custom image {} (sha256 {sum})", p.display())
                }
                Found::WrongSize(p, n) => format!("WRONG SIZE {} ({n} bytes)", p.display()),
                Found::Missing => "missing".into(),
            };
            out.push_str(&format!("  {:<15} {s}\n", info.slot));
        }
    }
    out
}

/// Download missing stock ROMs into `dir`, verifying each by SHA-256.
pub fn fetch(dir: &Path) -> Result<String, String> {
    fetch_set(dir, RomSet::Stock)
}

/// Download the missing ROMs of `set` into `dir`, verifying each by SHA-256 (a file
/// that does not match is not saved).
pub fn fetch_set(dir: &Path, set: RomSet) -> Result<String, String> {
    std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let mut out = String::new();
    for info in set.infos() {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sets_by_name_and_pinned_sources() {
        assert_eq!(RomSet::by_name("DolphinDOS"), Ok(RomSet::DolphinDos));
        assert_eq!(RomSet::by_name("speeddos"), Ok(RomSet::SpeedDos));
        assert!(RomSet::by_name("jiffydos").is_err());
        for set in RomSet::ALL {
            for i in set.infos() {
                assert_eq!(i.sha256.len(), 64, "{}", i.slot);
                if set != RomSet::Stock {
                    // A moving branch would break the checksums one day.
                    assert!(i.url.contains("/8a4e9820cf0ae461effec796d61257b9e1b94d24/"));
                    assert!(i.url.ends_with(i.names[0]));
                }
            }
        }
    }

    #[test]
    fn present_needs_every_rom_of_the_set_at_its_size() {
        let dir = std::env::temp_dir().join(format!("badline-romset-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        assert!(!RomSet::DolphinDos.present(&dir));
        std::fs::write(dir.join(DOLPHIN[0].names[0]), vec![0u8; DOLPHIN[0].size]).unwrap();
        assert!(!RomSet::DolphinDos.present(&dir));
        std::fs::write(dir.join(DOLPHIN[1].names[0]), vec![0u8; 100]).unwrap();
        assert!(!RomSet::DolphinDos.present(&dir));
        std::fs::write(dir.join(DOLPHIN[1].names[0]), vec![0u8; DOLPHIN[1].size]).unwrap();
        assert!(RomSet::DolphinDos.present(&dir));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
