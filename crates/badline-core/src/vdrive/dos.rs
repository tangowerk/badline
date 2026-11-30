//! The DOS of a virtual drive: 16 channels on top of a storage backend (D64 image or
//! host directory), command channel 15 with the CBM DOS commands and status messages.
//! Behaviour from the 1541 user's guide / "Inside Commodore DOS" (verify details
//! against x64sc's vdrive or a real 1541 where programs depend on them).

use super::fs::{self, Code, Image, PRG, REL, SEQ, USR};
use super::host::HostDir;

/// What the drive holds.
#[derive(Clone, Debug, Default)]
pub enum Storage {
    #[default]
    Empty,
    Image {
        img: Image,
        write_protect: bool,
        /// Written since attach (or since the host last saved).
        dirty: bool,
    },
    Host(HostDir),
}

/// A file as the DOS sees it (independent of the backend).
#[derive(Clone, Debug)]
struct FileInfo {
    name: Vec<u8>,
    /// Directory type byte (bit 7 closed, bit 6 locked, bits 0-2 type).
    kind: u8,
    blocks: u16,
    index: usize,
}

impl FileInfo {
    fn ftype(&self) -> u8 {
        self.kind & 7
    }
}

impl Storage {
    /// A disk image as vdrive storage: D64 directly, G64/SCP decoded to sectors (fails
    /// for disks that need flux level, e.g. copy protections – use a true drive).
    pub fn from_image(data: &[u8], write_protect: bool) -> Result<Self, String> {
        let img = match Image::from_d64(data) {
            Ok(img) => img,
            Err(_) => {
                let disk = crate::media::Disk::from_image(data)?;
                Image::from_d64(&crate::media::d64::write(&disk)?)?
            }
        };
        Ok(Storage::Image {
            img,
            write_protect,
            dirty: false,
        })
    }

    /// The image serialized by extension (d64, g64, scp); `None` for other storage.
    pub fn to_image(&self, ext: &str) -> Option<Result<Vec<u8>, String>> {
        let Storage::Image { img, .. } = self else {
            return None;
        };
        let d64 = img.to_d64();
        Some(match ext.to_ascii_lowercase().as_str() {
            "d64" => Ok(d64),
            e => crate::media::d64::parse(&d64).and_then(|d| d.to_image(e)),
        })
    }

    /// Short description for status output.
    pub fn describe(&self) -> String {
        match self {
            Storage::Empty => "no disk".into(),
            Storage::Image {
                img,
                write_protect,
                dirty,
            } => format!(
                "D64 image, {} tracks, {} blocks free{}{}",
                img.tracks,
                img.blocks_free(),
                if *write_protect {
                    ", write-protected"
                } else {
                    ""
                },
                if *dirty { ", modified" } else { "" }
            ),
            Storage::Host(h) => format!("host directory ({} files)", h.files.len()),
        }
    }

    fn files(&self) -> Vec<FileInfo> {
        match self {
            Storage::Empty => Vec::new(),
            Storage::Image { img, .. } => img
                .entries()
                .into_iter()
                .enumerate()
                .map(|(index, e)| FileInfo {
                    name: e.name,
                    kind: e.kind,
                    blocks: e.blocks,
                    index,
                })
                .collect(),
            Storage::Host(h) => h
                .files
                .iter()
                .enumerate()
                .map(|(index, f)| FileInfo {
                    name: f.name.clone(),
                    kind: 0x80 | f.ftype,
                    blocks: f.data.len().div_ceil(254).max(1).min(u16::MAX as usize) as u16,
                    index,
                })
                .collect(),
        }
    }

    fn ready(&self) -> Result<(), Code> {
        match self {
            Storage::Empty => Err(74),
            Storage::Image { img, .. } if !img.formatted() => Err(21),
            _ => Ok(()),
        }
    }

    fn writable(&self) -> Result<(), Code> {
        self.ready()?;
        match self {
            Storage::Image {
                write_protect: true,
                ..
            } => Err(26),
            _ => Ok(()),
        }
    }

    fn read(&self, f: &FileInfo) -> Result<Vec<u8>, Code> {
        match self {
            Storage::Empty => Err(74),
            Storage::Image { img, .. } => {
                let e = &img.entries()[f.index];
                img.read_chain(e.first)
            }
            Storage::Host(h) => Ok(h.files[f.index].data.clone()),
        }
    }

