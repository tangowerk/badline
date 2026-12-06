//! Tester feedback (until 1.0): topics the tester writes down (with a picture of
//! the C64 screen), crash reports from a panic hook, and one ZIP that bundles them
//! with a system report for the tester to send. Nothing leaves the machine by
//! itself.
//!
//! Files in `<data dir>/feedback/`: `topics.toml`, `<id>.png` per topic picture,
//! `crash-<unix secs>.txt` per crash.

use std::io::Write as _;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// Tester mode: every version before 1.0.
pub fn tester_mode() -> bool {
    crate::update::CURRENT.starts_with("0.")
}

/// One thing the tester noticed.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Topic {
    /// Unix milliseconds of its creation (also the picture's file name).
    pub id: u64,
    pub title: String,
    pub happened: String,
    pub expected: String,
    /// Program or medium running when the topic was made.
    pub program: String,
    /// A picture of the C64 screen is attached (`<id>.png`).
    pub picture: bool,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
struct File {
    topics: Vec<Topic>,
}

/// The topics on disk.
#[derive(Clone, Debug)]
pub struct Store {
    pub dir: PathBuf,
    pub topics: Vec<Topic>,
}

pub fn dir() -> PathBuf {
    super::config::data_dir().join("feedback")
}

impl Store {
    pub fn load(dir: &Path) -> Store {
        let topics = std::fs::read_to_string(dir.join("topics.toml"))
            .ok()
            .and_then(|s| toml::from_str::<File>(&s).ok())
            .map(|f| f.topics)
            .unwrap_or_default();
        Store {
            dir: dir.to_path_buf(),
            topics,
        }
    }

    pub fn save(&self) -> Result<(), String> {
        std::fs::create_dir_all(&self.dir).map_err(|e| format!("{}: {e}", self.dir.display()))?;
        let s = toml::to_string(&File {
            topics: self.topics.clone(),
        })
        .map_err(|e| e.to_string())?;
        let p = self.dir.join("topics.toml");
        std::fs::write(&p, s).map_err(|e| format!("{}: {e}", p.display()))
    }

    pub fn picture_path(&self, id: u64) -> PathBuf {
        self.dir.join(format!("{id}.png"))
    }

    /// New topic at the end; returns its index.
    pub fn add(&mut self, id: u64, program: String) -> usize {
        self.topics.push(Topic {
            id,
            program,
            ..Topic::default()
        });
        self.topics.len() - 1
    }

    pub fn remove(&mut self, i: usize) {
        if i < self.topics.len() {
            let t = self.topics.remove(i);
            let _ = std::fs::remove_file(self.picture_path(t.id));
        }
    }

    /// Crash reports waiting (oldest first).
    pub fn crashes(&self) -> Vec<PathBuf> {
        let mut v: Vec<PathBuf> = std::fs::read_dir(&self.dir)
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.starts_with("crash-") && n.ends_with(".txt"))
            })
            .collect();
        v.sort();
        v
    }

    /// Everything gone (after the package was sent).
    pub fn clear(&mut self) {
        for t in std::mem::take(&mut self.topics) {
            let _ = std::fs::remove_file(self.picture_path(t.id));
        }
        for c in self.crashes() {
            let _ = std::fs::remove_file(c);
        }
        let _ = self.save();
    }
}

/// Write crash reports for panics (any thread) into the feedback folder, then
/// run the default hook.
pub fn install_panic_hook() {
    let prev = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let secs = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        let thread = std::thread::current()
            .name()
            .unwrap_or("unnamed")
            .to_string();
        let text = format!(
            "badline {} ({} {})\nthread: {thread}\n{info}\n\nbacktrace:\n{}\n",
            crate::update::CURRENT,
            std::env::consts::OS,
            std::env::consts::ARCH,
            std::backtrace::Backtrace::force_capture()
        );
        let d = dir();
        let _ = std::fs::create_dir_all(&d);
        let _ = std::fs::write(d.join(format!("crash-{secs}.txt")), text);
        prev(info);
    }));
}

/// The topics as readable text.
pub fn topics_text(topics: &[Topic]) -> String {
    let mut s = String::new();
    if topics.is_empty() {
        s.push_str("(no topics)\n");
    }
    for (i, t) in topics.iter().enumerate() {
        s.push_str(&format!(
            "{}. {}\n",
            i + 1,
            if t.title.is_empty() {
                "(no title)"
            } else {
                &t.title
            }
        ));
        if !t.program.is_empty() {
            s.push_str(&format!("   program:  {}\n", t.program));
        }
        s.push_str(&format!("   happened: {}\n", t.happened));
        s.push_str(&format!("   expected: {}\n", t.expected));
        if t.picture {
            s.push_str(&format!("   picture:  topic-{}.png\n", i + 1));
        }
        s.push('\n');
    }
    s
}

