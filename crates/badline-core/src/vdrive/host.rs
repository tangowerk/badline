//! Host directory as a vdrive backend. The core does no I/O: the host loads the
//! directory's files into a [`HostDir`] and applies [`HostChange`]s back to disk
//! (see `C64::take_host_changes`).
//!
//! Name mapping: host `name.prg` / `.seq` / `.usr` = PRG/SEQ/USR file `NAME`, any other
//! file is a PRG with its full name; ASCII a-z ↔ unshifted PETSCII A-Z. New files get a
//! lower-case name with the type's extension.

use super::fs::{PRG, SEQ, USR};

/// One file of the host directory.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HostFile {
    /// File name on the host (relative to the directory).
    pub host_name: String,
    /// CBM name (PETSCII, at most 16 bytes).
    pub name: Vec<u8>,
    pub ftype: u8,
    pub data: Vec<u8>,
}

/// A change the host has to apply to the directory.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HostChange {
    Write { host_name: String, data: Vec<u8> },
    Delete { host_name: String },
    Rename { from: String, to: String },
}

#[derive(Clone, Debug, Default)]
pub struct HostDir {
    /// Shown as the disk name.
    pub title: String,
    pub files: Vec<HostFile>,
    /// Changes not yet taken by the host.
    pub changes: Vec<HostChange>,
}

/// Host file name → CBM type and name.
pub fn cbm_name(host_name: &str) -> (Vec<u8>, u8) {
    let lower = host_name.to_ascii_lowercase();
    let (stem, ftype) = match lower.rsplit_once('.') {
        Some((s, "prg")) => (&host_name[..s.len()], PRG),
        Some((s, "seq")) => (&host_name[..s.len()], SEQ),
        Some((s, "usr")) => (&host_name[..s.len()], USR),
        _ => (host_name, PRG),
    };
    let name = stem
        .chars()
        .filter_map(|c| match c {
            'a'..='z' => Some(c as u8 - 0x20),
            'A'..='Z' => Some(c as u8 + 0x80),
            ' '..='@' | '[' | ']' => Some(c as u8),
            _ => None,
        })
        .take(16)
        .collect();
    (name, ftype)
}

/// CBM name and type → host file name.
pub fn host_name(name: &[u8], ftype: u8) -> String {
    let mut s: String = name
        .iter()
        .map(|&c| match c {
            0x41..=0x5A => (c + 0x20) as char,
            0xC1..=0xDA => (c - 0x80) as char,
            b'/' | b'\\' | b':' | b'*' | b'?' | b'"' | b'<' | b'>' | b'|' => '_',
            0x20..=0x40 | b'[' | b']' => c as char,
            _ => '_',
        })
        .collect();
    if s.is_empty() || s == "." || s == ".." {
        s = format!("_{s}");
    }
    let ext = match ftype {
        SEQ => "seq",
        USR => "usr",
        _ => "prg",
    };
    format!("{s}.{ext}")
}

impl HostDir {
    /// Build from (host file name, contents) pairs, sorted by host name.
    pub fn new(title: &str, mut files: Vec<(String, Vec<u8>)>) -> Self {
        files.sort_by(|a, b| a.0.cmp(&b.0));
        HostDir {
            title: title.to_string(),
            files: files
                .into_iter()
                .map(|(host_name, data)| {
                    let (name, ftype) = cbm_name(&host_name);
                    HostFile {
                        host_name,
                        name,
                        ftype,
                        data,
                    }
                })
                .collect(),
            changes: Vec::new(),
        }
    }

    pub fn create(&mut self, name: &[u8], ftype: u8, data: Vec<u8>) {
        let host_name = host_name(name, ftype);
        self.changes.push(HostChange::Write {
            host_name: host_name.clone(),
            data: data.clone(),
        });
        if let Some(f) = self.files.iter_mut().find(|f| f.host_name == host_name) {
            f.data = data;
            f.name = name.to_vec();
            f.ftype = ftype;
        } else {
            self.files.push(HostFile {
                host_name,
                name: name.to_vec(),
                ftype,
                data,
            });
        }
    }

    pub fn delete(&mut self, index: usize) {
        let f = self.files.remove(index);
        self.changes.push(HostChange::Delete {
            host_name: f.host_name,
        });
    }

    pub fn rename(&mut self, index: usize, name: &[u8]) {
        let f = &mut self.files[index];
        let to = host_name(name, f.ftype);
        self.changes.push(HostChange::Rename {
            from: f.host_name.clone(),
            to: to.clone(),
        });
        f.host_name = to;
        f.name = name.to_vec();
    }
}

crate::fields!(HostFile {
    host_name,
    name,
    ftype,
    data
});

impl crate::state::Blank for HostFile {
    fn blank() -> Self {
        HostFile {
            host_name: String::new(),
            name: Vec::new(),
            ftype: 0,
            data: Vec::new(),
        }
    }
}

impl crate::state::Field for HostChange {
    fn field(&mut self, s: &mut crate::state::Snap) {
        let tag = match self {
            HostChange::Write { .. } => 0,
            HostChange::Delete { .. } => 1,
            HostChange::Rename { .. } => 2,
        };
        let t = s.tag(tag, 3);
        if s.loading() && t != tag {
            *self = match t {
                0 => HostChange::Write {
                    host_name: String::new(),
                    data: Vec::new(),
                },
                1 => HostChange::Delete {
                    host_name: String::new(),
                },
                _ => HostChange::Rename {
                    from: String::new(),
                    to: String::new(),
                },
            };
        }
        match self {
            HostChange::Write { host_name, data } => {
                host_name.field(s);
                data.field(s);
            }
            HostChange::Delete { host_name } => host_name.field(s),
            HostChange::Rename { from, to } => {
                from.field(s);
                to.field(s);
            }
        }
    }
}

impl crate::state::Blank for HostChange {
    fn blank() -> Self {
        HostChange::Delete {
            host_name: String::new(),
        }
    }
}

crate::fields!(HostDir {
    title,
    files,
    changes
});

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn name_mapping() {
        assert_eq!(cbm_name("game.prg"), (b"GAME".to_vec(), PRG));
        assert_eq!(
            cbm_name("Notes.SEQ"),
            (vec![0xCE, b'O', b'T', b'E', b'S'], SEQ)
        );
        assert_eq!(cbm_name("x.bin"), (b"X.BIN".to_vec(), PRG));
        assert_eq!(host_name(b"GAME", PRG), "game.prg");
        assert_eq!(host_name(b"A/B", SEQ), "a_b.seq");
        assert_eq!(host_name(&[0xCE, b'O'], USR), "No.usr");
    }
}