    fn create(&mut self, name: &[u8], ftype: u8, data: Vec<u8>) -> Result<(), Code> {
        self.writable()?;
        match self {
            Storage::Empty => Err(74),
            Storage::Image { img, dirty, .. } => {
                img.create(name, ftype, &data)?;
                *dirty = true;
                Ok(())
            }
            Storage::Host(h) => {
                h.create(name, ftype, data);
                Ok(())
            }
        }
    }

    fn scratch(&mut self, f: &FileInfo) {
        match self {
            Storage::Empty => {}
            Storage::Image { img, dirty, .. } => {
                let e = img.entries()[f.index].clone();
                img.scratch(&e);
                *dirty = true;
            }
            Storage::Host(h) => h.delete(f.index),
        }
    }

    fn rename(&mut self, f: &FileInfo, name: &[u8]) {
        match self {
            Storage::Empty => {}
            Storage::Image { img, dirty, .. } => {
                let e = img.entries()[f.index].clone();
                img.rename(&e, name);
                *dirty = true;
            }
            Storage::Host(h) => h.rename(f.index, name),
        }
    }

    /// Directory header: name (16) and ID + DOS type (5), $A0 padded.
    fn header(&self) -> ([u8; 16], [u8; 5]) {
        let mut name = [0xA0; 16];
        let mut id = [0xA0; 5];
        match self {
            Storage::Empty => {}
            Storage::Image { img, .. } => {
                let h = img.header();
                name.copy_from_slice(&h[..16]);
                id.copy_from_slice(&h[0x12..0x17]);
            }
            Storage::Host(h) => {
                let (n, _) = super::host::cbm_name(&h.title);
                for (d, c) in name.iter_mut().zip(n) {
                    *d = c;
                }
                id = *b"BL\xA02A";
            }
        }
        (name, id)
    }

    fn blocks_free(&self) -> u16 {
        match self {
            Storage::Image { img, .. } => img.blocks_free(),
            _ => 664,
        }
    }
}

/// Parsed file name: `[@][d:]name[,type][,mode]`.
#[derive(Debug, Default, PartialEq, Eq)]
struct Spec {
    replace: bool,
    name: Vec<u8>,
    ftype: Option<u8>,
    mode: Option<u8>,
}

fn strip_drive(s: &[u8]) -> &[u8] {
    match s.iter().position(|&c| c == b':') {
        Some(i) => &s[i + 1..],
        None => s,
    }
}

fn trim_cr(s: &[u8]) -> &[u8] {
    match s.last() {
        Some(0x0D) => &s[..s.len() - 1],
        _ => s,
    }
}

fn parse_spec(raw: &[u8]) -> Spec {
    let mut s = trim_cr(raw);
    let mut spec = Spec::default();
    if let Some(rest) = s.strip_prefix(b"@") {
        spec.replace = true;
        s = rest;
    }
    let s = strip_drive(s);
    let mut parts = s.split(|&c| c == b',');
    spec.name = parts
        .next()
        .unwrap_or(&[])
        .iter()
        .copied()
        .take(16)
        .collect();
    for p in parts {
        match p.first() {
            Some(b'S') => spec.ftype = Some(SEQ),
            Some(b'P') => spec.ftype = Some(PRG),
            Some(b'U') => spec.ftype = Some(USR),
            Some(b'L') => spec.ftype = Some(REL),
            Some(&m @ (b'R' | b'W' | b'A' | b'M')) => spec.mode = Some(m),
            _ => {}
        }
    }
    spec
}

fn has_wildcards(name: &[u8]) -> bool {
    name.iter().any(|&c| c == b'*' || c == b'?')
}

