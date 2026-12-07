//! The DOS of a virtual drive: 16 channels on top of a storage backend (D64 image or
//! host directory), command channel 15 with the CBM DOS commands and status messages.
//! Behaviour from the 1541 user's guide / "Inside Commodore DOS" (verify details
//! against x64sc's vdrive or a real 1541 where programs depend on them).

use super::fs::{self, Code, Image, PRG, REL, Rel, SEQ, USR};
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

    /// The image serialized by extension (d64, g64, scp, p64); `None` for other storage.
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

    fn image_mut(&mut self) -> Result<(&mut Image, &mut bool), Code> {
        match self {
            Storage::Empty => Err(74),
            Storage::Host(_) => Err(74),
            Storage::Image { img, dirty, .. } => Ok((img, dirty)),
        }
    }

    fn image(&self) -> Result<&Image, Code> {
        match self {
            Storage::Image { img, .. } => Ok(img),
            _ => Err(74),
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

/// The record length of `name,L…,<len>`: the byte right after the comma that ends the
/// `L` parameter (the 1541 takes only the first character of a parameter, so
/// `name,Lxyz,<len>` works too); `None` if there is no such comma.
fn rel_length(raw: &[u8]) -> Option<u8> {
    let mut i = raw.iter().position(|&c| c == b',')?;
    loop {
        if raw.get(i + 1) == Some(&b'L') {
            let j = i + 2 + raw[i + 2..].iter().position(|&c| c == b',')?;
            return raw.get(j + 1).copied();
        }
        i += 1 + raw[i + 1..].iter().position(|&c| c == b',')?;
    }
}

/// Decimal parameters of a block command: `[:]ch drive t s`, separated by spaces,
/// commas, colons or cursor-right.
fn block_args(args: &[u8]) -> Vec<u16> {
    args.split(|&c| matches!(c, b' ' | b',' | b':' | 0x1D))
        .filter(|p| !p.is_empty())
        .map(|p| {
            p.iter()
                .take_while(|c| c.is_ascii_digit())
                .fold(0u16, |n, &c| {
                    n.wrapping_mul(10).wrapping_add((c - b'0') as u16)
                })
        })
        .collect()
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
    /// Direct-access buffer `buf` (drive RAM $0300 + buf·$100).
    Direct {
        buf: u8,
        /// Byte pointer and last readable byte (EOI there, then the pointer wraps to 1).
        ptr: u8,
        lim: u8,
        /// The buffer number, sent as the first byte after OPEN.
        first: Option<u8>,
    },
    /// Relative file: record/byte pointer and the bytes of a record being written.
    Rel {
        rel: Box<Rel>,
        rec: usize,
        pos: usize,
        wbuf: Vec<u8>,
    },
}

/// Direct-access buffers the DOS hands out for `#` (highest free first; buffer 4 holds
/// the BAM on a 1541 – verify).
const DIRECT_BUFFERS: u8 = 4;
/// Drive RAM size (mirrored up to $17FF).
const RAM_SIZE: usize = 0x800;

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
    /// DOS ROM for M-R reads of $C000-$FFFF (zeros without one).
    rom: Option<std::sync::Arc<crate::drive::DosRom>>,
    /// Drive RAM: direct-access buffers live at $0300-$07FF; M-W writes, M-R reads it.
    /// The DOS variables themselves are not modelled (only the bus addresses $77/$78).
    ram: Box<[u8; RAM_SIZE]>,
    /// Pending M-R reply (bytes + CR), sent on channel 15 before the status message.
    mem_reply: Vec<u8>,
    device: u8,
    /// No disk access since reset: the DOS has no BAM/ID in memory yet, B-A/B-F fail
    /// with 29 DISK ID MISMATCH (true-drive 1541).
    fresh: bool,
    /// Drive code the host sent (#132): a virtual drive cannot run it.
    pub code: DriveCode,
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
            rom: None,
            ram: Box::new([0; RAM_SIZE]),
            mem_reply: Vec::new(),
            device: 8,
            fresh: true,
            code: DriveCode::default(),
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
        self.mem_reply.clear();
        self.fresh = true;
        self.ram.fill(0);
        self.set_device(self.device);
        self.set_status(73, 0, 0);
    }

    /// Device number (the DOS keeps its LISTEN/TALK addresses at $77/$78).
    pub fn set_device(&mut self, device: u8) {
        self.device = device;
        self.ram[0x77] = 0x20 + (device & 0x1F);
        self.ram[0x78] = 0x40 + (device & 0x1F);
    }

    fn mem_read(&self, addr: u16) -> u8 {
        match addr {
            0x0000..=0x17FF => self.ram[addr as usize % RAM_SIZE],
            0xC000..=0xFFFF => self.rom.as_ref().map_or(0, |r| r.0[addr as usize - 0xC000]),
            // VIAs and unmapped space: not modelled, open bus reads the high byte.
            _ => (addr >> 8) as u8,
        }
    }

    fn buffer(&mut self, buf: u8) -> &mut [u8] {
        let o = 0x300 + 0x100 * buf as usize;
        &mut self.ram[o..o + 0x100]
    }

    /// The DOS ROM image M-R reads from (`None`: ROM area reads as zeros).
    pub fn set_rom(&mut self, rom: Option<crate::drive::DosRom>) {
        self.rom = rom.map(std::sync::Arc::new);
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

    /// A data byte from the bus while listening (`eoi`: the talker flagged it as the
    /// last one – ends a REL record).
    pub fn listen_byte(&mut self, b: u8, eoi: bool) {
        match self.listen {
            Listen::Name(_) => self.name.push(b),
            Listen::Data(15) => self.cmd.push(b),
            Listen::Data(sa) => match &mut self.chans[sa as usize] {
                Chan::Write { data, .. } => data.push(b),
                Chan::Direct { buf, ptr, .. } => {
                    let (buf, p) = (*buf, *ptr);
                    *ptr = p.wrapping_add(1);
                    self.buffer(buf)[p as usize] = b;
                }
                Chan::Rel { wbuf, .. } => {
                    wbuf.push(b);
                    if eoi {
                        self.rel_flush(sa);
                    }
                }
                _ => {}
            },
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
            Listen::Data(sa) => self.rel_flush(sa),
            _ => {}
        }
    }

    /// The next byte a TALK on `sa` would send, and whether it is the last one.
    pub fn talk_peek(&self, sa: u8) -> Option<(u8, bool)> {
        if sa == 15 {
            if let Some(&b) = self.mem_reply.first() {
                return Some((b, self.mem_reply.len() == 1));
            }
            let b = *self.status.get(self.status_pos)?;
            return Some((b, self.status_pos + 1 == self.status.len()));
        }
        match &self.chans[sa as usize] {
            Chan::Read { data, pos } => {
                let b = *data.get(*pos)?;
                Some((b, pos + 1 == data.len()))
            }
            Chan::Direct {
                buf,
                ptr,
                lim,
                first,
            } => Some(match first {
                Some(n) => (*n, false),
                None => (
                    self.ram[0x300 + 0x100 * *buf as usize + *ptr as usize],
                    ptr == lim,
                ),
            }),
            Chan::Rel { rel, rec, pos, .. } => {
                if *rec >= rel.records() {
                    return Some((0x0D, true));
                }
                let r = rel.record(*rec);
                // EOI on the last non-zero byte of the record.
                let end = r.iter().rposition(|&c| c != 0).unwrap_or(0);
                Some((r[*pos], *pos >= end))
            }
            _ => None,
        }
    }

    /// The byte from [`Dos::talk_peek`] was acknowledged by the listener.
    pub fn talk_consume(&mut self, sa: u8) {
        if sa == 15 {
            if !self.mem_reply.is_empty() {
                self.mem_reply.remove(0);
                return;
            }
            self.status_pos += 1;
            if self.status_pos >= self.status.len() {
                self.set_error(0);
            }
            return;
        }
        let Some((_, last)) = self.talk_peek(sa) else {
            return;
        };
        match &mut self.chans[sa as usize] {
            Chan::Read { pos, .. } => *pos += 1,
            Chan::Direct {
                ptr, lim, first, ..
            } => {
                if first.take().is_none() {
                    *ptr = if *ptr == *lim { 1 } else { ptr.wrapping_add(1) };
                }
            }
            Chan::Rel { rel, rec, pos, .. } => {
                if *rec >= rel.records() {
                    self.set_error(50);
                } else if last {
                    *rec += 1;
                    *pos = 0;
                } else {
                    *pos += 1;
                }
            }
            _ => {}
        }
    }

    /// Finish the REL record being written on channel `sa` (EOI or UNLISTEN): the
    /// bytes go to the record from the byte pointer on, the rest of the record is
    /// zero-filled, the file grows if the record did not exist, the pointer moves on.
    fn rel_flush(&mut self, sa: u8) {
        let Chan::Rel {
            rel,
            rec,
            pos,
            wbuf,
        } = &mut self.chans[sa as usize]
        else {
            return;
        };
        if wbuf.is_empty() {
            return;
        }
        let data = std::mem::take(wbuf);
        let mut err = None;
        if let Err(e) = rel.expand(*rec + 1) {
            self.set_error(e);
            return;
        }
        let r = rel.record_mut(*rec);
        let room = r.len() - *pos;
        if data.len() > room {
            err = Some(51);
        }
        let n = data.len().min(room);
        r[*pos..*pos + n].copy_from_slice(&data[..n]);
        r[*pos + n..].fill(0);
        *rec += 1;
        *pos = 0;
        let mut rel2 = std::mem::replace(rel, Box::new(Rel::empty()));
        let stored = self.storage.image_mut().and_then(|(img, dirty)| {
            *dirty = true;
            img.rel_store(&mut rel2)
        });
        if let Chan::Rel { rel, .. } = &mut self.chans[sa as usize] {
            *rel = rel2;
        }
        if let Err(e) = stored {
            err = Some(e);
        }
        if let Some(e) = err {
            self.set_error(e);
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
        self.fresh = false;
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
            return self.open_direct(&raw[1..]);
        }
        let spec = parse_spec(raw);
        let mode = spec.mode.unwrap_or(if sa == 1 { b'W' } else { b'R' });
        let existing = self.find(&spec.name, None);
        if spec.ftype == Some(REL) || existing.as_ref().is_ok_and(|f| f.ftype() == REL) {
            return self.open_rel(&spec, rel_length(raw), existing.ok());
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

    /// `#` / `#n`: a direct-access buffer (any free one, highest first).
    fn open_direct(&mut self, arg: &[u8]) -> Result<Chan, Code> {
        let used: Vec<u8> = self
            .chans
            .iter()
            .filter_map(|c| match c {
                Chan::Direct { buf, .. } => Some(*buf),
                _ => None,
            })
            .collect();
        let buf = match arg.first() {
            Some(d @ b'0'..=b'9') => {
                let n = d - b'0';
                if n >= DIRECT_BUFFERS || used.contains(&n) {
                    return Err(70);
                }
                n
            }
            _ => (0..DIRECT_BUFFERS)
                .rev()
                .find(|b| !used.contains(b))
                .ok_or(70u8)?,
        };
        Ok(Chan::Direct {
            buf,
            ptr: 1,
            lim: 0xFF,
            first: Some(buf),
        })
    }

    /// Open or create a relative file (`name,L,<len>`).
    fn open_rel(
        &mut self,
        spec: &Spec,
        reclen: Option<u8>,
        existing: Option<FileInfo>,
    ) -> Result<Chan, Code> {
        let rel = match existing {
            Some(f) => {
                if f.ftype() != REL {
                    return Err(64);
                }
                let img = self.storage.image()?;
                let e = &img.entries()[f.index];
                if reclen.is_some_and(|l| l != e.reclen) {
                    return Err(50);
                }
                img.rel_open(e)?
            }
            None => {
                let reclen = reclen.filter(|&l| l != 0).ok_or(62u8)?;
                if spec.name.is_empty() || has_wildcards(&spec.name) {
                    return Err(33);
                }
                self.storage.writable()?;
                let (img, dirty) = self.storage.image_mut().map_err(|_| 64u8)?;
                let rel = img.rel_create(&spec.name, reclen)?;
                *dirty = true;
                rel
            }
        };
        Ok(Chan::Rel {
            rel: Box::new(rel),
            rec: 0,
            pos: 0,
            wbuf: Vec::new(),
        })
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
        self.rel_flush(sa);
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
        // Commands with binary arguments use the raw bytes (a CR may be an argument).
        match raw {
            [b'M', b'-', op, args @ ..] => return self.memory_command(*op, args),
            [b'P', args @ ..] => return self.position(args),
            _ => {}
        }
        let cmd = trim_cr(raw);
        if let [b'B', b'-', op, args @ ..] = cmd {
            return self.block_command(*op, args);
        }
        self.fresh = false;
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
                Some(b'1' | b'A') => return self.block_command(b'R' | 0x80, &cmd[2..]),
                Some(b'2' | b'B') => return self.block_command(b'W' | 0x80, &cmd[2..]),
                Some(b'J' | b':' | b'I' | b'9')
                    if cmd.get(2).is_some_and(|&c| c == b'+' || c == b'-') =>
                {
                    Ok(())
                }
                Some(b'J' | b':' | b'I' | b'9') => {
                    self.reset();
                    return;
                }
                // U3-U8 jump into buffer code: no drive CPU, ignored.
                Some(b'3'..=b'8' | b'C'..=b'H') => Ok(()),
                _ => Err(31),
            },
            _ => Err(31),
        };
        self.set_error(match r {
            Ok(()) => 0,
            Err(e) => e,
        });
    }

    /// `P` ch rec_lo rec_hi [pos]: position a REL channel (record and byte 1-based).
    fn position(&mut self, args: &[u8]) {
        let sa = args.first().map_or(0, |c| c & 0x0F);
        let rec = u16::from_le_bytes([
            args.get(1).copied().unwrap_or(1),
            args.get(2).copied().unwrap_or(0),
        ]);
        // A trailing CR from PRINT# without `;` is not a byte position.
        let pos = match args.get(3) {
            Some(&0x0D) if args.len() == 4 => 1,
            Some(&p) => p,
            None => 1,
        };
        self.rel_flush(sa);
        let code = match &mut self.chans[sa as usize % 15] {
            Chan::Rel {
                rel,
                rec: r,
                pos: p,
                ..
            } if sa < 15 => {
                *r = rec.max(1) as usize - 1;
                *p = pos.max(1) as usize - 1;
                if *p >= rel.reclen as usize {
                    *p = 0;
                    51
                } else if *r >= rel.records() {
                    50
                } else {
                    0
                }
            }
            Chan::Closed => 70,
            _ => 64,
        };
        self.set_error(code);
    }

    /// M-R addr [n] / M-W addr n data / M-E addr.
    fn memory_command(&mut self, op: u8, args: &[u8]) {
        let addr = u16::from_le_bytes([
            args.first().copied().unwrap_or(0),
            args.get(1).copied().unwrap_or(0),
        ]);
        match op {
            b'R' => {
                // No count (or the CR of PRINT#) reads 1 byte, 0 reads 256.
                let n = match args.get(2) {
                    None => 1,
                    Some(&0x0D) if args.len() == 3 => 1,
                    Some(&0) => 256,
                    Some(&n) => n as usize,
                };
                self.mem_reply = (0..n as u16)
                    .map(|i| self.mem_read(addr.wrapping_add(i)))
                    .collect();
                self.mem_reply.push(0x0D);
            }
            b'W' => {
                let n = args.get(2).copied().unwrap_or(0) as usize;
                for (i, &b) in args.iter().skip(3).take(n).enumerate() {
                    let a = addr.wrapping_add(i as u16);
                    if a < 0x1800 {
                        self.ram[a as usize % RAM_SIZE] = b;
                    }
                }
                self.code.writes = self.code.writes.saturating_add(1);
            }
            // M-E: there is no drive CPU to run the code (fast loaders need a true drive).
            b'E' => self.code.execs = self.code.execs.saturating_add(1),
            _ => return self.set_error(31),
        }
        // Like every command, the status becomes 00 (read after an M-R reply).
        self.set_error(0);
    }

    /// B-R/B-W/B-A/B-F/B-P/B-E; `op | 0x80` = U1/U2 (whole block, no count byte).
    fn block_command(&mut self, op: u8, args: &[u8]) {
        let n = block_args(args);
        let arg = |i: usize| n.get(i).copied().unwrap_or(0);
        let r = match op {
            b'A' | b'F' => self.block_alloc(op == b'A', arg(1) as u8, arg(2) as u8),
            b'P' => match &mut self.chans[(arg(0) & 0x0F) as usize % 15] {
                Chan::Direct { ptr, first, .. } if arg(0) & 0x0F < 15 => {
                    *ptr = arg(1) as u8;
                    *first = None;
                    Ok(())
                }
                _ => Err((70, 0, 0)),
            },
            b'R' | b'W' | 0xD2 | 0xD7 => {
                self.block_io(op, arg(0) as u8, arg(2) as u8, arg(3) as u8)
            }
            // B-E: no drive CPU.
            b'E' => {
                self.code.execs = self.code.execs.saturating_add(1);
                Ok(())
            }
            _ => Err((31, 0, 0)),
        };
        match r {
            Ok(()) => self.set_error(0),
            Err((c, t, s)) => self.set_status(c, t, s),
        }
    }

    fn block_alloc(&mut self, alloc: bool, t: u8, s: u8) -> Result<(), (Code, u8, u8)> {
        self.storage.writable().map_err(|c| (c, 0, 0))?;
        if self.fresh {
            return Err((29, 0, 0));
        }
        let (img, dirty) = self.storage.image_mut().map_err(|c| (c, 0, 0))?;
        let r = if alloc {
            img.block_allocate(t, s)
        } else {
            img.block_free(t, s)
        };
        if r.is_ok() {
            *dirty = true;
        }
        r
    }

    fn block_io(&mut self, op: u8, ch: u8, t: u8, s: u8) -> Result<(), (Code, u8, u8)> {
        self.fresh = false;
        let write = op & 0x7F == b'W';
        let Some(Chan::Direct { buf, ptr, .. }) = self.chans.get((ch & 0x0F) as usize).cloned()
        else {
            return Err((70, 0, 0));
        };
        if write {
            self.storage.writable().map_err(|c| (c, 0, 0))?;
            if op == b'W' {
                // B-W stores the byte pointer as the block's count byte.
                self.buffer(buf)[0] = ptr.wrapping_sub(1);
            }
            let block: Vec<u8> = self.buffer(buf).to_vec();
            let (img, dirty) = self.storage.image_mut().map_err(|c| (c, t, s))?;
            img.write(t, s, &block).map_err(|c| (c, t, s))?;
            *dirty = true;
            if let Chan::Direct { ptr, .. } = &mut self.chans[(ch & 0x0F) as usize] {
                *ptr = 1;
            }
            return Ok(());
        }
        self.storage.ready().map_err(|c| (c, 0, 0))?;
        let block = self
            .storage
            .image()
            .map_err(|c| (c, t, s))?
            .read(t, s)
            .map_err(|c| (c, t, s))?
            .to_vec();
        self.buffer(buf).copy_from_slice(&block);
        if let Chan::Direct {
            ptr, lim, first, ..
        } = &mut self.chans[(ch & 0x0F) as usize]
        {
            *first = None;
            if op == b'R' {
                // B-R: byte 0 is the count of bytes to read, starting at byte 1.
                *ptr = 1;
                *lim = if block[0] == 0 { 0xFF } else { block[0] };
            } else {
                *ptr = 0;
                *lim = 0xFF;
            }
        }
        Ok(())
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

impl crate::state::Field for Storage {
    fn field(&mut self, s: &mut crate::state::Snap) {
        let tag = match self {
            Storage::Empty => 0,
            Storage::Image { .. } => 1,
            Storage::Host(_) => 2,
        };
        let t = s.tag(tag, 3);
        if s.loading() && t != tag {
            *self = match t {
                0 => Storage::Empty,
                1 => Storage::Image {
                    img: Image::blank(),
                    write_protect: false,
                    dirty: false,
                },
                _ => Storage::Host(HostDir::default()),
            };
        }
        match self {
            Storage::Empty => {}
            Storage::Image {
                img,
                write_protect,
                dirty,
            } => {
                img.field(s);
                write_protect.field(s);
                dirty.field(s);
            }
            Storage::Host(h) => h.field(s),
        }
    }
}

impl crate::state::Field for Chan {
    fn field(&mut self, s: &mut crate::state::Snap) {
        use crate::state::{Blank, Field as F};
        let tag = match self {
            Chan::Closed => 0,
            Chan::Read { .. } => 1,
            Chan::Write { .. } => 2,
            Chan::Direct { .. } => 3,
            Chan::Rel { .. } => 4,
        };
        let t = s.tag(tag, 5);
        if s.loading() && t != tag {
            *self = match t {
                0 => Chan::Closed,
                1 => Chan::Read {
                    data: Vec::new(),
                    pos: 0,
                },
                2 => Chan::Write {
                    name: Vec::new(),
                    ftype: 0,
                    data: Vec::new(),
                    replace: false,
                },
                3 => Chan::Direct {
                    buf: 0,
                    ptr: 0,
                    lim: 0,
                    first: None,
                },
                _ => Chan::Rel {
                    rel: Box::new(Rel::blank()),
                    rec: 0,
                    pos: 0,
                    wbuf: Vec::new(),
                },
            };
        }
        match self {
            Chan::Closed => {}
            Chan::Read { data, pos } => {
                data.field(s);
                F::field(pos, s);
            }
            Chan::Write {
                name,
                ftype,
                data,
                replace,
            } => {
                name.field(s);
                F::field(ftype, s);
                data.field(s);
                replace.field(s);
            }
            Chan::Direct {
                buf,
                ptr,
                lim,
                first,
            } => {
                F::field(buf, s);
                F::field(ptr, s);
                F::field(lim, s);
                first.field(s);
            }
            Chan::Rel {
                rel,
                rec,
                pos,
                wbuf,
            } => {
                rel.field(s);
                F::field(rec, s);
                F::field(pos, s);
                wbuf.field(s);
            }
        }
    }
}

impl crate::state::Blank for Chan {
    fn blank() -> Self {
        Chan::Closed
    }
}

impl crate::state::Field for Listen {
    fn field(&mut self, s: &mut crate::state::Snap) {
        let (tag, mut v) = match *self {
            Listen::None => (0, 0u8),
            Listen::Name(x) => (1, x),
            Listen::Data(x) => (2, x),
        };
        let t = s.tag(tag, 3);
        v.field(s);
        *self = match t {
            0 => Listen::None,
            1 => Listen::Name(v),
            _ => Listen::Data(v),
        };
    }
}

crate::fields!(Dos {
    storage,
    chans,
    cmd,
    status,
    status_pos,
    listen,
    name,
    rom,
    ram,
    mem_reply,
    device,
    fresh,
    code,
});

/// Drive code commands seen (#132 auto detection): M-W writes and M-E jumps. A view
/// for the host, not drive state – never saved.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DriveCode {
    pub writes: u32,
    pub execs: u32,
}

impl crate::state::Field for DriveCode {
    fn field(&mut self, _: &mut crate::state::Snap) {}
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
            d.listen_byte(b, false);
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
            d.listen_byte(b, false);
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

    fn open(d: &mut Dos, sa: u8, name: &[u8]) {
        d.listen_secondary(0xF0 | sa);
        for &b in name {
            d.listen_byte(b, false);
        }
        d.unlisten();
    }

    fn write(d: &mut Dos, sa: u8, data: &[u8]) {
        d.listen_secondary(0x60 | sa);
        for (i, &b) in data.iter().enumerate() {
            d.listen_byte(b, i + 1 == data.len());
        }
        d.unlisten();
    }

    #[test]
    fn rel_records() {
        let mut d = dos_with_disk();
        open(&mut d, 2, b"DB,L,\x0A");
        assert_eq!(d.status_text(), "00, OK,00,00");
        assert_eq!(
            cmd(&mut d, b"P\x62\x28\x00\x01"),
            "50, RECORD NOT PRESENT,00,00\r"
        );
        write(&mut d, 2, b"FORTY");
        assert_eq!(cmd(&mut d, b"P\x62\x01\x00\x01"), "00, OK,00,00\r");
        write(&mut d, 2, b"ONE\r");
        write(&mut d, 2, b"TOO LONG RECORD");
        assert_eq!(read_all(&mut d, 15), b"51, OVERFLOW IN RECORD,00,00\r");
        assert_eq!(cmd(&mut d, b"P\x62\x01\x00"), "00, OK,00,00\r");
        assert_eq!(read_all(&mut d, 2), b"ONE\r");
        assert_eq!(read_all(&mut d, 2), b"TOO LONG R");
        assert_eq!(read_all(&mut d, 2), [0xFF]);
        open(&mut d, 2, b"DB");
        cmd(&mut d, b"P\x62\x28\x00\x01");
        assert_eq!(read_all(&mut d, 2), b"FORTY");
        // 40 records of 10 bytes fill 2 blocks: 50 records, + side sector.
        let Storage::Image { img, .. } = &d.storage else {
            unreachable!()
        };
        let e = img.entries().into_iter().find(|e| e.name == b"DB").unwrap();
        assert_eq!((e.kind, e.blocks, e.reclen), (0x84, 3, 10));
        assert_eq!(img.rel_open(&e).unwrap().records(), 50);
        open(&mut d, 3, b"DB,L,\x09");
        assert_eq!(d.status_text(), "50, RECORD NOT PRESENT,00,00");
        assert_eq!(rel_length(b"N4,L\x11,\x17"), Some(0x17));
        assert_eq!(rel_length(b"N6,L,,\x11"), Some(b','));
        assert_eq!(rel_length(b"N8,L\x11"), None);
    }

    #[test]
    fn direct_buffers_and_memory() {
        let mut d = dos_with_disk();
        open(&mut d, 2, b"#");
        assert_eq!(read_all(&mut d, 2)[0], 3);
        assert_eq!(cmd(&mut d, b"U1 2 0 18 0"), "00, OK,00,00\r");
        let bam = read_all(&mut d, 2);
        assert_eq!((bam.len(), &bam[..3]), (256, &[18, 1, 0x41][..]));
        // B-W stores pointer−1 as count byte; B-R reads bytes 1..=count.
        cmd(&mut d, b"B-P 2 1");
        write(&mut d, 2, b"XYZ");
        assert_eq!(cmd(&mut d, b"B-W 2 0 1 6"), "00, OK,00,00\r");
        assert_eq!(cmd(&mut d, b"B-R 2 0 1 6"), "00, OK,00,00\r");
        assert_eq!(read_all(&mut d, 2), b"XYZ");
        // The buffer lives at $0600: M-R sees it, the reply ends with CR.
        cmd(&mut d, b"M-W\x00\x06\x02QR");
        d.listen_secondary(0x6F);
        for &b in b"M-R\x00\x06\x03" {
            d.listen_byte(b, false);
        }
        d.unlisten();
        assert_eq!(read_all(&mut d, 15), b"QRY\r");
        assert_eq!(read_all(&mut d, 15), b"00, OK,00,00\r");
        assert_eq!(cmd(&mut d, b"B-A 0 18 0"), "65, NO BLOCK,18,02\r");
        assert_eq!(
            cmd(&mut d, b"U1 2 0 36 0"),
            "66, ILLEGAL TRACK OR SECTOR,36,00\r"
        );
        for sa in 3..=6 {
            open(&mut d, sa, b"#");
        }
        assert_eq!(d.status_text(), "70, NO CHANNEL,00,00");
    }

    #[test]
    fn drive_code_commands_are_counted() {
        let mut d = dos_with_disk();
        assert_eq!(d.code, DriveCode::default());
        cmd(&mut d, b"M-W\x00\x05\x01\x60");
        assert_eq!(
            d.code,
            DriveCode {
                writes: 1,
                execs: 0
            }
        );
        cmd(&mut d, b"M-E\x00\x05");
        cmd(&mut d, b"B-E 2 0 18 0");
        assert_eq!(
            d.code,
            DriveCode {
                writes: 1,
                execs: 2
            }
        );
    }
}
