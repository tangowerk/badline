//! HVSC library for the jukebox (#43, M48 S1): an index of a local High Voltage SID
//! Collection (or any folder of `.sid` files), the song length database
//! (`DOCUMENTS/Songlengths.md5`), search, playlists and the download of the complete
//! collection from the official site. Pure apart from file and network access; the
//! GUI player sits on top.

use std::collections::HashMap;
use std::io::Read;
use std::path::{Path, PathBuf};

/// Where HVSC publishes its current version (JSON with `complete.url`).
pub const VERSION_API: &str = "https://www.hvsc.c64.org/api/v1/version/7z";

/// SID chip a tune asks for (PSID v2+ flags bits 4-5).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Chip {
    Unknown,
    Mos6581,
    Mos8580,
    Either,
}

/// Video clock a tune is made for (flags bits 2-3).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Clock {
    Unknown,
    Pal,
    Ntsc,
    Either,
}

/// One tune file of the library.
#[derive(Clone, Debug, PartialEq)]
pub struct Tune {
    /// Path below the library root with `/` separators and a leading `/`, as in
    /// HVSC (`/MUSICIANS/H/Hubbard_Rob/Commando.sid`).
    pub path: String,
    pub name: String,
    pub author: String,
    pub released: String,
    pub songs: u16,
    /// 1-based.
    pub start_song: u16,
    pub rsid: bool,
    pub chip: Chip,
    pub clock: Clock,
    /// SID chips the tune uses (2 or 3 for multi-SID tunes – the core plays the
    /// first one only).
    pub sids: u8,
    /// Length per song in milliseconds from the song length database (empty when
    /// unknown).
    pub lengths: Vec<u32>,
}

impl Tune {
    /// Length of `song` (1-based) if the database knows it.
    pub fn length(&self, song: u16) -> Option<u32> {
        self.lengths.get(song.checked_sub(1)? as usize).copied()
    }

    /// Group the tune belongs to: the composer folder below `MUSICIANS/<letter>/`,
    /// else the first folder (`DEMOS`, `GAMES`, …), else "".
    pub fn group(&self) -> &str {
        let mut parts = self.path.trim_start_matches('/').split('/');
        match parts.next() {
            Some("MUSICIANS") => {
                parts.next();
                parts.next().filter(|p| !p.ends_with(".sid")).unwrap_or("")
            }
            Some(first) if !first.ends_with(".sid") => first,
            _ => "",
        }
    }

    /// The composer folder as a name (`Hubbard_Rob` → "Hubbard Rob").
    pub fn group_name(&self) -> String {
        self.group().replace('_', " ")
    }

    /// The file name without `.sid`, underscores as spaces.
    pub fn file_title(&self) -> String {
        let f = self.path.rsplit('/').next().unwrap_or(&self.path);
        f.strip_suffix(".sid")
            .or_else(|| f.strip_suffix(".SID"))
            .unwrap_or(f)
            .replace('_', " ")
    }
}

/// Header fields of a PSID/RSID file (only what the library needs; the player uses
/// `badline_core::c64::psid::SidTune`).
pub fn parse_header(path: &str, head: &[u8]) -> Option<Tune> {
    if head.len() < 0x76 {
        return None;
    }
    let rsid = match &head[0..4] {
        b"PSID" => false,
        b"RSID" => true,
        _ => return None,
    };
    let be16 = |o: usize| u16::from_be_bytes([head[o], head[o + 1]]);
    let version = be16(4);
    let text = |o: usize| {
        let b = &head[o..o + 32];
        let end = b.iter().position(|&c| c == 0).unwrap_or(32);
        // Latin-1 as the format says.
        b[..end].iter().map(|&c| c as char).collect::<String>()
    };
    let songs = be16(0x0E).max(1);
    let start_song = be16(0x10).clamp(1, songs);
    let (mut chip, mut clock, mut sids) = (Chip::Unknown, Clock::Unknown, 1);
    if version >= 2 && head.len() >= 0x7C {
        let flags = be16(0x76);
        clock = match (flags >> 2) & 3 {
            1 => Clock::Pal,
            2 => Clock::Ntsc,
            3 => Clock::Either,
            _ => Clock::Unknown,
        };
        chip = match (flags >> 4) & 3 {
            1 => Chip::Mos6581,
            2 => Chip::Mos8580,
            3 => Chip::Either,
            _ => Chip::Unknown,
        };
        // Second / third SID address (v3 / v4): valid values are even $42-$FE.
        let valid = |a: u8| a >= 0x42 && a & 1 == 0;
        if version >= 3 && valid(head[0x7A]) {
            sids = 2;
            if version >= 4 && valid(head[0x7B]) {
                sids = 3;
            }
        }
    }
    Some(Tune {
        path: path.to_string(),
        name: text(0x16),
        author: text(0x36),
        released: text(0x56),
        songs,
        start_song,
        rsid,
        chip,
        clock,
        sids,
        lengths: Vec::new(),
    })
}

