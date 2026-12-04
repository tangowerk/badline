//! State store (M14, backlog #51/#52): one global list of saved machines, newest
//! first, plus the resume state written on quit. Each entry is three files sharing an
//! id: `<id>.bls` (the machine, self-contained incl. disks, cartridge and tape),
//! `<id>.png` (preview: the screen at save time) and `<id>.toml` (metadata). The
//! metadata file is written last, so an entry only exists once it is complete.
//! Nothing is ever deleted automatically (SPEC "Decisions (M14 …)").

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// Paths of the media the machine held when it was saved. Loading a state never
/// writes to them by itself; they only tell the write-back prompt where a changed
/// disk, flash or tape would go.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct MediaPaths {
    pub drive8: Option<PathBuf>,
    pub drive9: Option<PathBuf>,
    pub cart: Option<PathBuf>,
    pub tape: Option<PathBuf>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Meta {
    /// Program name from the loaded medium (filter key in the list).
    pub program: String,
    /// Wall-clock save time, milliseconds since the Unix epoch.
    pub saved_ms: u64,
    /// Emulated time since the machine's power-on, in CPU cycles.
    pub cycles: u64,
    /// Machine preset (`VicModel::preset`; empty in states saved before #141 S2c =
    /// a PAL machine).
    pub machine: String,
    pub note: String,
    pub media: MediaPaths,
    /// badline version that wrote the state.
    pub badline: String,
}

impl Meta {
    /// The state's machine runs at the NTSC clock.
    pub fn ntsc(&self) -> bool {
        badline_core::c64::vic::VicModel::by_name(&self.machine).is_some_and(|m| m.is_ntsc())
    }

    /// Emulated play time in seconds (at the machine's clock).
    pub fn play_seconds(&self) -> f64 {
        let hz = if self.ntsc() {
            badline_core::NTSC_CPU_HZ
        } else {
            badline_core::PAL_CPU_HZ
        };
        self.cycles as f64 / hz
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Entry {
    pub id: String,
    pub meta: Meta,
    /// Bytes of all three files.
    pub size: u64,
}

/// Which state to load.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Which {
    /// n-th newest list entry, 1 = newest.
    Nth(usize),
    Id(String),
    Resume,
}

const RESUME: &str = "resume";

pub struct Store {
    dir: PathBuf,
}

impl Store {
    pub fn new(dir: PathBuf) -> Store {
        Store { dir }
    }

