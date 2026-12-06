//! Disk sets (#74): the images of one program that spans several disks or sides
//! (`game (disk 1).d64`, `game_side_b.d64`, `game-s2.g64`, or an `.m3u` list), and
//! the automatic disk change: when the screen asks for another disk or side of the
//! set ("INSERT DISK 2", "TURN DISK OVER", "BITTE SEITE B EINLEGEN") it is put in.
//! Pure – the GUI emulation thread and the tests feed it screen text.

use std::path::{Path, PathBuf};

/// Disk image extensions a set can consist of.
pub const DISK_EXT: [&str; 6] = ["d64", "g64", "p64", "scp", "nib", "nbz"];

fn is_disk(p: &Path) -> bool {
    p.extension()
        .is_some_and(|e| DISK_EXT.contains(&e.to_string_lossy().to_ascii_lowercase().as_str()))
}

/// Number words and side letters → 0-based index.
fn index_of(tok: &str) -> Option<usize> {
    let t = tok.trim_matches(|c: char| !c.is_ascii_alphanumeric());
    match t {
        "1" | "A" | "ONE" | "I" | "EINS" => Some(0),
        "2" | "B" | "TWO" | "II" | "ZWEI" => Some(1),
        "3" | "C" | "THREE" | "III" | "DREI" => Some(2),
        "4" | "D" | "FOUR" | "IV" | "VIER" => Some(3),
        _ if t.len() == 1 && t.as_bytes()[0].is_ascii_digit() && t != "0" => {
            Some(t.as_bytes()[0] as usize - b'1' as usize)
        }
        _ => None,
    }
}

/// Split a file stem into (stem without the disk marker, 0-based index), e.g.
/// `Last Ninja (Disk 2)` → (`last ninja`, 1), `elite_s1` → (`elite`, 0),
/// `game-side-b` → (`game`, 1). `None` without a marker.
pub fn marker(stem: &str) -> Option<(String, usize)> {
    let low = stem.to_ascii_lowercase();
    // Words, keeping their byte positions.
    let words: Vec<(usize, &str)> = low
        .match_indices(|c: char| c.is_ascii_alphanumeric())
        .fold(Vec::<(usize, usize)>::new(), |mut v, (i, _)| {
            match v.last_mut() {
                Some(last) if last.1 == i => last.1 = i + 1,
                _ => v.push((i, i + 1)),
            }
            v
        })
        .into_iter()
        .map(|(a, b)| (a, &low[a..b]))
        .collect();
    let cut = |at: usize| -> String {
        low[..at]
            .trim_end_matches(|c: char| !c.is_ascii_alphanumeric())
            .to_string()
    };
    // Look from the end: markers sit at the end of the name.
    for k in (0..words.len()).rev() {
        let (pos, w) = words[k];
        // "disk 2", "side b", "disk2", "s2", "d1".
        for key in ["disk", "side", "disc", "seite", "diskette", "s", "d"] {
            if let Some(rest) = w.strip_prefix(key) {
                if !rest.is_empty() && (key.len() > 1 || rest.bytes().all(|b| b.is_ascii_digit())) {
                    if let Some(i) = index_of(&rest.to_ascii_uppercase()) {
                        return Some((cut(pos), i));
                    }
                } else if rest.is_empty()
                    && key.len() > 1
                    && let Some(&(_, next)) = words.get(k + 1)
                    && let Some(i) = index_of(&next.to_ascii_uppercase())
                {
                    return Some((cut(pos), i));
                }
            }
        }
    }
    // A bare trailing letter or digit after a separator: `game_a`, `game-2`.
    if let Some(&(pos, w)) = words.last()
        && words.len() > 1
        && w.len() == 1
        && pos > 0
        && let Some(i) = index_of(&w.to_ascii_uppercase())
    {
        return Some((cut(pos), i));
    }
    None
}