fn message(code: Code) -> &'static str {
    match code {
        0 => "OK",
        1 => "FILES SCRATCHED",
        20..=24 | 27 => "READ ERROR",
        25 | 28 => "WRITE ERROR",
        26 => "WRITE PROTECT ON",
        29 => "DISK ID MISMATCH",
        30..=34 | 39 => "SYNTAX ERROR",
        50 => "RECORD NOT PRESENT",
        51 => "OVERFLOW IN RECORD",
        52 => "FILE TOO LARGE",
        60 => "WRITE FILE OPEN",
        61 => "FILE NOT OPEN",
        62 => "FILE NOT FOUND",
        63 => "FILE EXISTS",
        64 => "FILE TYPE MISMATCH",
        65 => "NO BLOCK",
        66 => "ILLEGAL TRACK OR SECTOR",
        67 => "ILLEGAL SYSTEM T OR S",
        70 => "NO CHANNEL",
        71 => "DIR ERROR",
        72 => "DISK FULL",
        73 => "CBM DOS V2.6 1541",
        74 => "DRIVE NOT READY",
        _ => "ERROR",
    }
}

#[derive(Clone, Debug, Default)]
enum Chan {
    #[default]
    Closed,
    Read {
        data: Vec<u8>,
        pos: usize,
    },
    Write {
        name: Vec<u8>,
        ftype: u8,
        data: Vec<u8>,
        replace: bool,
    },
}

/// What the current LISTEN secondary address is collecting.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Listen {
    #[default]
    None,
    /// OPEN: file name bytes for channel `sa`.
    Name(u8),
    /// Data for channel `sa`.
    Data(u8),
}

#[derive(Clone, Debug)]
pub struct Dos {
    pub storage: Storage,
    chans: [Chan; 15],
    /// Command channel: incoming command bytes and the outgoing status message.
    cmd: Vec<u8>,
    status: Vec<u8>,
    status_pos: usize,
    listen: Listen,
    name: Vec<u8>,
}

impl Default for Dos {
    fn default() -> Self {
        let mut d = Dos {
            storage: Storage::Empty,
            chans: Default::default(),
            cmd: Vec::new(),
            status: Vec::new(),
            status_pos: 0,
            listen: Listen::None,
            name: Vec::new(),
        };
        d.reset();
        d
    }
}

impl Dos {
    /// Power-on / reset: all channels closed, status 73.
    pub fn reset(&mut self) {
        self.chans = Default::default();
        self.cmd.clear();
        self.listen = Listen::None;
        self.set_status(73, 0, 0);
    }

    pub fn set_status(&mut self, code: Code, a: u8, b: u8) {
        self.status = format!("{code:02}, {},{a:02},{b:02}\r", message(code)).into_bytes();
        self.status_pos = 0;
    }

    fn set_error(&mut self, code: Code) {
        self.set_status(code, 0, 0);
    }

    /// The current status message without consuming it (e.g. "00, OK,00,00").
    pub fn status_text(&self) -> String {
        String::from_utf8_lossy(trim_cr(&self.status)).into_owned()
    }

    // ---- IEC level ----

    /// Secondary address $6x/$Ex/$Fx after LISTEN.
    pub fn listen_secondary(&mut self, cmd: u8) {
        let sa = cmd & 0x0F;
        match cmd & 0xF0 {
            0xF0 => {
                self.name.clear();
                self.listen = Listen::Name(sa);
            }
            0xE0 => {
                self.close(sa);
                self.listen = Listen::None;
            }
            _ => self.listen = Listen::Data(sa),
        }
    }

    /// A data byte from the bus while listening.
    pub fn listen_byte(&mut self, b: u8) {
        match self.listen {
            Listen::Name(_) => self.name.push(b),
            Listen::Data(15) => self.cmd.push(b),
            Listen::Data(sa) => {
                if let Chan::Write { data, .. } = &mut self.chans[sa as usize] {
                    data.push(b);
                }
            }
            Listen::None => {}
        }
    }

    /// UNLISTEN: finish an OPEN or run the collected command.
    pub fn unlisten(&mut self) {
        match std::mem::take(&mut self.listen) {
            Listen::Name(sa) => {
                let name = std::mem::take(&mut self.name);
                self.open(sa, &name);
            }
            Listen::Data(15) => {
                let cmd = std::mem::take(&mut self.cmd);
                if !cmd.is_empty() {
                    self.command(&cmd);
                }
            }
            _ => {}
        }
    }

    /// The next byte a TALK on `sa` would send, and whether it is the last one.
    pub fn talk_peek(&self, sa: u8) -> Option<(u8, bool)> {
        if sa == 15 {
            let b = *self.status.get(self.status_pos)?;
            return Some((b, self.status_pos + 1 == self.status.len()));
        }
        match &self.chans[sa as usize] {
            Chan::Read { data, pos } => {
                let b = *data.get(*pos)?;
                Some((b, pos + 1 == data.len()))
            }
            _ => None,
        }
    }