    /// `states` in the platform data folder.
    pub fn default_dir() -> PathBuf {
        super::config::data_dir().join("states")
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    fn file(&self, id: &str, ext: &str) -> PathBuf {
        self.dir.join(format!("{id}.{ext}"))
    }

    /// All complete entries, newest first (ids sort by save time).
    pub fn list(&self) -> Vec<Entry> {
        let Ok(rd) = std::fs::read_dir(&self.dir) else {
            return Vec::new();
        };
        let mut v: Vec<Entry> = rd
            .flatten()
            .filter_map(|e| {
                let p = e.path();
                if p.extension()? != "toml" {
                    return None;
                }
                let id = p.file_stem()?.to_str()?.to_string();
                if id == RESUME || !self.file(&id, "bls").is_file() {
                    return None;
                }
                let meta = toml::from_str(&std::fs::read_to_string(&p).ok()?).ok()?;
                let size = ["bls", "png", "toml"]
                    .iter()
                    .filter_map(|x| std::fs::metadata(self.file(&id, x)).ok())
                    .map(|m| m.len())
                    .sum();
                Some(Entry { id, meta, size })
            })
            .collect();
        v.sort_by(|a, b| b.id.cmp(&a.id));
        v
    }

    /// Store a new entry (never overwrites one); returns its id.
    pub fn save(&self, data: &[u8], preview: &[u8], meta: &Meta) -> Result<String, String> {
        self.mkdir()?;
        // Zero-padded milliseconds: lexical order = time order. A clash (two saves
        // in one millisecond, or a clock set back) takes the next free number.
        let mut n = meta.saved_ms;
        let id = loop {
            let id = format!("{n:014}");
            if !self.file(&id, "toml").exists() && !self.file(&id, "bls").exists() {
                break id;
            }
            n += 1;
        };
        self.write(&id, data, preview, meta)?;
        Ok(id)
    }

    /// Overwrite the resume state.
    pub fn save_resume(&self, data: &[u8], preview: &[u8], meta: &Meta) -> Result<(), String> {
        self.mkdir()?;
        self.write(RESUME, data, preview, meta)
    }

    pub fn has_resume(&self) -> bool {
        self.file(RESUME, "bls").is_file()
    }

    pub fn remove_resume(&self) {
        for x in ["toml", "bls", "png"] {
            let _ = std::fs::remove_file(self.file(RESUME, x));
        }
    }

    /// Read a state and its metadata.
    pub fn load(&self, which: &Which) -> Result<(String, Vec<u8>, Meta), String> {
        let id = match which {
            Which::Nth(n) => {
                let list = self.list();
                if list.is_empty() {
                    return Err("no saved states".into());
                }
                let e = list
                    .into_iter()
                    .nth(n.saturating_sub(1))
                    .ok_or(format!("no state #{n}"))?;
                e.id
            }
            Which::Id(id) => id.clone(),
            Which::Resume => RESUME.to_string(),
        };
        let bls = self.file(&id, "bls");
        let data = std::fs::read(&bls).map_err(|e| format!("{}: {e}", bls.display()))?;
        let meta = std::fs::read_to_string(self.file(&id, "toml"))
            .ok()
            .and_then(|s| toml::from_str(&s).ok())
            .unwrap_or_default();
        Ok((id, data, meta))
    }

    /// Preview PNG of an entry.
    pub fn preview_path(&self, id: &str) -> PathBuf {
        self.file(id, "png")
    }

    pub fn set_note(&self, id: &str, note: &str) -> Result<(), String> {
        let p = self.file(id, "toml");
        let mut meta: Meta = std::fs::read_to_string(&p)
            .map_err(|e| format!("{}: {e}", p.display()))
            .and_then(|s| toml::from_str(&s).map_err(|e| format!("{}: {e}", p.display())))?;
        meta.note = note.to_string();
        write_atomic(&p, toml::to_string_pretty(&meta).unwrap().as_bytes())
    }

    /// Delete an entry (metadata first: a half-deleted entry is invisible).
    pub fn delete(&self, id: &str) -> Result<(), String> {
        let p = self.file(id, "toml");
        std::fs::remove_file(&p).map_err(|e| format!("{}: {e}", p.display()))?;
        let _ = std::fs::remove_file(self.file(id, "bls"));
        let _ = std::fs::remove_file(self.file(id, "png"));
        Ok(())
    }

    fn mkdir(&self) -> Result<(), String> {
        std::fs::create_dir_all(&self.dir).map_err(|e| format!("{}: {e}", self.dir.display()))
    }

    fn write(&self, id: &str, data: &[u8], preview: &[u8], meta: &Meta) -> Result<(), String> {
        write_atomic(&self.file(id, "bls"), data)?;
        write_atomic(&self.file(id, "png"), preview)?;
        let toml = toml::to_string_pretty(meta).map_err(|e| e.to_string())?;
        write_atomic(&self.file(id, "toml"), toml.as_bytes())
    }
}

impl Store {
    /// Copy an entry's state file to `dir` as `<program>-<date>.bls` (a free name).
    pub fn export(&self, e: &Entry, dir: &Path) -> Result<PathBuf, String> {
        let safe: String = e
            .meta
            .program
            .chars()
            .map(|c| {
                if c.is_alphanumeric() || "-_.".contains(c) {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        let stamp = chrono::DateTime::from_timestamp_millis(e.meta.saved_ms as i64)
            .map(|t| {
                t.with_timezone(&chrono::Local)
                    .format("%Y%m%d-%H%M%S")
                    .to_string()
            })
            .unwrap_or_else(|| e.id.clone());
        let base = format!("{}-{stamp}", if safe.is_empty() { "state" } else { &safe });
        let target = (0..)
            .map(|n| match n {
                0 => dir.join(format!("{base}.bls")),
                n => dir.join(format!("{base}-{n}.bls")),
            })
            .find(|p| !p.exists())
            .unwrap();
        std::fs::copy(self.file(&e.id, "bls"), &target)
            .map_err(|err| format!("{}: {err}", target.display()))?;
        Ok(target)
    }

    /// Preview as RGB (width, height, pixels), PNG expanded.
    pub fn preview_rgb(&self, id: &str) -> Option<(usize, usize, Vec<u8>)> {
        let data = std::fs::read(self.preview_path(id)).ok()?;
        let mut dec = png::Decoder::new(std::io::Cursor::new(data));
        dec.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
        let mut r = dec.read_info().ok()?;
        let mut buf = vec![0; r.output_buffer_size()?];
        let info = r.next_frame(&mut buf).ok()?;
        let (w, h) = (info.width as usize, info.height as usize);
        let rgb = match info.color_type {
            png::ColorType::Rgb => buf[..w * h * 3].to_vec(),
            png::ColorType::Rgba => buf[..w * h * 4]
                .chunks(4)
                .flat_map(|p| [p[0], p[1], p[2]])
                .collect(),
            png::ColorType::Grayscale => buf[..w * h].iter().flat_map(|&g| [g, g, g]).collect(),
            _ => return None,
        };
        Some((w, h, rgb))
    }
}

/// Local date and time of a save (`2026-12-03 23:11`).
pub fn date_text(saved_ms: u64) -> String {
    chrono::DateTime::from_timestamp_millis(saved_ms as i64)
        .map(|t| {
            t.with_timezone(&chrono::Local)
                .format("%Y-%m-%d %H:%M")
                .to_string()
        })
        .unwrap_or_default()
}

/// `3.4 MB` / `812 KB`.
pub fn size_text(bytes: u64) -> String {
    if bytes >= 1 << 20 {
        format!("{:.1} MB", bytes as f64 / (1 << 20) as f64)
    } else {
        format!("{} KB", bytes.div_ceil(1024))
    }
}

/// Write a sibling and rename: a crash never leaves half a file.
fn write_atomic(path: &Path, data: &[u8]) -> Result<(), String> {
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".tmp");
    let tmp = PathBuf::from(tmp);
    std::fs::write(&tmp, data).map_err(|e| format!("{}: {e}", tmp.display()))?;
    std::fs::rename(&tmp, path).map_err(|e| format!("{}: {e}", path.display()))
}

/// Milliseconds since the Unix epoch.
pub fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

/// `1:02:03` / `2:03` play time.
pub fn play_time(seconds: f64) -> String {
    let s = seconds.max(0.0) as u64;
    let (h, m, s) = (s / 3600, s / 60 % 60, s % 60);
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp_store(tag: &str) -> Store {
        let dir = std::env::temp_dir().join(format!("badline-states-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        Store::new(dir)
    }

    fn meta(program: &str, ms: u64) -> Meta {
        Meta {
            program: program.into(),
            saved_ms: ms,
            cycles: 985_249 * 75,
            ..Meta::default()
        }
    }

    #[test]
    fn entries_list_newest_first_and_never_overwrite() {
        let s = tmp_store("list");
        assert!(s.list().is_empty());
        assert!(s.load(&Which::Nth(1)).is_err());
        let a = s.save(b"A", b"pa", &meta("one", 1000)).unwrap();
        let b = s.save(b"B", b"pb", &meta("two", 3000)).unwrap();
        // Same millisecond: a new entry, not an overwrite.
        let c = s.save(b"C", b"pc", &meta("three", 3000)).unwrap();
        assert_ne!(b, c);
        let ids: Vec<_> = s.list().into_iter().map(|e| e.id).collect();
        assert_eq!(ids, vec![c.clone(), b.clone(), a.clone()]);
        assert_eq!(s.load(&Which::Nth(1)).unwrap().1, b"C");
        assert_eq!(s.load(&Which::Nth(3)).unwrap().1, b"A");
        assert!(s.load(&Which::Nth(4)).is_err());
        let (_, _, m) = s.load(&Which::Id(b.clone())).unwrap();
        assert_eq!(m.program, "two");
        assert_eq!(play_time(m.play_seconds()), "1:15");
        s.set_note(&b, "before the boss").unwrap();
        assert_eq!(
            s.load(&Which::Id(b.clone())).unwrap().2.note,
            "before the boss"
        );
        s.delete(&c).unwrap();
        assert_eq!(s.list().len(), 2);
        assert_eq!(s.load(&Which::Nth(1)).unwrap().1, b"B");
        std::fs::remove_dir_all(s.dir()).unwrap();
    }

    #[test]
    fn resume_is_not_a_list_entry_and_incomplete_entries_are_hidden() {
        let s = tmp_store("resume");
        assert!(!s.has_resume());
        s.save_resume(b"R", b"p", &meta("game", 5)).unwrap();
        s.save_resume(b"R2", b"p", &meta("game", 6)).unwrap();
        assert!(s.has_resume());
        assert!(s.list().is_empty());
        assert_eq!(s.load(&Which::Resume).unwrap().1, b"R2");
        // A .bls without metadata (crash mid-save) is not listed.
        std::fs::write(s.dir().join("00000000000009.bls"), b"x").unwrap();
        assert!(s.list().is_empty());
        s.remove_resume();
        assert!(!s.has_resume());
        std::fs::remove_dir_all(s.dir()).unwrap();
    }

    #[test]
    fn preview_decodes_and_export_picks_free_names() {
        use badline_core::c64::vic::{FB_HEIGHT, FB_WIDTH};
        let s = tmp_store("export");
        let mut fb = vec![6u8; FB_WIDTH * FB_HEIGHT];
        fb[0] = 1;
        let crop = crate::screenshot::Crop::by_name("visible").unwrap();
        let png = crate::screenshot::png(&fb, crop, 1).unwrap();
        let id = s
            .save(b"STATE", &png, &meta("Last Ninja: 3", 1000))
            .unwrap();
        let (w, h, rgb) = s.preview_rgb(&id).unwrap();
        assert_eq!((w, h, rgb.len()), (384, 272, 384 * 272 * 3));
        let out = s.dir().join("out");
        std::fs::create_dir_all(&out).unwrap();
        let e = &s.list()[0];
        let a = s.export(e, &out).unwrap();
        let b = s.export(e, &out).unwrap();
        assert_ne!(a, b);
        let name = a.file_name().unwrap().to_string_lossy().into_owned();
        assert!(
            name.starts_with("Last_Ninja__3-") && name.ends_with(".bls"),
            "{name}"
        );
        assert_eq!(std::fs::read(&b).unwrap(), b"STATE");
        assert_eq!(size_text(3 << 20), "3.0 MB");
        assert_eq!(size_text(1000), "1 KB");
        std::fs::remove_dir_all(s.dir()).unwrap();
    }

    #[test]
    fn play_time_format() {
        assert_eq!(play_time(5.9), "0:05");
        assert_eq!(play_time(3723.0), "1:02:03");
    }
}