/// The set `path` belongs to, in disk order (`path` alone when it has no siblings).
/// An `.m3u` lists its images one per line (relative to the list).
pub fn discover(path: &Path) -> Vec<PathBuf> {
    if path
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("m3u"))
    {
        let dir = path.parent().unwrap_or(Path::new("."));
        return std::fs::read_to_string(path)
            .map(|t| {
                t.lines()
                    .map(str::trim)
                    .filter(|l| !l.is_empty() && !l.starts_with('#'))
                    .map(|l| dir.join(l))
                    .filter(|p| is_disk(p))
                    .collect()
            })
            .unwrap_or_default();
    }
    let alone = vec![path.to_path_buf()];
    let Some((base, _)) = path.file_stem().and_then(|s| marker(&s.to_string_lossy())) else {
        return alone;
    };
    let Ok(rd) = std::fs::read_dir(path.parent().unwrap_or(Path::new("."))) else {
        return alone;
    };
    let mut set: Vec<(usize, PathBuf)> = rd
        .flatten()
        .map(|e| e.path())
        .filter(|p| is_disk(p))
        .filter_map(|p| {
            let (b, i) = marker(&p.file_stem()?.to_string_lossy())?;
            (b == base).then_some((i, p))
        })
        .collect();
    set.sort();
    set.dedup_by_key(|e| e.0);
    if set.len() < 2 {
        return alone;
    }
    set.into_iter().map(|e| e.1).collect()
}

/// Which disk of a set of `count` the screen asks for, if any (`current` = the one
/// in the drive). Needs a request word (INSERT, TURN, FLIP, PLEASE, EINLEGEN …) and
/// a disk/side reference on the screen; "turn/flip the disk" without a number
/// means the next one.
pub fn wanted(lines: &[String], current: usize, count: usize) -> Option<usize> {
    if count < 2 {
        return None;
    }
    let text = lines.join(" ").to_ascii_uppercase();
    let words: Vec<&str> = text
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|w| !w.is_empty())
        .collect();
    let has = |w: &[&str]| words.iter().any(|x| w.contains(x));
    let request = has(&[
        "INSERT", "TURN", "FLIP", "PLEASE", "PUT", "PLACE", "EINLEGEN", "LEGEN", "WENDEN",
        "UMDREHEN", "BITTE",
    ]);
    if !request {
        return None;
    }
    let disk_word = |w: &str| {
        matches!(
            w,
            "DISK" | "SIDE" | "DISC" | "DISKETTE" | "SEITE" | "DISKSEITE"
        )
    };
    // "DISK 2", "SIDE B", "DISK TWO", also glued "DISK2"/"SIDE2".
    for (k, w) in words.iter().enumerate() {
        let n = if disk_word(w) {
            words.get(k + 1).and_then(|n| index_of(n))
        } else {
            ["DISK", "SIDE", "SEITE"]
                .iter()
                .find_map(|p| w.strip_prefix(p))
                .filter(|r| r.len() == 1)
                .and_then(index_of)
        };
        if let Some(i) = n
            && i < count
            && i != current
        {
            return Some(i);
        }
    }
    let flip = has(&["TURN", "FLIP", "WENDEN", "UMDREHEN"])
        && words.iter().any(|w| disk_word(w))
        && !words
            .iter()
            .any(|w| index_of(w).is_some() && w.len() == 1 && w.as_bytes()[0].is_ascii_digit());
    (flip && current + 1 < count).then_some(current + 1)
}

/// Debounces [`wanted`]: the same answer twice in a row (the screen stays) before a
/// change, and only once per request.
#[derive(Default, Debug)]
pub struct Watcher {
    last: Option<usize>,
    done: Option<usize>,
    /// Screen at the user's own disk change: no automatic change while it stays.
    muted: Option<Vec<String>>,
}

impl Watcher {
    /// The user changed the disk by hand: leave it alone until the screen changes.
    pub fn mute(&mut self, lines: &[String]) {
        self.muted = Some(lines.to_vec());
    }