    /// The byte from [`Dos::talk_peek`] was acknowledged by the listener.
    pub fn talk_consume(&mut self, sa: u8) {
        if sa == 15 {
            self.status_pos += 1;
            if self.status_pos >= self.status.len() {
                self.set_error(0);
            }
            return;
        }
        if let Chan::Read { pos, .. } = &mut self.chans[sa as usize] {
            *pos += 1;
        }
    }

    // ---- channels ----

    fn find(&self, pattern: &[u8], ftype: Option<u8>) -> Result<FileInfo, Code> {
        let f = self
            .storage
            .files()
            .into_iter()
            .find(|f| f.kind & 0x80 != 0 && fs::matches(pattern, &f.name))
            .ok_or(62u8)?;
        match ftype {
            Some(t) if t != f.ftype() => Err(64),
            _ => Ok(f),
        }
    }

    fn open(&mut self, sa: u8, raw: &[u8]) {
        if sa == 15 {
            if !raw.is_empty() {
                self.command(raw);
            }
            return;
        }
        self.chans[sa as usize] = Chan::Closed;
        match self.open_chan(sa, raw) {
            Ok(c) => {
                self.chans[sa as usize] = c;
                self.set_error(0);
            }
            Err(code) => self.set_error(code),
        }
    }

    fn open_chan(&mut self, sa: u8, raw: &[u8]) -> Result<Chan, Code> {
        let raw = trim_cr(raw);
        if raw.is_empty() {
            return Err(34);
        }
        if raw[0] == b'$' {
            self.storage.ready()?;
            return Ok(Chan::Read {
                data: self.directory(&raw[1..], sa == 0),
                pos: 0,
            });
        }
        if raw[0] == b'#' {
            // Direct-access buffers come with the block commands (M7c S2b).
            return Err(70);
        }
        let spec = parse_spec(raw);
        let mode = spec.mode.unwrap_or(if sa == 1 { b'W' } else { b'R' });
        if spec.ftype == Some(REL) {
            // REL files: M7c S2b.
            return Err(64);
        }
        match mode {
            b'W' => {
                if spec.name.is_empty() || has_wildcards(&spec.name) {
                    return Err(33);
                }
                self.storage.writable()?;
                if !spec.replace && self.find(&spec.name, None).is_ok() {
                    return Err(63);
                }
                Ok(Chan::Write {
                    name: spec.name,
                    ftype: spec.ftype.unwrap_or(if sa == 1 { PRG } else { SEQ }),
                    data: Vec::new(),
                    replace: spec.replace,
                })
            }
            b'A' => {
                self.storage.writable()?;
                let f = self.find(&spec.name, spec.ftype)?;
                let data = self.storage.read(&f)?;
                Ok(Chan::Write {
                    name: f.name.clone(),
                    ftype: f.ftype(),
                    data,
                    replace: true,
                })
            }
            _ => {
                self.storage.ready()?;
                let f = self.find(&spec.name, spec.ftype)?;
                Ok(Chan::Read {
                    data: self.storage.read(&f)?,
                    pos: 0,
                })
            }
        }
    }

    /// Write a finished file; `replace` scratches an existing one first.
    fn commit(&mut self, name: &[u8], ftype: u8, data: Vec<u8>, replace: bool) -> Result<(), Code> {
        if let Ok(f) = self.find(name, None) {
            if !replace {
                return Err(63);
            }
            let backup = self.storage.clone();
            self.storage.scratch(&f);
            if let Err(e) = self.storage.create(name, ftype, data) {
                self.storage = backup;
                return Err(e);
            }
            return Ok(());
        }
        self.storage.create(name, ftype, data)
    }

    fn close(&mut self, sa: u8) {
        if sa == 15 {
            for c in 0..15 {
                self.close(c);
            }
            return;
        }
        if let Chan::Write {
            name,
            ftype,
            data,
            replace,
        } = std::mem::take(&mut self.chans[sa as usize])
            && let Err(e) = self.commit(&name, ftype, data, replace)
        {
            self.set_error(e);
        }
    }

