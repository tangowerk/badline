//! zip and 7z archives: list the members, extract one into a cache folder so the
//! rest of the frontend can open it like a plain file.

use std::io::{Cursor, Read};
use std::path::{Path, PathBuf};

/// Archive file extensions (lower case).
pub const EXT: [&str; 2] = ["zip", "7z"];

/// Members larger than this are skipped (no C64 medium comes close).
const MAX_MEMBER: u64 = 64 << 20;

/// True for a path with an archive extension.
pub fn is_archive(path: &Path) -> bool {
    path.extension()
        .map(|e| e.to_string_lossy().to_ascii_lowercase())
        .is_some_and(|e| EXT.contains(&e.as_str()))
}

fn is_7z(path: &Path) -> bool {
    path.extension()
        .is_some_and(|e| e.to_string_lossy().eq_ignore_ascii_case("7z"))
}

/// File members (inner paths with `/`), sorted case-insensitively.
pub fn list(path: &Path) -> Result<Vec<String>, String> {
    let err = |e: &dyn std::fmt::Display| format!("{}: {e}", path.display());
    let mut names: Vec<String> = if is_7z(path) {
        let r = sevenz_rust2::ArchiveReader::open(path, sevenz_rust2::Password::empty())
            .map_err(|e| err(&e))?;
        r.archive()
            .files
            .iter()
            .filter(|f| f.has_stream && !f.is_directory && f.size <= MAX_MEMBER)
            .map(|f| f.name.replace('\\', "/"))
            .collect()
    } else {
        let f = std::fs::File::open(path).map_err(|e| err(&e))?;
        let mut z = zip::ZipArchive::new(f).map_err(|e| err(&e))?;
        let mut v = Vec::new();
        for i in 0..z.len() {
            let e = z.by_index_raw(i).map_err(|e| err(&e))?;
            if e.is_file() && e.size() <= MAX_MEMBER {
                v.push(e.name().map_err(|e| err(&e))?.replace('\\', "/"));
            }
        }
        v
    };
    names.sort_by_key(|n| n.to_lowercase());
    Ok(names)
}

/// The bytes of one member.
pub fn read(path: &Path, member: &str) -> Result<Vec<u8>, String> {
    let err = |e: &dyn std::fmt::Display| format!("{}: {member}: {e}", path.display());
    if is_7z(path) {
        let mut r = sevenz_rust2::ArchiveReader::open(path, sevenz_rust2::Password::empty())
            .map_err(|e| err(&e))?;
        // Names in the archive may use `\`; find the stored spelling.
        let stored = r
            .archive()
            .files
            .iter()
            .find(|f| f.name.replace('\\', "/") == member)
            .map(|f| f.name.clone())
            .ok_or_else(|| err(&"not in the archive"))?;
        r.read_file(&stored).map_err(|e| err(&e))
    } else {
        let bytes = std::fs::read(path).map_err(|e| err(&e))?;
        let mut z = zip::ZipArchive::new(Cursor::new(bytes)).map_err(|e| err(&e))?;
        let i = (0..z.len())
            .find(|&i| {
                z.name_for_index(i)
                    .is_some_and(|n| n.is_ok_and(|n| n.replace('\\', "/") == member))
            })
            .ok_or_else(|| err(&"not in the archive"))?;
        let mut f = z.by_index(i).map_err(|e| err(&e))?;
        let mut out = Vec::new();
        f.by_ref()
            .take(MAX_MEMBER)
            .read_to_end(&mut out)
            .map_err(|e| err(&e))?;
        Ok(out)
    }
}

/// Extract `member` into `cache/<archive name>/<member file name>` and return that
/// path. The copy is rewritten on every call, so it always matches the archive.
pub fn extract(path: &Path, member: &str, cache: &Path) -> Result<PathBuf, String> {
    let data = read(path, member)?;
    let base = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let name = member.rsplit('/').next().unwrap_or(member);
    if name.is_empty() || name == "." || name == ".." {
        return Err(format!("{member}: not a file name"));
    }
    let dir = cache.join(base);
    std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let out = dir.join(name);
    std::fs::write(&out, data).map_err(|e| format!("{}: {e}", out.display()))?;
    Ok(out)
}

/// Members whose extension is in `exts`.
pub fn media(path: &Path, exts: &[&str]) -> Result<Vec<String>, String> {
    Ok(list(path)?
        .into_iter()
        .filter(|m| {
            Path::new(m)
                .extension()
                .map(|e| e.to_string_lossy().to_ascii_lowercase())
                .is_some_and(|e| exts.contains(&e.as_str()))
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn zip_list_and_extract() {
        let dir = std::env::temp_dir().join(format!("badline-arch-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let zp = dir.join("t.zip");
        {
            let mut w = zip::ZipWriter::new(std::fs::File::create(&zp).unwrap());
            let o = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Deflated);
            w.add_directory("disks/", o).unwrap();
            w.start_file("disks/Game.D64", o).unwrap();
            w.write_all(&[7u8; 1000]).unwrap();
            w.start_file("readme.txt", o).unwrap();
            w.write_all(b"hi").unwrap();
            w.finish().unwrap();
        }
        assert!(is_archive(&zp));
        assert_eq!(list(&zp).unwrap(), ["disks/Game.D64", "readme.txt"]);
        assert_eq!(media(&zp, &["d64"]).unwrap(), ["disks/Game.D64"]);
        let out = extract(&zp, "disks/Game.D64", &dir.join("cache")).unwrap();
        assert_eq!(out, dir.join("cache/t.zip/Game.D64"));
        assert_eq!(std::fs::read(&out).unwrap(), vec![7u8; 1000]);
        assert!(read(&zp, "missing.prg").is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn seven_zip_list_and_read() {
        let dir = std::env::temp_dir().join(format!("badline-7z-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::write(dir.join("src/a.prg"), [1u8, 8, 0xA9, 0]).unwrap();
        let p = dir.join("t.7z");
        sevenz_rust2::compress_to_path(dir.join("src"), &p).unwrap();
        assert_eq!(list(&p).unwrap(), ["a.prg"]);
        assert_eq!(read(&p, "a.prg").unwrap(), [1u8, 8, 0xA9, 0]);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