/// `m:ss[.SSS]` → milliseconds.
pub fn parse_length(s: &str) -> Option<u32> {
    let (m, rest) = s.split_once(':')?;
    let (sec, ms) = match rest.split_once('.') {
        Some((a, b)) => {
            if b.is_empty() || b.len() > 3 || !b.bytes().all(|c| c.is_ascii_digit()) {
                return None;
            }
            // "4:33.1" = 100 ms.
            let v: u32 = b.parse().ok()?;
            (a, v * 10u32.pow(3 - b.len() as u32))
        }
        None => (rest, 0),
    };
    let m: u32 = m.parse().ok()?;
    let sec: u32 = sec.parse().ok()?;
    if sec >= 60 {
        return None;
    }
    Some((m * 60 + sec) * 1000 + ms)
}

/// The song length database: lengths by HVSC path (from the `; /path` comment
/// before each entry) and by MD5 of the whole file.
#[derive(Default, Debug)]
pub struct Songlengths {
    by_path: HashMap<String, Vec<u32>>,
    by_md5: HashMap<String, Vec<u32>>,
}

impl Songlengths {
    pub fn parse(text: &str) -> Songlengths {
        let mut db = Songlengths::default();
        let mut path: Option<String> = None;
        for line in text.lines() {
            let line = line.trim();
            if let Some(c) = line.strip_prefix(';') {
                let c = c.trim();
                path = c.starts_with('/').then(|| c.to_string());
                continue;
            }
            let Some((md5, v)) = line.split_once('=') else {
                continue;
            };
            let md5 = md5.trim().to_ascii_lowercase();
            if md5.len() != 32 {
                continue;
            }
            let lens: Vec<u32> = v.split_whitespace().filter_map(parse_length).collect();
            if let Some(p) = path.take() {
                db.by_path.insert(p, lens.clone());
            }
            db.by_md5.insert(md5, lens);
        }
        db
    }

    pub fn len(&self) -> usize {
        self.by_md5.len()
    }

    pub fn is_empty(&self) -> bool {
        self.by_md5.is_empty()
    }

    pub fn by_path(&self, path: &str) -> Option<&[u32]> {
        self.by_path.get(path).map(Vec::as_slice)
    }

    /// Lengths of a file from its content (MD5 of the whole file).
    pub fn by_content(&self, file: &[u8]) -> Option<&[u32]> {
        self.by_md5.get(&md5_hex(file)).map(Vec::as_slice)
    }
}