    // ---- directory ----

    /// Directory listing as a BASIC program (`basic`, LOAD"$") or as plain data.
    fn directory(&self, arg: &[u8], basic: bool) -> Vec<u8> {
        let arg = trim_cr(arg);
        let arg = if arg.contains(&b':') {
            strip_drive(arg)
        } else if arg.first().is_some_and(u8::is_ascii_digit) {
            &arg[1..]
        } else {
            arg
        };
        let (pattern, ftype) = match arg.iter().position(|&c| c == b'=') {
            Some(i) => (
                &arg[..i],
                match arg.get(i + 1) {
                    Some(b'S') => Some(SEQ),
                    Some(b'P') => Some(PRG),
                    Some(b'U') => Some(USR),
                    Some(b'R') => Some(REL),
                    _ => None,
                },
            ),
            None => (arg, None),
        };
        let mut out = Vec::new();
        if basic {
            out.extend_from_slice(&[0x01, 0x04]);
        }
        let mut line = |num: u16, text: &[u8]| {
            out.extend_from_slice(&[0x01, 0x01]);
            out.extend_from_slice(&num.to_le_bytes());
            out.extend_from_slice(text);
            out.push(0);
        };
        let (name, id) = self.storage.header();
        let mut t = vec![0x12, b'"'];
        t.extend(name.iter().map(|&c| if c == 0xA0 { b' ' } else { c }));
        t.extend_from_slice(b"\" ");
        t.extend(id.iter().map(|&c| if c == 0xA0 { b' ' } else { c }));
        line(0, &t);
        for f in self.storage.files() {
            if !pattern.is_empty() && !fs::matches(pattern, &f.name) {
                continue;
            }
            if ftype.is_some_and(|t| t != f.ftype()) || f.ftype() > REL && f.ftype() != 0 {
                continue;
            }
            let pad = match f.blocks {
                0..=9 => 3,
                10..=99 => 2,
                _ => 1,
            };
            let mut t = vec![b' '; pad];
            t.push(b'"');
            t.extend_from_slice(&f.name);
            t.push(b'"');
            t.extend(std::iter::repeat_n(b' ', 16 - f.name.len().min(16)));
            t.push(if f.kind & 0x80 != 0 { b' ' } else { b'*' });
            t.extend_from_slice(match f.ftype() {
                0 => b"DEL",
                1 => b"SEQ",
                2 => b"PRG",
                3 => b"USR",
                _ => b"REL",
            });
            t.push(if f.kind & 0x40 != 0 { b'<' } else { b' ' });
            while t.len() < 27 {
                t.push(b' ');
            }
            line(f.blocks, &t);
        }
        let mut t = b"BLOCKS FREE.".to_vec();
        t.extend_from_slice(&[b' '; 13]);
        line(self.storage.blocks_free(), &t);
        out.extend_from_slice(&[0, 0]);
        out
    }

    // ---- commands ----

    fn command(&mut self, raw: &[u8]) {
        let cmd = trim_cr(raw);
        let r = match cmd.first() {
            Some(b'I') => self.storage.ready(),
            Some(b'V') => self.validate(),
            Some(b'N') => self.new_disk(strip_drive(cmd)),
            Some(b'S') => match self.scratch(strip_drive(cmd)) {
                Ok(n) => {
                    self.set_status(1, n, 0);
                    return;
                }
                Err(e) => Err(e),
            },
            Some(b'R') => self.rename(strip_drive(cmd)),
            Some(b'C') => self.copy(strip_drive(cmd)),
            Some(b'U') => match cmd.get(1) {
                Some(b'J' | b':' | b'I') if cmd.get(2).is_some_and(|&c| c == b'+' || c == b'-') => {
                    Ok(())
                }
                Some(b'J' | b':' | b'I') => {
                    self.reset();
                    return;
                }
                _ => Err(31),
            },
            _ => Err(31),
        };
        self.set_error(match r {
            Ok(()) => 0,
            Err(e) => e,
        });
    }

    fn validate(&mut self) -> Result<(), Code> {
        self.storage.writable()?;
        if let Storage::Image { img, dirty, .. } = &mut self.storage {
            img.validate()?;
            *dirty = true;
        }
        Ok(())
    }