/// Config without paths and the phone book (private data).
pub fn anonymised_config(cfg: &super::config::Config) -> String {
    let mut c = cfg.clone();
    c.recent.clear();
    c.last_dir = None;
    c.roms = c.roms.as_ref().map(|_| PathBuf::from("<set>"));
    c.modem.phonebook.clear();
    c.video.screenshot_dir = c
        .video
        .screenshot_dir
        .as_ref()
        .map(|_| PathBuf::from("<set>"));
    toml::to_string(&c).unwrap_or_else(|e| format!("(config not serialisable: {e})"))
}

/// Write `badline-feedback-<date>-<time>.zip` into `out`: `README.txt`,
/// `topics.txt`, the topic pictures, `system.txt`, `config.toml`, the crash
/// reports and `extra` files (display report). Returns its path.
pub fn package(
    out: &Path,
    store: &Store,
    system: &str,
    config: &str,
    extra: &[(String, Vec<u8>)],
    unix_secs: u64,
) -> Result<PathBuf, String> {
    std::fs::create_dir_all(out).map_err(|e| format!("{}: {e}", out.display()))?;
    let (date, time) = super::report::utc(unix_secs);
    let path = out.join(format!(
        "badline-feedback-{}-{}.zip",
        date.replace('-', ""),
        time.replace(':', "")
    ));
    let file = std::fs::File::create(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut z = zip::ZipWriter::new(file);
    let opts = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated);
    let mut files: Vec<(String, Vec<u8>)> = vec![
        (
            "README.txt".into(),
            format!(
                "badline {} tester feedback, {date} {time} UTC.\n\
                 topics.txt = what the tester noted, system.txt = machine and \
                 settings, config.toml = settings without paths, crash-*.txt = \
                 crash reports, display/ = display measurements.\n",
                crate::update::CURRENT
            )
            .into_bytes(),
        ),
        ("topics.txt".into(), topics_text(&store.topics).into_bytes()),
        ("system.txt".into(), system.as_bytes().to_vec()),
        ("config.toml".into(), config.as_bytes().to_vec()),
    ];
    for (i, t) in store.topics.iter().enumerate() {
        if t.picture
            && let Ok(b) = std::fs::read(store.picture_path(t.id))
        {
            files.push((format!("topic-{}.png", i + 1), b));
        }
    }
    for c in store.crashes() {
        if let (Some(n), Ok(b)) = (c.file_name(), std::fs::read(&c)) {
            files.push((n.to_string_lossy().into_owned(), b));
        }
    }
    files.extend(
        extra
            .iter()
            .map(|(n, b)| (format!("display/{n}"), b.clone())),
    );
    for (n, b) in files {
        z.start_file(n, opts).map_err(|e| e.to_string())?;
        z.write_all(&b).map_err(|e| e.to_string())?;
    }
    z.finish().map_err(|e| e.to_string())?;
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn package_has_topics_pictures_crashes_and_no_paths() {
        let base = std::env::temp_dir().join(format!("bl-fb-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let mut s = Store::load(&base.join("fb"));
        let i = s.add(42, "giana.d64".into());
        s.topics[i].title = "Sound stutters".into();
        s.topics[i].picture = true;
        s.save().unwrap();
        std::fs::write(s.picture_path(42), b"png").unwrap();
        std::fs::write(s.dir.join("crash-100.txt"), b"panic").unwrap();
        let s = Store::load(&s.dir);
        assert_eq!(s.topics[0].title, "Sound stutters");

        let mut cfg = super::super::config::Config::default();
        cfg.recent.push(PathBuf::from("/home/someone/secret.d64"));
        let conf = anonymised_config(&cfg);
        assert!(!conf.contains("someone"));

        let p = package(
            &base.join("out"),
            &s,
            "sys",
            &conf,
            &[("summary.txt".into(), b"d".to_vec())],
            0,
        )
        .unwrap();
        let mut z = zip::ZipArchive::new(std::fs::File::open(&p).unwrap()).unwrap();
        let names: Vec<String> = (0..z.len())
            .map(|i| z.by_index(i).unwrap().name().unwrap().to_string())
            .collect();
        for n in [
            "README.txt",
            "topics.txt",
            "system.txt",
            "config.toml",
            "topic-1.png",
            "crash-100.txt",
            "display/summary.txt",
        ] {
            assert!(names.iter().any(|x| x == n), "{n} in {names:?}");
        }
        let mut s = Store::load(&s.dir);
        s.clear();
        assert!(s.topics.is_empty() && s.crashes().is_empty());
        assert!(!s.picture_path(42).exists());
        let _ = std::fs::remove_dir_all(&base);
    }
}
