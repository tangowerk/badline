//! T64 tape archives (no file I/O): a container of PRG files, no tape timing.
//!
//! Layout (T64 format documentation): a 64-byte header (signature text starting
//! with "C64", version, directory size, used entries, tape name), then 32-byte
//! directory entries (entry type, C64 file type, start/end address, offset of the
//! data in the container, file name), little endian.
//!
//! Many images carry wrong end addresses (a known converter bug writes $C3C6) or
//! wrong used-entry counts, so the data length is taken from the gap to the next
//! file's offset (or the end of the container) whenever the stated length does not
//! fit.

/// One file in a T64 archive.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct T64Entry {
    /// File name as stored (PETSCII, padding stripped).
    pub name: Vec<u8>,
    /// C64 file type byte ($82 = PRG …; 0 on some images).
    pub file_type: u8,
    pub start: u16,
    pub data: Vec<u8>,
}

impl T64Entry {
    /// The file as PRG (load address + data).
    pub fn to_prg(&self) -> Vec<u8> {
        let mut v = self.start.to_le_bytes().to_vec();
        v.extend_from_slice(&self.data);
        v
    }

    /// Name for display (PETSCII letters/digits mapped to ASCII, others as '?').
    pub fn display_name(&self) -> String {
        self.name
            .iter()
            .map(|&b| {
                if (0x20..0x7F).contains(&b) {
                    b as char
                } else {
                    '?'
                }
            })
            .collect()
    }
}

/// A parsed T64 archive.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct T64 {
    pub name: String,
    pub entries: Vec<T64Entry>,
}

fn le16(d: &[u8], i: usize) -> u16 {
    u16::from_le_bytes([d[i], d[i + 1]])
}

fn le32(d: &[u8], i: usize) -> u32 {
    u32::from_le_bytes([d[i], d[i + 1], d[i + 2], d[i + 3]])
}

fn trim_name(b: &[u8]) -> Vec<u8> {
    let end = b
        .iter()
        .rposition(|&c| c != 0x20 && c != 0xA0 && c != 0)
        .map_or(0, |i| i + 1);
    b[..end].to_vec()
}

impl T64 {
    pub fn parse(data: &[u8]) -> Result<T64, String> {
        if data.len() < 0x40 || !data.starts_with(b"C64") {
            return Err("not a T64 archive (signature missing)".into());
        }
        let max = le16(data, 0x22) as usize;
        let slots = max.max(1).min((data.len() - 0x40) / 32);
        let name = String::from_utf8_lossy(&trim_name(&data[0x28..0x40])).into_owned();
        // Raw directory: (slot, start, end, offset, type, name).
        let mut raw = Vec::new();
        for s in 0..slots {
            let e = 0x40 + s * 32;
            let entry_type = data[e];
            if entry_type == 0 {
                continue;
            }
            let start = le16(data, e + 2);
            let end = le16(data, e + 4);
            let off = le32(data, e + 8) as usize;
            if off >= data.len() {
                continue;
            }
            raw.push((
                start,
                end,
                off,
                data[e + 1],
                trim_name(&data[e + 0x10..e + 0x20]),
            ));
        }
        let mut offsets: Vec<usize> = raw.iter().map(|r| r.2).collect();
        offsets.sort_unstable();
        let mut entries = Vec::new();
        for (start, end, off, file_type, name) in raw {
            let next = offsets
                .iter()
                .copied()
                .find(|&o| o > off)
                .unwrap_or(data.len());
            let stated = (end as usize).wrapping_sub(start as usize);
            let len = if end > start && off + stated <= next {
                stated
            } else {
                next - off
            };
            let len = len.min(0x10000 - start as usize);
            entries.push(T64Entry {
                name,
                file_type,
                start,
                data: data[off..off + len].to_vec(),
            });
        }
        if entries.is_empty() {
            return Err("T64 archive without files".into());
        }
        Ok(T64 { name, entries })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn build(files: &[(&str, u16, &[u8], u16)]) -> Vec<u8> {
        let mut d = vec![0u8; 0x40 + 32 * files.len()];
        d[..32].copy_from_slice(b"C64S tape image file\0\0\0\0\0\0\0\0\0\0\0\0");
        d[0x20] = 0x01;
        d[0x21] = 0x01;
        d[0x22] = files.len() as u8;
        d[0x24] = files.len() as u8;
        d[0x28..0x40].copy_from_slice(b"MYTAPE                  ");
        for (i, (name, start, body, end)) in files.iter().enumerate() {
            let off = d.len() as u32;
            let e = 0x40 + i * 32;
            d[e] = 1;
            d[e + 1] = 0x82;
            d[e + 2..e + 4].copy_from_slice(&start.to_le_bytes());
            d[e + 4..e + 6].copy_from_slice(&end.to_le_bytes());
            d[e + 8..e + 12].copy_from_slice(&off.to_le_bytes());
            let mut n = [0x20u8; 16];
            n[..name.len()].copy_from_slice(name.as_bytes());
            d[e + 0x10..e + 0x20].copy_from_slice(&n);
            d.extend_from_slice(body);
        }
        d
    }

    #[test]
    fn parses_entries_and_fixes_bad_end_address() {
        let a = [1u8, 2, 3, 4];
        let b = [9u8; 10];
        // Second entry has the classic bogus end address $C3C6.
        let img = build(&[
            ("FIRST", 0x0801, &a, 0x0805),
            ("SECOND", 0xC000, &b, 0xC3C6),
        ]);
        let t = T64::parse(&img).unwrap();
        assert_eq!(t.name, "MYTAPE");
        assert_eq!(t.entries.len(), 2);
        assert_eq!(t.entries[0].display_name(), "FIRST");
        assert_eq!(t.entries[0].to_prg(), vec![0x01, 0x08, 1, 2, 3, 4]);
        assert_eq!(t.entries[1].data, b.to_vec());
    }

    #[test]
    fn rejects_garbage() {
        assert!(T64::parse(b"nope").is_err());
    }
}