    fn new_disk(&mut self, arg: &[u8]) -> Result<(), Code> {
        if arg.is_empty() {
            return Err(34);
        }
        match &mut self.storage {
            Storage::Empty => Err(74),
            Storage::Host(_) => Err(26),
            Storage::Image {
                write_protect: true,
                ..
            } => Err(26),
            Storage::Image { img, dirty, .. } => {
                let mut parts = arg.splitn(2, |&c| c == b',');
                let name: Vec<u8> = parts
                    .next()
                    .unwrap_or(&[])
                    .iter()
                    .copied()
                    .take(16)
                    .collect();
                let id = parts.next().map(|id| {
                    [
                        id.first().copied().unwrap_or(b' '),
                        id.get(1).copied().unwrap_or(b' '),
                    ]
                });
                img.format(&name, id)?;
                *dirty = true;
                self.chans = Default::default();
                Ok(())
            }
        }
    }

    fn scratch(&mut self, arg: &[u8]) -> Result<u8, Code> {
        self.storage.writable()?;
        let mut n = 0u8;
        for pattern in arg.split(|&c| c == b',') {
            let pattern = strip_drive(pattern);
            while let Some(f) = self
                .storage
                .files()
                .into_iter()
                .find(|f| f.kind & 0x40 == 0 && fs::matches(pattern, &f.name))
            {
                self.storage.scratch(&f);
                n = n.saturating_add(1);
            }
        }
        Ok(n)
    }

    fn rename(&mut self, arg: &[u8]) -> Result<(), Code> {
        let i = arg.iter().position(|&c| c == b'=').ok_or(34u8)?;
        let new = &arg[..i];
        let old = strip_drive(&arg[i + 1..]);
        if new.is_empty() || has_wildcards(new) {
            return Err(33);
        }
        self.storage.writable()?;
        if self.find(new, None).is_ok() {
            return Err(63);
        }
        let f = self.find(old, None)?;
        self.storage.rename(&f, new);
        Ok(())
    }

    fn copy(&mut self, arg: &[u8]) -> Result<(), Code> {
        let i = arg.iter().position(|&c| c == b'=').ok_or(34u8)?;
        let new = &arg[..i];
        if new.is_empty() || has_wildcards(new) {
            return Err(33);
        }
        self.storage.writable()?;
        if self.find(new, None).is_ok() {
            return Err(63);
        }
        let mut data = Vec::new();
        let mut ftype = SEQ;
        for (k, src) in arg[i + 1..].split(|&c| c == b',').enumerate() {
            let f = self.find(strip_drive(src), None)?;
            if k == 0 {
                ftype = f.ftype();
            }
            data.extend(self.storage.read(&f)?);
        }
        self.storage.create(new, ftype, data)
    }

    // ---- KERNAL traps ----

    /// LOAD as the KERNAL trap does it (OPEN sa 0, read all, CLOSE).
    pub fn load(&mut self, raw: &[u8]) -> Result<Vec<u8>, Code> {
        self.open(0, raw);
        let r = match std::mem::take(&mut self.chans[0]) {
            Chan::Read { data, .. } => Ok(data),
            _ => Err(self.status_code()),
        };
        if r.as_ref().is_ok_and(Vec::is_empty) {
            self.set_error(62);
            return Err(62);
        }
        r
    }

    /// SAVE as the KERNAL trap does it (OPEN sa 1, write all, CLOSE).
    pub fn save(&mut self, raw: &[u8], data: &[u8]) -> Result<(), Code> {
        self.open(1, raw);
        match &mut self.chans[1] {
            Chan::Write { data: d, .. } => d.extend_from_slice(data),
            _ => return Err(self.status_code()),
        }
        self.close(1);
        match self.status_code() {
            0 => Ok(()),
            e => Err(e),
        }
    }

