//! Updater (#129, M21): asks GitHub for the newest release – only when the user
//! asks (button / `badline update`), never by itself –, downloads the archive for
//! this platform, checks it against the release's `SHA256SUMS.txt` and replaces
//! the own binary when it lives in a place badline owns (not a package manager's).
//!
//! Every release counts, pre-releases included (all versions are v0.x so far).

use std::cmp::Ordering;
use std::io::Read;
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

/// GitHub repository of the releases.
pub const REPO: &str = "tangowerk/badline";
/// The running version.
pub const CURRENT: &str = env!("CARGO_PKG_VERSION");
/// Largest download accepted (the archives are ~10 MB).
const MAX_DOWNLOAD: u64 = 200 << 20;

/// Release target of this build (the names `release.yml` builds), if it has one.
pub fn target() -> Option<&'static str> {
    let t = match (std::env::consts::OS, std::env::consts::ARCH) {
        ("linux", "x86_64") => "x86_64-unknown-linux-gnu",
        ("linux", "aarch64") => "aarch64-unknown-linux-gnu",
        ("windows", "x86_64") => "x86_64-pc-windows-msvc",
        ("windows", "aarch64") => "aarch64-pc-windows-msvc",
        ("macos", "x86_64") => "x86_64-apple-darwin",
        ("macos", "aarch64") => "aarch64-apple-darwin",
        _ => return None,
    };
    Some(t)
}

/// `MAJOR.MINOR.PATCH[-PRE]` (a leading `v` is allowed).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Version {
    pub nums: [u64; 3],
    pub pre: Option<String>,
}

impl Version {
    pub fn parse(s: &str) -> Option<Version> {
        let s = s.trim().trim_start_matches('v');
        let s = s.split('+').next()?;
        let (core, pre) = match s.split_once('-') {
            Some((c, p)) => (c, Some(p.to_string())),
            None => (s, None),
        };
        let mut it = core.split('.');
        let mut nums = [0; 3];
        for n in &mut nums {
            *n = it.next()?.parse().ok()?;
        }
        if it.next().is_some() {
            return None;
        }
        Some(Version { nums, pre })
    }
}

impl Ord for Version {
    fn cmp(&self, o: &Self) -> Ordering {
        // A pre-release sorts before its release; pre-release tags compare by their
        // dot-separated parts, numbers numerically (semver).
        self.nums
            .cmp(&o.nums)
            .then_with(|| match (&self.pre, &o.pre) {
                (None, None) => Ordering::Equal,
                (None, Some(_)) => Ordering::Greater,
                (Some(_), None) => Ordering::Less,
                (Some(a), Some(b)) => {
                    let (mut x, mut y) = (a.split('.'), b.split('.'));
                    loop {
                        match (x.next(), y.next()) {
                            (None, None) => return Ordering::Equal,
                            (None, Some(_)) => return Ordering::Less,
                            (Some(_), None) => return Ordering::Greater,
                            (Some(p), Some(q)) => {
                                let c = match (p.parse::<u64>(), q.parse::<u64>()) {
                                    (Ok(m), Ok(n)) => m.cmp(&n),
                                    (Ok(_), Err(_)) => Ordering::Less,
                                    (Err(_), Ok(_)) => Ordering::Greater,
                                    _ => p.cmp(q),
                                };
                                if c != Ordering::Equal {
                                    return c;
                                }
                            }
                        }
                    }
                }
            })
    }
}

impl PartialOrd for Version {
    fn partial_cmp(&self, o: &Self) -> Option<Ordering> {
        Some(self.cmp(o))
    }
}

/// A newer release for this platform.
#[derive(Clone, Debug, PartialEq)]
pub struct Update {
    pub tag: String,
    pub version: Version,
    /// Release page (shown when badline can't replace itself).
    pub page: String,
    /// Archive for this target and its file name.
    pub asset: String,
    pub asset_url: String,
    pub sums_url: String,
}