pub fn md5_hex(data: &[u8]) -> String {
    use md5::Digest;
    md5::Md5::digest(data)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// The folder holding the tunes for a path the user chose: the folder itself, its
/// `C64Music` child, or the folder of a file inside it.
pub fn find_root(p: &Path) -> Option<PathBuf> {
    let p = if p.is_file() { p.parent()? } else { p };
    let child = p.join("C64Music");
    if child.join("DOCUMENTS").is_dir() {
        return Some(child);
    }
    p.is_dir().then(|| p.to_path_buf())
}

/// An indexed tune folder.
#[derive(Default, Debug)]
pub struct Library {
    pub root: PathBuf,
    pub tunes: Vec<Tune>,
    /// Lower-case search text per tune (path, name, author, released).
    hay: Vec<String>,
    /// Song length entries found in the folder's database.
    pub songlengths: usize,
    /// Tunes per composer/folder, sorted by name (built once).
    groups: Vec<(String, Vec<usize>)>,
}

impl Library {
    /// Index every `.sid` below `root` (sorted by path) with the song lengths of
    /// `root/DOCUMENTS/Songlengths.md5` when present.
    pub fn scan(root: &Path) -> Result<Library, String> {
        let mut files = Vec::new();
        walk(root, root, &mut files)?;
        files.sort_by_key(|(p, _)| p.to_lowercase());
        let db = std::fs::read_to_string(root.join("DOCUMENTS/Songlengths.md5"))
            .map(|t| Songlengths::parse(&t))
            .unwrap_or_default();
        let mut tunes = Vec::with_capacity(files.len());
        let mut head = [0u8; 0x7C];
        for (rel, full) in files {
            let Ok(mut f) = std::fs::File::open(&full) else {
                continue;
            };
            let n = read_full(&mut f, &mut head);
            let Some(mut t) = parse_header(&rel, &head[..n]) else {
                continue;
            };
            t.lengths = match db.by_path(&rel) {
                Some(l) => l.to_vec(),
                // Outside HVSC (or moved): by content.
                None if !db.is_empty() => std::fs::read(&full)
                    .ok()
                    .and_then(|d| db.by_content(&d).map(<[u32]>::to_vec))
                    .unwrap_or_default(),
                None => Vec::new(),
            };
            tunes.push(t);
        }
        Ok(Library::from_tunes(root, tunes, db.len()))
    }

    pub fn from_tunes(root: &Path, tunes: Vec<Tune>, songlengths: usize) -> Library {
        let hay = tunes
            .iter()
            .map(|t| {
                format!("{} {} {} {}", t.path, t.name, t.author, t.released)
                    .replace('_', " ")
                    .to_lowercase()
            })
            .collect();
        let mut map: std::collections::BTreeMap<String, Vec<usize>> = Default::default();
        for (i, t) in tunes.iter().enumerate() {
            map.entry(t.group().to_string()).or_default().push(i);
        }
        let mut groups: Vec<_> = map.into_iter().collect();
        groups.sort_by_key(|(g, _)| g.to_lowercase());
        Library {
            root: root.to_path_buf(),
            tunes,
            hay,
            songlengths,
            groups,
        }
    }

    /// The file of a tune.
    pub fn file(&self, t: &Tune) -> PathBuf {
        self.root.join(t.path.trim_start_matches('/'))
    }

    pub fn find(&self, path: &str) -> Option<usize> {
        self.tunes
            .binary_search_by(|t| cmp_path(&t.path, path))
            .ok()
    }

    /// Tunes whose path, name, author or release contain every word of `query`
    /// (case-insensitive; `_` counts as a space). An empty query matches nothing.
    pub fn search(&self, query: &str, limit: usize) -> Vec<usize> {
        let words: Vec<String> = query
            .split_whitespace()
            .map(|w| w.replace('_', " ").to_lowercase())
            .collect();
        if words.is_empty() {
            return Vec::new();
        }
        self.hay
            .iter()
            .enumerate()
            .filter(|(_, h)| words.iter().all(|w| h.contains(w.as_str())))
            .map(|(i, _)| i)
            .take(limit)
            .collect()
    }

    /// Groups (composer folders, other top folders) with their tunes, sorted by name.
    pub fn groups(&self) -> &[(String, Vec<usize>)] {
        &self.groups
    }
}

fn cmp_path(a: &str, b: &str) -> std::cmp::Ordering {
    a.to_lowercase().cmp(&b.to_lowercase()).then(a.cmp(b))
}

fn read_full(f: &mut std::fs::File, buf: &mut [u8]) -> usize {
    let mut n = 0;
    while n < buf.len() {
        match f.read(&mut buf[n..]) {
            Ok(0) | Err(_) => break,
            Ok(k) => n += k,
        }
    }
    n
}

fn walk(root: &Path, dir: &Path, out: &mut Vec<(String, PathBuf)>) -> Result<(), String> {
    let rd = std::fs::read_dir(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    for e in rd.flatten() {
        let p = e.path();
        let Ok(ft) = e.file_type() else { continue };
        if ft.is_dir() {
            walk(root, &p, out)?;
        } else if p
            .extension()
            .is_some_and(|x| x.to_string_lossy().eq_ignore_ascii_case("sid"))
        {
            let rel = p.strip_prefix(root).unwrap_or(&p);
            let rel: Vec<String> = rel
                .components()
                .map(|c| c.as_os_str().to_string_lossy().into_owned())
                .collect();
            out.push((format!("/{}", rel.join("/")), p));
        }
    }
    Ok(())
}

/// A playlist entry: a tune and a song (0 = all songs, from the start song).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub path: String,
    pub song: u16,
}

/// A playlist as text: one entry per line, `path` or `path#song`; `#` lines are
/// comments. Paths are library paths or absolute file paths.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Playlist {
    pub entries: Vec<Entry>,
}