    pub fn check(&mut self, lines: &[String], current: usize, count: usize) -> Option<usize> {
        if let Some(m) = &self.muted {
            if m.as_slice() == lines {
                return None;
            }
            self.muted = None;
        }
        let w = wanted(lines, current, count);
        let stable = w.is_some() && w == self.last;
        self.last = w;
        if w.is_none() {
            self.done = None;
        }
        if stable && self.done != w {
            self.done = w;
            return w;
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines(s: &str) -> Vec<String> {
        s.lines().map(str::to_string).collect()
    }

    #[test]
    fn markers_in_file_names() {
        let m = |s| marker(s);
        assert_eq!(m("Last Ninja (Disk 2)"), Some(("last ninja".into(), 1)));
        assert_eq!(
            m("Last Ninja (Disk 1 of 2)"),
            Some(("last ninja".into(), 0))
        );
        assert_eq!(m("elite_s1"), Some(("elite".into(), 0)));
        assert_eq!(m("game-side-b"), Some(("game".into(), 1)));
        assert_eq!(m("game_sideB"), Some(("game".into(), 1)));
        assert_eq!(m("Bards Tale_disk2"), Some(("bards tale".into(), 1)));
        assert_eq!(m("demo_a"), Some(("demo".into(), 0)));
        assert_eq!(m("turrican_ii_s1rainbow_arts_1991"), None);
        assert_eq!(m("hessian"), None);
        assert_eq!(m("1000000M"), None);
    }

    #[test]
    fn discover_groups_siblings() {
        let dir = std::env::temp_dir().join(format!("badline-diskset-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        for f in [
            "Game (Disk 2).d64",
            "Game (Disk 1).d64",
            "Other (Disk 1).d64",
            "Game.txt",
        ] {
            std::fs::write(dir.join(f), b"").unwrap();
        }
        let set = discover(&dir.join("Game (Disk 2).d64"));
        let names: Vec<_> = set
            .iter()
            .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, ["Game (Disk 1).d64", "Game (Disk 2).d64"]);
        assert_eq!(discover(&dir.join("Other (Disk 1).d64")).len(), 1);
        std::fs::write(
            dir.join("set.m3u"),
            "# list\nOther (Disk 1).d64\nGame (Disk 2).d64\n",
        )
        .unwrap();
        assert_eq!(discover(&dir.join("set.m3u")).len(), 2);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn screen_requests() {
        let w = |s: &str, cur| wanted(&lines(s), cur, 2);
        assert_eq!(w("PLEASE INSERT DISK 2\nAND PRESS FIRE", 0), Some(1));
        assert_eq!(w("INSERT SIDE B", 0), Some(1));
        assert_eq!(w("TURN DISK OVER AND PRESS SPACE", 0), Some(1));
        assert_eq!(w("BITTE SEITE 2 EINLEGEN", 0), Some(1));
        assert_eq!(w("INSERT DISK TWO", 0), Some(1));
        assert_eq!(w("INSERT DISK 1", 1), Some(0));
        // Already in, no request word, out of range, plain title text.
        assert_eq!(w("INSERT DISK 2", 1), None);
        assert_eq!(w("LOADING DISK 2", 0), None);
        assert_eq!(wanted(&lines("INSERT DISK 3"), 0, 2), None);
        assert_eq!(w("PRESS FIRE TO PLAY", 0), None);
        assert_eq!(w("TURN DISK OVER", 1), None);
        assert_eq!(wanted(&lines("INSERT DISK 2"), 0, 1), None);
    }

    #[test]
    fn watcher_debounces() {
        let mut wt = Watcher::default();
        let ask = lines("INSERT DISK 2");
        assert_eq!(wt.check(&ask, 0, 2), None);
        assert_eq!(wt.check(&ask, 0, 2), Some(1));
        // Same request still on screen (drive still has disk 1 until the timed
        // insert completes): only once.
        assert_eq!(wt.check(&ask, 0, 2), None);
        assert_eq!(wt.check(&lines(""), 1, 2), None);
        assert_eq!(wt.check(&lines("INSERT DISK 1"), 1, 2), None);
        assert_eq!(wt.check(&lines("INSERT DISK 1"), 1, 2), Some(0));
        // Changed back by hand while the request still shows: left alone.
        wt.mute(&ask);
        assert_eq!(wt.check(&ask, 0, 2), None);
        assert_eq!(wt.check(&ask, 0, 2), None);
        let again = lines("INSERT DISK 2\nNOW");
        assert_eq!(wt.check(&again, 0, 2), None);
        assert_eq!(wt.check(&again, 0, 2), Some(1));
    }
}