/// The newest release in the GitHub API's release list (`/releases`) that is
/// newer than `current` and has an archive for `target`. Drafts are skipped.
pub fn newest(json: &str, current: &str, target: &str) -> Result<Option<Update>, String> {
    let list: serde_json::Value =
        serde_json::from_str(json).map_err(|e| format!("release list: {e}"))?;
    let list = list.as_array().ok_or("release list: not an array")?;
    let current = Version::parse(current).ok_or("own version unreadable")?;
    let mut best: Option<Update> = None;
    for r in list {
        if r["draft"].as_bool() == Some(true) {
            continue;
        }
        let Some(tag) = r["tag_name"].as_str() else {
            continue;
        };
        let Some(version) = Version::parse(tag) else {
            continue;
        };
        if version <= current || best.as_ref().is_some_and(|b| version <= b.version) {
            continue;
        }
        let assets = r["assets"].as_array().map(Vec::as_slice).unwrap_or(&[]);
        let url_of = |name: &str| {
            assets
                .iter()
                .find(|a| a["name"].as_str() == Some(name))
                .and_then(|a| a["browser_download_url"].as_str())
                .map(str::to_string)
        };
        let archive = archive_name(tag, target);
        let (Some(asset_url), Some(sums_url)) = (url_of(&archive), url_of("SHA256SUMS.txt")) else {
            continue;
        };
        best = Some(Update {
            tag: tag.to_string(),
            version,
            page: r["html_url"].as_str().unwrap_or_default().to_string(),
            asset: archive,
            asset_url,
            sums_url,
        });
    }
    Ok(best)
}

/// Archive name `release.yml` gives a target.
pub fn archive_name(tag: &str, target: &str) -> String {
    let ext = if target.contains("windows") {
        "zip"
    } else {
        "tar.gz"
    };
    format!("badline-{tag}-{target}.{ext}")
}

/// The SHA-256 of `name` in a `sha256sum` listing.
pub fn sum_for(sums: &str, name: &str) -> Option<String> {
    sums.lines().find_map(|l| {
        let (hash, file) = l.split_once(char::is_whitespace)?;
        let file = file.trim_start().trim_start_matches('*');
        (file == name && hash.len() == 64).then(|| hash.to_ascii_lowercase())
    })
}

pub fn sha256_hex(data: &[u8]) -> String {
    Sha256::digest(data)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// File name of the binary inside the archive.
fn binary_name(target: &str) -> &'static str {
    if target.contains("windows") {
        "badline.exe"
    } else {
        "badline"
    }
}

/// The badline binary out of a release archive (`<dir>/badline[.exe]`).
pub fn extract_binary(archive: &[u8], target: &str) -> Result<Vec<u8>, String> {
    let want = binary_name(target);
    let is_it = |path: &str| path.rsplit('/').next() == Some(want);
    if target.contains("windows") {
        let mut z = zip::ZipArchive::new(std::io::Cursor::new(archive))
            .map_err(|e| format!("archive: {e}"))?;
        for i in 0..z.len() {
            let mut f = z.by_index(i).map_err(|e| format!("archive: {e}"))?;
            let name = f
                .name()
                .map_err(|e| format!("archive: {e}"))?
                .replace('\\', "/");
            if f.is_file() && is_it(&name) {
                let mut out = Vec::new();
                f.read_to_end(&mut out)
                    .map_err(|e| format!("archive: {e}"))?;
                return Ok(out);
            }
        }
    } else {
        let mut tar = Vec::new();
        flate2::read::GzDecoder::new(archive)
            .read_to_end(&mut tar)
            .map_err(|e| format!("archive: {e}"))?;
        if let Some(data) = tar_file(&tar, is_it) {
            return Ok(data.to_vec());
        }
    }
    Err(format!("archive: no {want} in it"))
}

/// The first regular file of a tar whose path matches (ustar; PAX/GNU extension
/// headers are skipped – our archives keep names short).
fn tar_file(tar: &[u8], matches: impl Fn(&str) -> bool) -> Option<&[u8]> {
    let mut pos = 0;
    while pos + 512 <= tar.len() {
        let h = &tar[pos..pos + 512];
        if h.iter().all(|&b| b == 0) {
            return None;
        }
        let field = |r: std::ops::Range<usize>| {
            let f = &h[r];
            let end = f.iter().position(|&b| b == 0).unwrap_or(f.len());
            String::from_utf8_lossy(&f[..end]).into_owned()
        };
        let size = u64::from_str_radix(field(124..136).trim(), 8).ok()? as usize;
        let kind = h[156];
        let mut name = field(0..100);
        if &h[257..262] == b"ustar" {
            let prefix = field(345..500);
            if !prefix.is_empty() {
                name = format!("{prefix}/{name}");
            }
        }
        let data = pos + 512;
        let end = data.checked_add(size)?;
        if end > tar.len() {
            return None;
        }
        if (kind == b'0' || kind == 0) && matches(&name) {
            return Some(&tar[data..end]);
        }
        pos = data + size.div_ceil(512) * 512;
    }
    None
}

/// [`foreign_install`]'s answer for cargo build output.
pub const DEV_BUILD: &str = "a development build";