impl Playlist {
    pub fn parse(text: &str) -> Playlist {
        let entries = text
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty() && !l.starts_with('#'))
            .map(|l| match l.rsplit_once('#') {
                Some((p, s)) if s.bytes().all(|c| c.is_ascii_digit()) && !s.is_empty() => Entry {
                    path: p.to_string(),
                    song: s.parse().unwrap_or(0),
                },
                _ => Entry {
                    path: l.to_string(),
                    song: 0,
                },
            })
            .collect();
        Playlist { entries }
    }

    pub fn to_text(&self) -> String {
        let mut s = String::from("# badline playlist: path or path#song\n");
        for e in &self.entries {
            if e.song == 0 {
                s += &format!("{}\n", e.path);
            } else {
                s += &format!("{}#{}\n", e.path, e.song);
            }
        }
        s
    }

    pub fn load(path: &Path) -> Playlist {
        std::fs::read_to_string(path)
            .map(|t| Playlist::parse(&t))
            .unwrap_or_default()
    }

    pub fn save(&self, path: &Path) -> Result<(), String> {
        if let Some(d) = path.parent() {
            std::fs::create_dir_all(d).map_err(|e| format!("{}: {e}", d.display()))?;
        }
        std::fs::write(path, self.to_text()).map_err(|e| format!("{}: {e}", path.display()))
    }
}

/// Where a downloaded HVSC lives: `<data>/hvsc` (the collection in `C64Music/`).
pub fn download_dir() -> PathBuf {
    crate::util::data_dir().join("hvsc")
}

/// The current HVSC version and the URL of its complete archive.
pub fn latest() -> Result<(u32, String), String> {
    let body = http_agent()
        .get(VERSION_API)
        .call()
        .map_err(|e| format!("{VERSION_API}: {e}"))?
        .body_mut()
        .read_to_string()
        .map_err(|e| format!("{VERSION_API}: {e}"))?;
    let v: serde_json::Value = serde_json::from_str(&body).map_err(|e| e.to_string())?;
    let version = v["version"].as_u64().ok_or("no version in the answer")? as u32;
    let url = v["complete"]["url"]
        .as_str()
        .ok_or("no download URL in the answer")?
        .to_string();
    Ok((version, url))
}

fn http_agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        .user_agent(format!("badline/{}", env!("CARGO_PKG_VERSION")))
        .build()
        .new_agent()
}

/// Progress of a download: what happens and how far (0..=1, `None` = unknown).
pub type Progress<'a> = &'a mut dyn FnMut(&str, Option<f64>) -> bool;

