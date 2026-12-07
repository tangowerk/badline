//! A medium's identity for #132 (no title database): a fingerprint that keys the
//! settings badline remembers per medium, a display name from local sources and the
//! PAL/NTSC hints its names carry. Pure – the GUI feeds it file names and bytes.
//!
//! The fingerprint follows the program, not the container: for disk images it is the
//! content of the first PRG in the directory, so a disk the game saved a highscore to
//! (BAM, other sectors) or the same disk as G64/NIB keeps it.

use badline_core::media::Disk;
use badline_core::media::crt::Crt;
use badline_core::media::t64::T64;
use badline_core::media::tap::Tap;
use badline_core::vdrive::fs::Image;
use sha2::{Digest, Sha256};

/// Video standard a name asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Video {
    Pal,
    Ntsc,
}

/// What badline knows about a medium without running it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Medium {
    /// 16 hex digits; stable for the same program.
    pub fingerprint: String,
    pub name: String,
    /// From tags in the file name, disk title, directory or CRT name.
    pub video: Option<Video>,
}

fn hash(parts: &[&[u8]]) -> String {
    let mut h = Sha256::new();
    for p in parts {
        h.update((p.len() as u64).to_le_bytes());
        h.update(p);
    }
    h.finalize()[..8]
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// PETSCII name bytes → readable text ($A0 padding and shifted letters handled).
pub fn petscii_name(raw: &[u8]) -> String {
    let s: String = raw
        .iter()
        .take_while(|&&b| b != 0xA0 && b != 0)
        .map(|&b| match b {
            0x41..=0x5A => b as char,
            0xC1..=0xDA => (b - 0x80) as char,
            0x20..=0x40 | 0x5B..=0x5F => b as char,
            _ => ' ',
        })
        .collect();
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Disk image (any format `Disk::from_image` reads) → (first PRG's content, disk
/// title, all file names).
fn disk_parts(data: &[u8]) -> Option<(Option<Vec<u8>>, String, Vec<String>)> {
    let d64 = Disk::from_image(data).ok()?.to_image("d64").ok()?;
    let img = Image::from_d64(&d64).ok()?;
    let entries = img.entries();
    let title = petscii_name(&img.header()[..16]);
    let names = entries.iter().map(|e| petscii_name(&e.name)).collect();
    let first = entries
        .iter()
        .find(|e| e.ftype() == 2 && e.closed())
        .and_then(|e| img.read_chain(e.first).ok());
    Some((first, title, names))
}

/// Identify a medium from its file name (`x.d64`, also inside archives) and bytes;
/// `entry` picks a T64 entry.
pub fn identify(file_name: &str, data: &[u8], entry: Option<usize>) -> Medium {
    let (stem, ext) = match file_name.rsplit_once('.') {
        Some((s, e)) => (s, e.to_ascii_lowercase()),
        None => (file_name, String::new()),
    };
    let stem = stem.rsplit(['/', '\\']).next().unwrap_or(stem);
    let (clean, mut video) = clean_stem(stem);
    let mut fallback: Vec<String> = Vec::new();
    let mut hints: Vec<String> = Vec::new();
    let fingerprint = match ext.as_str() {
        "d64" | "g64" | "p64" | "scp" | "nib" | "nbz" => match disk_parts(data) {
            Some((first, title, names)) => {
                fallback.push(title.clone());
                fallback.extend(names.iter().take(1).cloned());
                hints.push(title);
                hints.extend(names);
                match first {
                    Some(p) => hash(&[b"prg", &p]),
                    None => hash(&[b"file", data]),
                }
            }
            None => hash(&[b"file", data]),
        },
        "crt" => match Crt::parse(data) {
            Ok(c) => {
                fallback.push(c.name.clone());
                hints.push(c.name.clone());
                let mut parts: Vec<&[u8]> = vec![b"crt"];
                parts.extend(c.chips.iter().map(|ch| &ch.data[..]));
                hash(&parts)
            }
            Err(_) => hash(&[b"file", data]),
        },
        "t64" => match T64::parse(data) {
            Ok(t) => {
                let e = t.entries.get(entry.unwrap_or(0));
                if let Some(e) = e {
                    fallback.push(e.display_name());
                    hints.push(e.display_name());
                }
                fallback.push(t.name.clone());
                match e {
                    Some(e) => hash(&[b"prg", &e.to_prg()[2..]]),
                    None => hash(&[b"file", data]),
                }
            }
            Err(_) => hash(&[b"file", data]),
        },
        "tap" => match Tap::parse(data) {
            Ok(t) => {
                // Header byte: 0 = PAL, 1/2 = NTSC (version 2 images; 0 elsewhere).
                if matches!(t.video, 1 | 2) {
                    video = video.or(Some(Video::Ntsc));
                }
                let p: Vec<u8> = t.pulses.iter().flat_map(|p| p.to_le_bytes()).collect();
                hash(&[b"tap", &p])
            }
            Err(_) => hash(&[b"file", data]),
        },
        // PRG: the program without its load address' container quirks – the bytes.
        "prg" => hash(&[b"prg", data.get(2..).unwrap_or(data)]),
        _ => hash(&[b"file", data]),
    };
    if video.is_none() {
        video = hints.iter().find_map(|h| tag_video(h));
    }
    let name = if meaningless(&clean) {
        fallback
            .into_iter()
            .map(|n| clean_stem(&n).0)
            .find(|n| !meaningless(n))
            .unwrap_or(clean)
    } else {
        clean
    };
    Medium {
        fingerprint,
        name,
        video,
    }
}

/// A video tag as a word of `s`.
pub fn tag_video(s: &str) -> Option<Video> {
    let up = s.to_ascii_uppercase();
    let words = up.split(|c: char| !c.is_ascii_alphanumeric());
    let mut v = None;
    for w in words {
        match w {
            "NTSC" => return Some(Video::Ntsc),
            "PAL" => v = Some(Video::Pal),
            _ => {}
        }
    }
    v
}

/// File stem without tags (`[cr TRIAD]`, `(1987)(Ocean)`), disk markers and
/// separators; plus the video tag found in it.
pub fn clean_stem(stem: &str) -> (String, Option<Video>) {
    let mut out = String::new();
    let mut video = None;
    let mut depth = 0usize;
    let mut group = String::new();
    for c in stem.chars() {
        match c {
            '(' | '[' | '{' => {
                depth += 1;
                if depth == 1 {
                    group.clear();
                    continue;
                }
            }
            ')' | ']' | '}' if depth > 0 => {
                depth -= 1;
                if depth == 0 {
                    video = video.or(tag_video(&group));
                    out.push(' ');
                    continue;
                }
            }
            _ => {}
        }
        if depth > 0 {
            group.push(c);
        } else {
            out.push(if c == '_' { ' ' } else { c });
        }
    }
    video = video.or(tag_video(&out));
    // Video words outside brackets are tags too ("Game NTSC").
    let words: Vec<&str> = out
        .split_whitespace()
        .filter(|w| !matches!(w.to_ascii_uppercase().as_str(), "NTSC" | "PAL"))
        .collect();
    let joined = words.join(" ");
    if let Some((base, _)) = crate::diskset::marker(&joined)
        && !base.is_empty()
        && joined.to_ascii_lowercase().starts_with(&base)
    {
        return (tidy(&joined[..base.len()]), video);
    }
    (tidy(&joined), video)
}

fn tidy(s: &str) -> String {
    s.trim_matches(|c: char| c.is_whitespace() || matches!(c, '-' | '.' | ',' | '+'))
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// Names that say nothing about the program.
fn meaningless(n: &str) -> bool {
    let low = n.to_ascii_lowercase();
    let alnum: String = low.chars().filter(|c| c.is_ascii_alphanumeric()).collect();
    alnum.len() < 2
        || alnum.chars().all(|c| c.is_ascii_digit())
        || [
            "disk",
            "disc",
            "side",
            "image",
            "game",
            "untitled",
            "noname",
            "empty",
            "tape",
            "cart",
            "cartridge",
            "prg",
            "file",
            "d64",
            "t64",
            "tap",
            "crt",
            "default",
            "boot",
        ]
        .iter()
        .any(|w| {
            alnum == *w
                || alnum.strip_prefix(w).is_some_and(|r| {
                    r.chars().all(|c| c.is_ascii_digit()) || matches!(r, "a" | "b" | "c" | "d")
                })
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stems_lose_tags_and_markers() {
        assert_eq!(
            clean_stem("Turrican (1990)(Rainbow Arts)[cr TRIAD]").0,
            "Turrican"
        );
        assert_eq!(clean_stem("Last_Ninja_(Disk_2)").0, "Last Ninja");
        assert_eq!(clean_stem("elite_s1").0, "elite");
        assert_eq!(clean_stem("Bruce Lee").0, "Bruce Lee");
        assert_eq!(
            clean_stem("Wizball (NTSC)"),
            ("Wizball".into(), Some(Video::Ntsc))
        );
        assert_eq!(
            clean_stem("Paradroid NTSC fix"),
            ("Paradroid fix".into(), Some(Video::Ntsc))
        );
        assert_eq!(clean_stem("Pitstop II [PAL]").1, Some(Video::Pal));
        assert_eq!(clean_stem("Palace").1, None);
    }

    #[test]
    fn meaningless_names() {
        for n in [
            "disk1", "Disk", "side a", "image", "1", "x", "game2", "SIDEB",
        ] {
            assert!(meaningless(n), "{n}");
        }
        for n in ["Elite", "Uridium", "Boulder Dash", "IK+"] {
            assert!(!meaningless(n), "{n}");
        }
    }

    fn disk(name: &str, files: &[(&str, &[u8])]) -> Vec<u8> {
        badline_core::media::d64::build(name, b"AB", files).unwrap()
    }

    #[test]
    fn disk_fingerprint_follows_the_first_program() {
        let a = disk("GAMES", &[("BOOT", &[1, 8, 1, 2, 3]), ("DATA", &[4, 5])]);
        // Same program, other disk title, ID and an extra (highscore) file.
        let b = badline_core::media::d64::build(
            "HISCORES",
            b"ZZ",
            &[("BOOT", &[1, 8, 1, 2, 3]), ("DATA", &[4, 5]), ("HI", &[9])],
        )
        .unwrap();
        let c = disk("GAMES", &[("BOOT", &[1, 8, 1, 2, 4])]);
        let fa = identify("x.d64", &a, None).fingerprint;
        assert_eq!(fa, identify("y.d64", &b, None).fingerprint);
        assert_ne!(fa, identify("x.d64", &c, None).fingerprint);
        assert_eq!(fa.len(), 16);
    }

    #[test]
    fn disk_name_falls_back_to_the_title() {
        let a = disk("BOULDER DASH", &[("BD", &[1, 8, 1])]);
        assert_eq!(identify("disk1.d64", &a, None).name, "BOULDER DASH");
        assert_eq!(
            identify("Boulder Dash (1984).d64", &a, None).name,
            "Boulder Dash"
        );
        let n = disk("NTSC VERSION", &[("GAME", &[1, 8, 1])]);
        assert_eq!(identify("game.d64", &n, None).video, Some(Video::Ntsc));
    }

    #[test]
    fn prg_and_unknown_files() {
        let p = [1u8, 8, 0xA9, 0];
        let a = identify("a.prg", &p, None);
        assert_eq!(a.fingerprint, identify("b.PRG", &p, None).fingerprint);
        assert_eq!(a.name, "a");
        assert_ne!(identify("x.d64", b"junk", None).fingerprint, "");
    }
}