/// Why badline must not replace itself at `exe` (a package manager's or a system
/// place, a development build), or `None` when the path is fine – writability is
/// checked separately.
pub fn foreign_install(exe: &Path) -> Option<&'static str> {
    let p = exe.to_string_lossy().replace('\\', "/");
    let lower = p.to_ascii_lowercase();
    let unix_system = [
        "/usr/",
        "/bin/",
        "/sbin/",
        "/opt/",
        "/nix/",
        "/snap/",
        "/var/lib/flatpak/",
        "/home/linuxbrew/",
        "/app/",
    ];
    if unix_system.iter().any(|s| p.starts_with(s)) {
        return Some("installed by the system or a package manager");
    }
    let windows_managed = [
        "/program files/",
        "/program files (x86)/",
        "/windowsapps/",
        "/scoop/apps/",
        "/microsoft/winget/packages/",
        "/chocolatey/",
    ];
    if windows_managed.iter().any(|s| lower.contains(s)) {
        return Some("installed by the system or a package manager");
    }
    if p.contains("/Cellar/") || p.contains("/.cargo/bin/") {
        return Some("installed by a package manager");
    }
    // cargo build output (`target/<profile>/` or `target/<triple>/<profile>/`):
    // replacing it would mix a release into a development tree.
    let parts: Vec<&str> = p.split('/').collect();
    let profile = |s: &str| matches!(s, "debug" | "release" | "dist");
    let n = parts.len();
    let dev = (n >= 3 && parts[n - 3] == "target" && profile(parts[n - 2]))
        || (n >= 4 && parts[n - 4] == "target" && profile(parts[n - 2]));
    if dev {
        return Some(DEV_BUILD);
    }
    None
}

/// The running binary, if badline may replace it: `Err` says why not.
pub fn replaceable_exe() -> Result<PathBuf, String> {
    let exe = std::env::current_exe().map_err(|e| format!("own path unknown: {e}"))?;
    let exe = exe.canonicalize().unwrap_or(exe);
    if let Some(why) = foreign_install(&exe) {
        return Err(format!("{} is {why}", exe.display()));
    }
    let dir = exe.parent().ok_or("own folder unknown")?;
    let probe = dir.join(".badline-update-probe");
    std::fs::write(&probe, b"").map_err(|e| format!("{} is not writable: {e}", dir.display()))?;
    let _ = std::fs::remove_file(&probe);
    Ok(exe)
}

/// Put `new` in place of the binary at `exe`. The old one stays as `<exe>.old`
/// until the next start ([`cleanup`]) – Windows can't delete a running program,
/// but it can rename it.
pub fn replace(exe: &Path, new: &[u8]) -> Result<(), String> {
    let with = |ext: &str| {
        let mut s = exe.as_os_str().to_owned();
        s.push(ext);
        PathBuf::from(s)
    };
    let (tmp, old) = (with(".new"), with(".old"));
    let err = |e: std::io::Error, p: &Path| format!("{}: {e}", p.display());
    std::fs::write(&tmp, new).map_err(|e| err(e, &tmp))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(exe).map_or(0o755, |m| m.permissions().mode()) | 0o111;
        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(mode))
            .map_err(|e| err(e, &tmp))?;
    }
    let _ = std::fs::remove_file(&old);
    std::fs::rename(exe, &old).map_err(|e| err(e, exe))?;
    if let Err(e) = std::fs::rename(&tmp, exe) {
        // Put the old one back.
        let _ = std::fs::rename(&old, exe);
        return Err(err(e, exe));
    }
    Ok(())
}

/// Remove what an update left behind (`<exe>.old`).
pub fn cleanup() {
    if let Ok(exe) = std::env::current_exe() {
        let mut s = exe.into_os_string();
        s.push(".old");
        let _ = std::fs::remove_file(PathBuf::from(s));
    }
}

fn agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        .timeout_global(Some(std::time::Duration::from_secs(120)))
        .user_agent(format!("badline/{CURRENT}"))
        .build()
        .new_agent()
}

fn get(agent: &ureq::Agent, url: &str) -> Result<Vec<u8>, String> {
    agent
        .get(url)
        .header("Accept", "application/vnd.github+json")
        .call()
        .map_err(|e| format!("{url}: {e}"))?
        .body_mut()
        .with_config()
        .limit(MAX_DOWNLOAD)
        .read_to_vec()
        .map_err(|e| format!("{url}: {e}"))
}