/// Download the complete HVSC into `dest` and unpack it there (`dest/C64Music`).
/// `progress` is called now and then; returning false cancels. Returns the version
/// and the collection folder.
pub fn download(dest: &Path, progress: Progress) -> Result<(u32, PathBuf), String> {
    progress("asking hvsc.c64.org for the current version", None);
    let (version, url) = latest()?;
    std::fs::create_dir_all(dest).map_err(|e| format!("{}: {e}", dest.display()))?;
    let archive = dest.join(format!("HVSC_{version}.7z"));
    // A complete archive from an earlier try (unpacking failed or was cancelled).
    if archive.is_file() {
        let root = unpack(&archive, dest, progress)?;
        let _ = std::fs::remove_file(&archive);
        return Ok((version, root));
    }
    let part = dest.join(format!("HVSC_{version}.7z.part"));
    let mut resp = http_agent()
        .get(&url)
        .call()
        .map_err(|e| format!("{url}: {e}"))?;
    let total = resp
        .headers()
        .get("content-length")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse::<u64>().ok());
    let mut body = resp.body_mut().with_config().limit(1 << 30).reader();
    let mut out = std::fs::File::create(&part).map_err(|e| format!("{}: {e}", part.display()))?;
    let mut buf = vec![0u8; 1 << 16];
    let mut got = 0u64;
    let mut last = 0u64;
    loop {
        let n = body.read(&mut buf).map_err(|e| format!("{url}: {e}"))?;
        if n == 0 {
            break;
        }
        std::io::Write::write_all(&mut out, &buf[..n])
            .map_err(|e| format!("{}: {e}", part.display()))?;
        got += n as u64;
        if got - last >= 1 << 20 {
            last = got;
            let msg = format!("downloading HVSC #{version}: {} MB", got >> 20);
            if !progress(&msg, total.map(|t| got as f64 / t as f64)) {
                drop(out);
                let _ = std::fs::remove_file(&part);
                return Err("cancelled".into());
            }
        }
    }
    drop(out);
    if total.is_some_and(|t| t != got) {
        let _ = std::fs::remove_file(&part);
        return Err(format!("download incomplete ({got} bytes)"));
    }
    std::fs::rename(&part, &archive).map_err(|e| format!("{}: {e}", archive.display()))?;
    let root = unpack(&archive, dest, progress)?;
    let _ = std::fs::remove_file(&archive);
    Ok((version, root))
}