    fn status_code(&self) -> Code {
        let s = &self.status;
        if s.len() >= 2 {
            (s[0] - b'0') * 10 + (s[1] - b'0')
        } else {
            0
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dos_with_disk() -> Dos {
        let mut img = Image::blank();
        img.format(b"VDRIVE", Some(*b"VD")).unwrap();
        img.create(b"HELLO", PRG, &[0x01, 0x08, 1, 2, 3]).unwrap();
        img.create(b"NOTES", SEQ, b"ABC").unwrap();
        Dos {
            storage: Storage::Image {
                img,
                write_protect: false,
                dirty: false,
            },
            ..Dos::default()
        }
    }

    fn read_all(d: &mut Dos, sa: u8) -> Vec<u8> {
        let mut v = Vec::new();
        while let Some((b, last)) = d.talk_peek(sa) {
            v.push(b);
            d.talk_consume(sa);
            if last {
                break;
            }
        }
        v
    }

    fn cmd(d: &mut Dos, c: &[u8]) -> String {
        d.listen_secondary(0x6F);
        for &b in c {
            d.listen_byte(b);
        }
        d.unlisten();
        String::from_utf8(read_all(d, 15)).unwrap()
    }

    #[test]
    fn status_after_reset_then_ok() {
        let mut d = dos_with_disk();
        assert_eq!(read_all(&mut d, 15), b"73, CBM DOS V2.6 1541,00,00\r");
        assert_eq!(read_all(&mut d, 15), b"00, OK,00,00\r");
    }

    #[test]
    fn load_and_type_check() {
        let mut d = dos_with_disk();
        assert_eq!(d.load(b"HEL*").unwrap(), vec![0x01, 0x08, 1, 2, 3]);
        assert_eq!(d.load(b"MISSING"), Err(62));
        assert_eq!(d.status_text(), "62, FILE NOT FOUND,00,00");
        d.listen_secondary(0xF2);
        for &b in b"0:NOTES,P,R" {
            d.listen_byte(b);
        }
        d.unlisten();
        assert_eq!(d.status_text(), "64, FILE TYPE MISMATCH,00,00");
    }

    #[test]
    fn write_scratch_rename_copy() {
        let mut d = dos_with_disk();
        d.save(b"NEW", &[0x00, 0xC0, 9]).unwrap();
        assert_eq!(d.save(b"NEW", &[1]), Err(63));
        d.save(b"@0:NEW", &[0x00, 0xC0, 7]).unwrap();
        assert_eq!(d.load(b"NEW").unwrap(), vec![0x00, 0xC0, 7]);
        assert_eq!(cmd(&mut d, b"R0:OLD=NEW\r"), "00, OK,00,00\r");
        assert_eq!(cmd(&mut d, b"C:BOTH=HELLO,OLD"), "00, OK,00,00\r");
        assert_eq!(d.load(b"BOTH").unwrap(), vec![1, 8, 1, 2, 3, 0, 0xC0, 7]);
        assert_eq!(cmd(&mut d, b"S0:BOTH,OLD"), "01, FILES SCRATCHED,02,00\r");
        assert_eq!(cmd(&mut d, b"X"), "31, SYNTAX ERROR,00,00\r");
        assert_eq!(cmd(&mut d, b"UJ"), "73, CBM DOS V2.6 1541,00,00\r");
    }

    #[test]
    fn directory_listing() {
        let mut d = dos_with_disk();
        let dir = d.load(b"$").unwrap();
        assert_eq!(&dir[..2], &[0x01, 0x04]);
        let text: Vec<u8> = dir.iter().map(|&c| if c == 0 { b'|' } else { c }).collect();
        let s = String::from_utf8_lossy(&text);
        assert!(s.contains("\"VDRIVE          \" VD 2A|"), "{s}");
        assert!(s.contains("   \"HELLO\"            PRG "), "{s}");
        assert!(s.contains("BLOCKS FREE."), "{s}");
        assert_eq!(&dir[dir.len() - 2..], &[0, 0]);
        let only_seq = d.load(b"$:*=S").unwrap();
        assert!(!String::from_utf8_lossy(&only_seq).contains("HELLO"));
        assert!(String::from_utf8_lossy(&only_seq).contains("NOTES"));
    }

    #[test]
    fn format_and_write_protect() {
        let mut d = dos_with_disk();
        assert_eq!(cmd(&mut d, b"N:EMPTY,XY"), "00, OK,00,00\r");
        assert_eq!(d.load(b"HELLO"), Err(62));
        if let Storage::Image { write_protect, .. } = &mut d.storage {
            *write_protect = true;
        }
        assert_eq!(d.save(b"X", &[1, 2]), Err(26));
    }
}