/// Ask GitHub for a newer release for this platform (network).
pub fn check() -> Result<Option<Update>, String> {
    // Testing the GUI path against real releases: act as an older version.
    let pretend = std::env::var("BADLINE_UPDATE_PRETEND").ok();
    check_from(pretend.as_deref().unwrap_or(CURRENT))
}

/// [`check`] as if `current` were running (tests against real releases).
pub fn check_from(current: &str) -> Result<Option<Update>, String> {
    let target = target().ok_or("no release builds for this platform")?;
    let agent = agent();
    let url = format!("https://api.github.com/repos/{REPO}/releases?per_page=20");
    let json = get(&agent, &url)?;
    newest(&String::from_utf8_lossy(&json), current, target)
}

/// Download the update's archive, verify it and return the new binary (network).
pub fn download(u: &Update) -> Result<Vec<u8>, String> {
    let target = target().ok_or("no release builds for this platform")?;
    let agent = agent();
    let sums = String::from_utf8_lossy(&get(&agent, &u.sums_url)?).into_owned();
    let want = sum_for(&sums, &u.asset).ok_or_else(|| format!("{} not in SHA256SUMS", u.asset))?;
    let archive = get(&agent, &u.asset_url)?;
    let got = sha256_hex(&archive);
    if got != want {
        return Err(format!("{}: checksum mismatch – not installed", u.asset));
    }
    extract_binary(&archive, target)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(s: &str) -> Version {
        Version::parse(s).unwrap()
    }

    #[test]
    fn versions_compare_like_semver() {
        assert!(v("v0.0.5") > v("0.0.4"));
        assert!(v("0.1.0") > v("0.0.99"));
        assert!(v("1.0.0") > v("1.0.0-rc.2"));
        assert!(v("1.0.0-rc.10") > v("1.0.0-rc.2"));
        assert!(v("1.0.0-beta") > v("1.0.0-alpha.1"));
        assert!(v("1.0.0-alpha.1") > v("1.0.0-alpha"));
        assert_eq!(v("v1.2.3+build"), v("1.2.3"));
        assert_eq!(Version::parse("1.2"), None);
        assert_eq!(Version::parse("1.2.3.4"), None);
        assert!(Version::parse(CURRENT).is_some());
    }

    const LIST: &str = r#"[
      {"tag_name": "v0.0.7", "draft": true, "prerelease": true, "html_url": "d",
       "assets": [{"name": "badline-v0.0.7-x86_64-unknown-linux-gnu.tar.gz", "browser_download_url": "u7"},
                  {"name": "SHA256SUMS.txt", "browser_download_url": "s7"}]},
      {"tag_name": "v0.0.6", "draft": false, "prerelease": true, "html_url": "p6",
       "assets": [{"name": "badline-v0.0.6-x86_64-pc-windows-msvc.zip", "browser_download_url": "w6"},
                  {"name": "SHA256SUMS.txt", "browser_download_url": "s6"}]},
      {"tag_name": "v0.0.5", "draft": false, "prerelease": true, "html_url": "p5",
       "assets": [{"name": "badline-v0.0.5-x86_64-unknown-linux-gnu.tar.gz", "browser_download_url": "u5"},
                  {"name": "badline-v0.0.5-x86_64-pc-windows-msvc.zip", "browser_download_url": "w5"},
                  {"name": "SHA256SUMS.txt", "browser_download_url": "s5"}]},
      {"tag_name": "v0.0.4", "draft": false, "prerelease": true, "html_url": "p4", "assets": []}
    ]"#;

    #[test]
    fn newest_release_with_an_archive_for_the_target() {
        let linux = newest(LIST, "0.0.4", "x86_64-unknown-linux-gnu")
            .unwrap()
            .unwrap();
        // v0.0.7 is a draft, v0.0.6 has no Linux archive.
        assert_eq!(
            (linux.tag.as_str(), linux.asset_url.as_str()),
            ("v0.0.5", "u5")
        );
        assert_eq!(
            linux.asset,
            "badline-v0.0.5-x86_64-unknown-linux-gnu.tar.gz"
        );
        assert_eq!((linux.sums_url.as_str(), linux.page.as_str()), ("s5", "p5"));
        let win = newest(LIST, "0.0.4", "x86_64-pc-windows-msvc")
            .unwrap()
            .unwrap();
        assert_eq!(win.tag, "v0.0.6");
        assert_eq!(
            newest(LIST, "0.0.6", "x86_64-pc-windows-msvc").unwrap(),
            None
        );
        assert_eq!(
            newest(LIST, "0.1.0", "x86_64-unknown-linux-gnu").unwrap(),
            None
        );
        assert!(newest("{}", "0.0.4", "x").is_err());
    }

    #[test]
    fn sums_listing() {
        let h = "a".repeat(64);
        let sums = format!("{h}  badline-v1-x.tar.gz\n{}  *other.zip\n", "B".repeat(64));
        assert_eq!(sum_for(&sums, "badline-v1-x.tar.gz"), Some(h));
        assert_eq!(sum_for(&sums, "other.zip"), Some("b".repeat(64)));
        assert_eq!(sum_for(&sums, "missing"), None);
    }

    /// A tar.gz like `release.yml` packs it.
    fn tar_gz(files: &[(&str, &[u8])]) -> Vec<u8> {
        let mut tar = Vec::new();
        for (name, data) in files {
            let mut h = [0u8; 512];
            h[..name.len()].copy_from_slice(name.as_bytes());
            h[100..108].copy_from_slice(b"0000755\0");
            h[124..136].copy_from_slice(format!("{:011o}\0", data.len()).as_bytes());
            h[156] = b'0';
            h[257..263].copy_from_slice(b"ustar\0");
            h[148..156].copy_from_slice(b"        ");
            let sum: u32 = h.iter().map(|&b| u32::from(b)).sum();
            h[148..156].copy_from_slice(format!("{sum:06o}\0 ").as_bytes());
            tar.extend_from_slice(&h);
            tar.extend_from_slice(data);
            tar.resize(tar.len().div_ceil(512) * 512, 0);
        }
        tar.resize(tar.len() + 1024, 0);
        let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        std::io::Write::write_all(&mut gz, &tar).unwrap();
        gz.finish().unwrap()
    }

    #[test]
    fn binary_out_of_the_archives() {
        let t = "x86_64-unknown-linux-gnu";
        let gz = tar_gz(&[
            ("badline-v1-x/README.md", b"readme"),
            ("badline-v1-x/._badline", b"mac junk"),
            ("badline-v1-x/badline", b"ELF..."),
        ]);
        assert_eq!(extract_binary(&gz, t).unwrap(), b"ELF...");
        assert!(extract_binary(&tar_gz(&[("x/README.md", b"r")]), t).is_err());

        let mut zip = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        let o = zip::write::SimpleFileOptions::default();
        zip.start_file("badline-v1-w/README.md", o).unwrap();
        std::io::Write::write_all(&mut zip, b"r").unwrap();
        zip.start_file("badline-v1-w/badline.exe", o).unwrap();
        std::io::Write::write_all(&mut zip, b"MZ...").unwrap();
        let zip = zip.finish().unwrap().into_inner();
        assert_eq!(
            extract_binary(&zip, "aarch64-pc-windows-msvc").unwrap(),
            b"MZ..."
        );
    }

    #[test]
    fn only_own_installs_are_replaced() {
        let ok = |p: &str| foreign_install(Path::new(p)).is_none();
        assert!(ok("/home/user/.local/bin/badline"));
        assert!(ok(
            "/home/user/Downloads/badline-v0.0.4-x86_64-unknown-linux-gnu/badline"
        ));
        assert!(ok("C:/Users/kc/badline/badline.exe"));
        assert!(ok("/Users/kc/Applications/badline"));
        assert!(!ok("/usr/bin/badline"));
        assert!(!ok("/usr/local/bin/badline"));
        assert!(!ok("/opt/homebrew/bin/badline"));
        assert!(!ok("/usr/local/Cellar/badline/0.0.4/bin/badline"));
        assert!(!ok("/home/user/.cargo/bin/badline"));
        assert!(!ok("C:\\Program Files\\badline\\badline.exe"));
        assert!(!ok("C:/Users/kc/scoop/apps/badline/current/badline.exe"));
        assert!(!ok("/home/user/projects/badline/target/release/badline"));
        assert!(!ok(
            "/home/user/projects/badline/target/aarch64-apple-darwin/dist/badline"
        ));
    }

    #[test]
    fn replace_keeps_the_old_binary_until_cleanup() {
        let dir = std::env::temp_dir().join(format!("badline-upd-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let exe = dir.join("badline");
        std::fs::write(&exe, b"old").unwrap();
        replace(&exe, b"new").unwrap();
        assert_eq!(std::fs::read(&exe).unwrap(), b"new");
        assert_eq!(std::fs::read(dir.join("badline.old")).unwrap(), b"old");
        assert!(!dir.join("badline.new").exists());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&exe).unwrap().permissions().mode();
            assert_eq!(mode & 0o111, 0o111);
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