/// Unpack a HVSC archive (7z or zip) into `dest`; returns `dest/C64Music`. Members
/// with `..` or absolute paths are skipped.
pub fn unpack(archive: &Path, dest: &Path, progress: Progress) -> Result<PathBuf, String> {
    let err = |e: &dyn std::fmt::Display| format!("{}: {e}", archive.display());
    let safe = |name: &str| -> Option<PathBuf> {
        let name = name.replace('\\', "/");
        let p = Path::new(&name);
        p.components()
            .all(|c| matches!(c, std::path::Component::Normal(_)))
            .then(|| dest.join(p))
    };
    let mut count = 0u32;
    let mut cancelled = false;
    let mut write = |name: &str, dir: bool, r: &mut dyn Read| -> Result<bool, String> {
        let Some(out) = safe(name) else {
            return Ok(true);
        };
        if dir {
            std::fs::create_dir_all(&out).map_err(|e| format!("{}: {e}", out.display()))?;
            return Ok(true);
        }
        if let Some(d) = out.parent() {
            std::fs::create_dir_all(d).map_err(|e| format!("{}: {e}", d.display()))?;
        }
        let mut f = std::fs::File::create(&out).map_err(|e| format!("{}: {e}", out.display()))?;
        std::io::copy(r, &mut f).map_err(|e| format!("{}: {e}", out.display()))?;
        count += 1;
        if count.is_multiple_of(500) && !progress(&format!("unpacking: {count} files"), None) {
            cancelled = true;
            return Ok(false);
        }
        Ok(true)
    };
    let is_7z = archive
        .extension()
        .is_some_and(|e| e.to_string_lossy().eq_ignore_ascii_case("7z"));
    if is_7z {
        let mut r = sevenz_rust2::ArchiveReader::open(archive, sevenz_rust2::Password::empty())
            .map_err(|e| err(&e))?;
        let mut failed = None;
        r.for_each_entries(|e, rd| match write(e.name(), e.is_directory(), rd) {
            Ok(go) => Ok(go),
            Err(m) => {
                failed = Some(m);
                Ok(false)
            }
        })
        .map_err(|e| err(&e))?;
        if let Some(m) = failed {
            return Err(m);
        }
    } else {
        let f = std::fs::File::open(archive).map_err(|e| err(&e))?;
        let mut z = zip::ZipArchive::new(f).map_err(|e| err(&e))?;
        for i in 0..z.len() {
            let mut e = z.by_index(i).map_err(|e| err(&e))?;
            let name = e.name().map_err(|e| err(&e))?.to_string();
            let dir = e.is_dir();
            if !write(&name, dir, &mut e)? {
                break;
            }
        }
    }
    if cancelled {
        return Err("cancelled".into());
    }
    let root = dest.join("C64Music");
    if !root.is_dir() {
        return Err(format!("{}: no C64Music folder inside", archive.display()));
    }
    Ok(root)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A PSID v2-v4 header with the given fields (+ 2 bytes of data).
    pub fn sid_file(name: &str, songs: u16, flags: u16, sid2: u8, version: u16) -> Vec<u8> {
        let mut h = vec![0u8; 0x7C];
        h[0..4].copy_from_slice(b"PSID");
        h[4..6].copy_from_slice(&version.to_be_bytes());
        h[6..8].copy_from_slice(&0x7Cu16.to_be_bytes());
        h[8..10].copy_from_slice(&0x1000u16.to_be_bytes());
        h[0x0E..0x10].copy_from_slice(&songs.to_be_bytes());
        h[0x10..0x12].copy_from_slice(&2u16.to_be_bytes());
        h[0x16..0x16 + name.len()].copy_from_slice(name.as_bytes());
        h[0x36..0x36 + 8].copy_from_slice(b"Composer");
        h[0x56..0x56 + 9].copy_from_slice(b"1987 Firm");
        h[0x76..0x78].copy_from_slice(&flags.to_be_bytes());
        h[0x7A] = sid2;
        h.extend_from_slice(&[0x60, 0x60]);
        h
    }

    #[test]
    fn headers_give_chip_clock_and_sid_count() {
        let t = parse_header("/a.sid", &sid_file("Tune", 3, 0b01_01 << 2, 0, 2)).unwrap();
        assert_eq!((t.name.as_str(), t.author.as_str()), ("Tune", "Composer"));
        assert_eq!((t.songs, t.start_song), (3, 2));
        assert_eq!((t.chip, t.clock, t.sids), (Chip::Mos6581, Clock::Pal, 1));
        let t = parse_header("/b.sid", &sid_file("x", 1, 0b10_10 << 2, 0x42, 3)).unwrap();
        assert_eq!((t.chip, t.clock, t.sids), (Chip::Mos8580, Clock::Ntsc, 2));
        // Odd or low second-SID addresses are not valid.
        let t = parse_header("/c.sid", &sid_file("x", 1, 0, 0x41, 3)).unwrap();
        assert_eq!(t.sids, 1);
        assert!(parse_header("/d.sid", b"PSID").is_none());
        assert!(parse_header("/e.sid", &[0u8; 0x80]).is_none());
    }

    #[test]
    fn lengths_parse_with_and_without_milliseconds() {
        assert_eq!(parse_length("3:57"), Some(237_000));
        assert_eq!(parse_length("4:33.108"), Some(273_108));
        assert_eq!(parse_length("0:01.5"), Some(1_500));
        assert_eq!(parse_length("12:00.05"), Some(720_050));
        assert_eq!(parse_length("1:60"), None);
        assert_eq!(parse_length("x"), None);
        assert_eq!(parse_length("1:02."), None);
    }

    #[test]
    fn songlengths_by_path_and_content() {
        let file = sid_file("Tune", 2, 0, 0, 2);
        let md5 = md5_hex(&file);
        let text = format!(
            "[Database]\n; /MUSICIANS/X/Xyz/Tune.sid\n{md5}=1:02 0:06.5\n; /DEMOS/a.sid\n\
             0123456789abcdef0123456789abcdef=0:56\n"
        );
        let db = Songlengths::parse(&text);
        assert_eq!(db.len(), 2);
        assert_eq!(
            db.by_path("/MUSICIANS/X/Xyz/Tune.sid"),
            Some(&[62_000, 6_500][..])
        );
        assert_eq!(db.by_content(&file), Some(&[62_000, 6_500][..]));
        assert_eq!(db.by_path("/DEMOS/a.sid"), Some(&[56_000][..]));
        // Known MD5 test vector.
        assert_eq!(md5_hex(b""), "d41d8cd98f00b204e9800998ecf8427e");
    }

    #[test]
    fn library_scans_groups_and_searches() {
        let dir = std::env::temp_dir().join(format!("badline-hvsc-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let put = |rel: &str, data: &[u8]| {
            let p = dir.join(rel);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, data).unwrap();
        };
        let commando = sid_file("Commando", 3, 0, 0, 2);
        put("MUSICIANS/H/Hubbard_Rob/Commando.sid", &commando);
        put(
            "MUSICIANS/G/Galway_Martin/Arkanoid.sid",
            &sid_file("Arkanoid", 1, 0, 0, 2),
        );
        put("GAMES/S-Z/Wizball.sid", &sid_file("Wizball", 1, 0, 0, 2));
        // Moved out of its HVSC place: found by content.
        let loose = sid_file("Loose", 1, 0, 0, 2);
        put("mine/Loose.sid", &loose);
        put("readme.txt", b"no tune");
        put(
            "DOCUMENTS/Songlengths.md5",
            format!(
                "[Database]\n; /MUSICIANS/H/Hubbard_Rob/Commando.sid\n{}=5:50 0:05 0:04\n\
                 ; /elsewhere/Loose.sid\n{}=1:00\n",
                md5_hex(&commando),
                md5_hex(&loose)
            )
            .as_bytes(),
        );
        let lib = Library::scan(&dir).unwrap();
        let paths: Vec<&str> = lib.tunes.iter().map(|t| t.path.as_str()).collect();
        assert_eq!(
            paths,
            [
                "/GAMES/S-Z/Wizball.sid",
                "/mine/Loose.sid",
                "/MUSICIANS/G/Galway_Martin/Arkanoid.sid",
                "/MUSICIANS/H/Hubbard_Rob/Commando.sid",
            ]
        );
        let c = lib.find("/MUSICIANS/H/Hubbard_Rob/Commando.sid").unwrap();
        assert_eq!(lib.tunes[c].length(1), Some(350_000));
        assert_eq!(lib.tunes[c].length(4), None);
        assert_eq!(lib.tunes[c].group_name(), "Hubbard Rob");
        let l = lib.find("/mine/Loose.sid").unwrap();
        assert_eq!(lib.tunes[l].length(1), Some(60_000));
        assert_eq!(lib.search("hubbard commando", 10), vec![c]);
        assert_eq!(lib.search("Hubbard_Rob", 10), vec![c]);
        assert_eq!(lib.search("1987 firm", 10).len(), 4);
        assert!(lib.search("  ", 10).is_empty());
        let groups: Vec<String> = lib.groups().iter().map(|g| g.0.clone()).collect();
        assert_eq!(groups, ["Galway_Martin", "GAMES", "Hubbard_Rob", "mine"]);
        assert_eq!(find_root(&dir), Some(dir.clone()));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn playlist_round_trip() {
        let p = Playlist::parse("# list\n/A/b.sid\n/A/c.sid#3\n\n/home/user/x#y.sid\n");
        assert_eq!(p.entries.len(), 3);
        assert_eq!(p.entries[1].song, 3);
        assert_eq!(p.entries[2].path, "/home/user/x#y.sid");
        assert_eq!(Playlist::parse(&p.to_text()), p);
    }

    #[test]
    fn unpack_skips_escaping_paths() {
        let dir = std::env::temp_dir().join(format!("badline-hvsc-unpack-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let zp = dir.join("h.zip");
        {
            let mut w = zip::ZipWriter::new(std::fs::File::create(&zp).unwrap());
            let o = zip::write::SimpleFileOptions::default();
            for (n, d) in [
                ("C64Music/DOCUMENTS/Songlengths.md5", &b"[Database]\n"[..]),
                ("C64Music/GAMES/a.sid", &sid_file("A", 1, 0, 0, 2)[..]),
                ("../evil.sid", &b"x"[..]),
            ] {
                w.start_file(n, o).unwrap();
                std::io::Write::write_all(&mut w, d).unwrap();
            }
            w.finish().unwrap();
        }
        let out = dir.join("out");
        let root = unpack(&zp, &out, &mut |_, _| true).unwrap();
        assert!(root.join("GAMES/a.sid").is_file());
        assert!(!dir.join("evil.sid").exists());
        let lib = Library::scan(&root).unwrap();
        assert_eq!(lib.tunes.len(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
