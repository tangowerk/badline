//! CBM DOS 2.6 file system on a D64 sector image: BAM, directory, block chains,
//! 1541-style allocation (file interleave 10, directory interleave 3, tracks allocated
//! outward from track 18). Written from the D64/1541 format documentation.

use crate::media::d64::{offset, sectors};

/// Directory track.
pub const DIR_TRACK: u8 = 18;
/// Last track with a BAM entry in the standard 1541 BAM.
const BAM_TRACKS: u8 = 35;
const FILE_INTERLEAVE: u8 = 10;
const DIR_INTERLEAVE: u8 = 3;

/// File types (low 3 bits of the directory type byte).
pub const DEL: u8 = 0;
pub const SEQ: u8 = 1;
pub const PRG: u8 = 2;
pub const USR: u8 = 3;
pub const REL: u8 = 4;

/// A DOS error code (see [`super::dos`] for the messages).
pub type Code = u8;

/// One directory entry.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    /// Name without the $A0 padding (PETSCII).
    pub name: Vec<u8>,
    /// Raw type byte: bit 7 closed, bit 6 locked, bits 0-2 file type.
    pub kind: u8,
    pub first: (u8, u8),
    pub blocks: u16,
    /// REL: side-sector chain start and record length.
    pub side: (u8, u8),
    pub reclen: u8,
    /// Where the entry lives: directory sector and slot 0-7.
    pub slot: (u8, u8, u8),
}

impl Entry {
    pub fn ftype(&self) -> u8 {
        self.kind & 7
    }
    pub fn closed(&self) -> bool {
        self.kind & 0x80 != 0
    }
    pub fn locked(&self) -> bool {
        self.kind & 0x40 != 0
    }
}

/// A D64 image with its optional error-info bytes.
#[derive(Clone, Debug)]
pub struct Image {
    pub data: Vec<u8>,
    pub tracks: u8,
    pub errors: Option<Vec<u8>>,
}

fn total_sectors(tracks: u8) -> usize {
    (1..=tracks).map(|t| sectors(t) as usize).sum()
}

impl Image {
    /// Parse a D64 (35/40/42 tracks, with or without error bytes).
    pub fn from_d64(data: &[u8]) -> Result<Self, String> {
        for t in [35u8, 40, 42] {
            let n = total_sectors(t);
            if data.len() == n * 256 {
                return Ok(Image {
                    data: data.to_vec(),
                    tracks: t,
                    errors: None,
                });
            }
            if data.len() == n * 257 {
                return Ok(Image {
                    data: data[..n * 256].to_vec(),
                    tracks: t,
                    errors: Some(data[n * 256..].to_vec()),
                });
            }
        }
        Err(format!("not a D64 image ({} bytes)", data.len()))
    }

    /// An unformatted 35-track disk.
    pub fn blank() -> Self {
        Image {
            data: vec![0; total_sectors(35) * 256],
            tracks: 35,
            errors: None,
        }
    }

    /// The image as D64 bytes (error bytes appended if the image had them).
    pub fn to_d64(&self) -> Vec<u8> {
        let mut v = self.data.clone();
        if let Some(e) = &self.errors {
            v.extend_from_slice(e);
        }
        v
    }

    pub fn valid(&self, t: u8, s: u8) -> bool {
        t >= 1 && t <= self.tracks && s < sectors(t)
    }

    /// Read a block; error-info bytes turn into DOS read errors (20-29).
    pub fn read(&self, t: u8, s: u8) -> Result<&[u8], Code> {
        if !self.valid(t, s) {
            return Err(66);
        }
        let o = offset(t, s);
        if let Some(e) = &self.errors {
            let code = e[o / 256];
            if (2..=11).contains(&code) {
                return Err(18 + code);
            }
        }
        Ok(&self.data[o..o + 256])
    }

    pub fn write(&mut self, t: u8, s: u8, block: &[u8]) -> Result<(), Code> {
        if !self.valid(t, s) {
            return Err(66);
        }
        let o = offset(t, s);
        self.data[o..o + 256].copy_from_slice(&block[..256]);
        if let Some(e) = &mut self.errors {
            e[o / 256] = 1;
        }
        Ok(())
    }

    fn block(&self, t: u8, s: u8) -> &[u8] {
        let o = offset(t, s);
        &self.data[o..o + 256]
    }

    fn block_mut(&mut self, t: u8, s: u8) -> &mut [u8] {
        let o = offset(t, s);
        &mut self.data[o..o + 256]
    }

    /// A formatted disk has a BAM pointing at the directory.
    pub fn formatted(&self) -> bool {
        self.read(DIR_TRACK, 0)
            .map(|b| b[0] == DIR_TRACK && b.iter().any(|&x| x != 0))
            .unwrap_or(false)
    }

    // ---- BAM ----

    fn bam_entry(&self, t: u8) -> Option<usize> {
        (1..=BAM_TRACKS)
            .contains(&t)
            .then(|| offset(DIR_TRACK, 0) + 4 * t as usize)
    }

    pub fn is_free(&self, t: u8, s: u8) -> bool {
        match self.bam_entry(t) {
            Some(e) => self.data[e + 1 + (s / 8) as usize] & (1 << (s % 8)) != 0,
            None => false,
        }
    }

    fn set_free(&mut self, t: u8, s: u8, free: bool) {
        let Some(e) = self.bam_entry(t) else { return };
        let bit = 1 << (s % 8);
        let byte = &mut self.data[e + 1 + (s / 8) as usize];
        let was = *byte & bit != 0;
        if was == free {
            return;
        }
        if free {
            *byte |= bit;
            self.data[e] = self.data[e].wrapping_add(1);
        } else {
            *byte &= !bit;
            self.data[e] = self.data[e].wrapping_sub(1);
        }
    }

    pub fn allocate(&mut self, t: u8, s: u8) {
        self.set_free(t, s, false);
    }

    pub fn free(&mut self, t: u8, s: u8) {
        self.set_free(t, s, true);
    }

    fn track_free(&self, t: u8) -> u8 {
        self.bam_entry(t).map_or(0, |e| self.data[e])
    }

    /// "BLOCKS FREE" (track 18 is not counted).
    pub fn blocks_free(&self) -> u16 {
        (1..=BAM_TRACKS)
            .filter(|&t| t != DIR_TRACK)
            .map(|t| self.track_free(t) as u16)
            .sum()
    }

    /// First free sector on `t` from `start` on (cyclic), allocated.
    fn take_on_track(&mut self, t: u8, start: u8) -> Option<u8> {
        let n = sectors(t);
        if self.track_free(t) == 0 {
            return None;
        }
        (0..n)
            .map(|i| (start + i) % n)
            .find(|&s| self.is_free(t, s))
            .inspect(|&s| {
                self.allocate(t, s);
            })
    }

    /// First block of a new file: the nearest track to the directory with room.
    fn alloc_first(&mut self) -> Option<(u8, u8)> {
        for d in 1..BAM_TRACKS {
            for t in [DIR_TRACK.wrapping_sub(d), DIR_TRACK + d] {
                if (1..=BAM_TRACKS).contains(&t)
                    && let Some(s) = self.take_on_track(t, 0)
                {
                    return Some((t, s));
                }
            }
        }
        None
    }

    /// Next block of a file after (t, s): same track at the interleave, else the next
    /// track away from the directory, then the other half of the disk.
    fn alloc_next(&mut self, t: u8, s: u8) -> Option<(u8, u8)> {
        let n = sectors(t);
        if let Some(s) = self.take_on_track(t, (s + FILE_INTERLEAVE) % n) {
            return Some((t, s));
        }
        let down = t < DIR_TRACK;
        let mut order: Vec<u8> = if down {
            (1..t).rev().chain(DIR_TRACK + 1..=BAM_TRACKS).collect()
        } else {
            (t + 1..=BAM_TRACKS).chain((1..DIR_TRACK).rev()).collect()
        };
        order.retain(|&x| x != DIR_TRACK);
        for nt in order {
            let start = s % sectors(nt);
            if let Some(ns) = self.take_on_track(nt, start) {
                return Some((nt, ns));
            }
        }
        None
    }

    // ---- directory ----

    /// Disk name, ID and DOS type as shown in the directory header (raw bytes $90-$AA).
    pub fn header(&self) -> [u8; 27] {
        let mut h = [0xA0; 27];
        if let Ok(b) = self.read(DIR_TRACK, 0) {
            h.copy_from_slice(&b[0x90..0xAB]);
        }
        h
    }

    /// Directory sectors in chain order (loop-protected).
    fn dir_chain(&self) -> Vec<(u8, u8)> {
        let mut out = Vec::new();
        let (mut t, mut s) = match self.read(DIR_TRACK, 0) {
            Ok(b) => (b[0], b[1]),
            Err(_) => return out,
        };
        while t != 0 && self.valid(t, s) && out.len() < 64 && !out.contains(&(t, s)) {
            out.push((t, s));
            let b = self.block(t, s);
            (t, s) = (b[0], b[1]);
        }
        out
    }

    /// All used directory entries (type byte ≠ 0) in directory order.
    pub fn entries(&self) -> Vec<Entry> {
        let mut out = Vec::new();
        for (t, s) in self.dir_chain() {
            let b = self.block(t, s);
            for i in 0..8u8 {
                let e = &b[32 * i as usize..][..32];
                if e[2] == 0 {
                    continue;
                }
                let name: Vec<u8> = e[5..21]
                    .iter()
                    .copied()
                    .take_while(|&c| c != 0xA0)
                    .collect();
                out.push(Entry {
                    name,
                    kind: e[2],
                    first: (e[3], e[4]),
                    blocks: u16::from_le_bytes([e[30], e[31]]),
                    side: (e[21], e[22]),
                    reclen: e[23],
                    slot: (t, s, i),
                });
            }
        }
        out
    }

    /// Follow a block chain from `first`; returns the data bytes.
    pub fn read_chain(&self, first: (u8, u8)) -> Result<Vec<u8>, Code> {
        let mut out = Vec::new();
        let (mut t, mut s) = first;
        let mut n = 0;
        loop {
            let b = self.read(t, s)?;
            n += 1;
            if n > 800 {
                return Err(66);
            }
            if b[0] == 0 {
                let end = (b[1] as usize + 1).clamp(2, 256);
                out.extend_from_slice(&b[2..end]);
                return Ok(out);
            }
            out.extend_from_slice(&b[2..]);
            (t, s) = (b[0], b[1]);
        }
    }

    /// Blocks of a chain (for freeing / validating), stops at the first bad link.
    fn chain_blocks(&self, first: (u8, u8)) -> Vec<(u8, u8)> {
        let mut out = Vec::new();
        let (mut t, mut s) = first;
        while self.valid(t, s) && out.len() < 800 && !out.contains(&(t, s)) {
            out.push((t, s));
            let b = self.block(t, s);
            if b[0] == 0 {
                break;
            }
            (t, s) = (b[0], b[1]);
        }
        out
    }

    /// A free directory slot, extending the directory chain if needed.
    fn free_slot(&mut self) -> Result<(u8, u8, u8), Code> {
        let chain = self.dir_chain();
        for &(t, s) in &chain {
            let b = self.block(t, s);
            if let Some(i) = (0..8u8).find(|&i| b[32 * i as usize + 2] == 0) {
                return Ok((t, s, i));
            }
        }
        let &(lt, ls) = chain.last().ok_or(72u8)?;
        let ns = self
            .take_on_track(DIR_TRACK, (ls + DIR_INTERLEAVE) % sectors(DIR_TRACK))
            .ok_or(72u8)?;
        let link = self.block_mut(lt, ls);
        link[0] = DIR_TRACK;
        link[1] = ns;
        let b = self.block_mut(DIR_TRACK, ns);
        b.fill(0);
        b[1] = 0xFF;
        Ok((DIR_TRACK, ns, 0))
    }

    fn entry_bytes(&mut self, slot: (u8, u8, u8)) -> &mut [u8] {
        let b = self.block_mut(slot.0, slot.1);
        &mut b[32 * slot.2 as usize..][..32]
    }

    /// Write `data` as a new closed file. Fails with 72 DISK FULL (nothing changed).
    pub fn create(&mut self, name: &[u8], ftype: u8, data: &[u8]) -> Result<(), Code> {
        let backup = self.data.clone();
        let r = self.create_inner(name, ftype, data);
        if r.is_err() {
            self.data = backup;
        }
        r
    }

    fn create_inner(&mut self, name: &[u8], ftype: u8, data: &[u8]) -> Result<(), Code> {
        let slot = self.free_slot()?;
        let chunks: Vec<&[u8]> = if data.is_empty() {
            vec![&[][..]]
        } else {
            data.chunks(254).collect()
        };
        let mut ts = Vec::with_capacity(chunks.len());
        let mut cur = self.alloc_first().ok_or(72u8)?;
        ts.push(cur);
        for _ in 1..chunks.len() {
            cur = self.alloc_next(cur.0, cur.1).ok_or(72u8)?;
            ts.push(cur);
        }
        for (k, chunk) in chunks.iter().enumerate() {
            let (t, s) = ts[k];
            let mut block = [0u8; 256];
            match ts.get(k + 1) {
                Some(&(nt, ns)) => {
                    block[0] = nt;
                    block[1] = ns;
                }
                None => block[1] = chunk.len() as u8 + 1,
            }
            block[2..2 + chunk.len()].copy_from_slice(chunk);
            self.write(t, s, &block)?;
        }
        let e = self.entry_bytes(slot);
        e[2..].fill(0);
        e[2] = 0x80 | ftype;
        e[3] = ts[0].0;
        e[4] = ts[0].1;
        e[5..21].fill(0xA0);
        for (d, &c) in e[5..21].iter_mut().zip(name) {
            *d = c;
        }
        let n = ts.len() as u16;
        e[30..32].copy_from_slice(&n.to_le_bytes());
        Ok(())
    }

    /// Delete a file (frees its blocks, incl. REL side sectors).
    pub fn scratch(&mut self, e: &Entry) {
        let mut blocks = self.chain_blocks(e.first);
        if e.ftype() == REL {
            blocks.extend(self.chain_blocks(e.side));
        }
        for (t, s) in blocks {
            self.free(t, s);
        }
        self.entry_bytes(e.slot)[2] = 0;
    }

    pub fn rename(&mut self, e: &Entry, name: &[u8]) {
        let b = self.entry_bytes(e.slot);
        b[5..21].fill(0xA0);
        for (d, &c) in b[5..21].iter_mut().zip(name) {
            *d = c;
        }
    }

    /// NEW: `id` = full format (all blocks cleared), `None` = clear the directory only.
    pub fn format(&mut self, name: &[u8], id: Option<[u8; 2]>) -> Result<(), Code> {
        let old_id = match id {
            Some(id) => {
                self.data.fill(0);
                if let Some(e) = &mut self.errors {
                    e.fill(1);
                }
                id
            }
            None => {
                if !self.formatted() {
                    return Err(21);
                }
                let h = self.header();
                [h[0x12], h[0x13]]
            }
        };
        let bam = self.block_mut(DIR_TRACK, 0);
        bam.fill(0);
        bam[0] = DIR_TRACK;
        bam[1] = 1;
        bam[2] = 0x41;
        bam[0x90..0xAB].fill(0xA0);
        for (d, &c) in bam[0x90..0xA0].iter_mut().zip(name) {
            *d = c;
        }
        bam[0xA2] = old_id[0];
        bam[0xA3] = old_id[1];
        bam[0xA5] = b'2';
        bam[0xA6] = b'A';
        for t in 1..=BAM_TRACKS {
            for s in 0..sectors(t) {
                // set_free counts; start from 0 free.
                self.set_free(t, s, true);
            }
        }
        self.allocate(DIR_TRACK, 0);
        self.allocate(DIR_TRACK, 1);
        let d = self.block_mut(DIR_TRACK, 1);
        d.fill(0);
        d[1] = 0xFF;
        Ok(())
    }

    /// VALIDATE: rebuild the BAM from the chains of all closed files; unclosed files
    /// are deleted.
    pub fn validate(&mut self) -> Result<(), Code> {
        if !self.formatted() {
            return Err(21);
        }
        let entries = self.entries();
        let dir = self.dir_chain();
        for t in 1..=BAM_TRACKS {
            for s in 0..sectors(t) {
                self.set_free(t, s, true);
            }
        }
        self.allocate(DIR_TRACK, 0);
        for (t, s) in dir {
            self.allocate(t, s);
        }
        for e in entries {
            if !e.closed() {
                self.entry_bytes(e.slot)[2] = 0;
                continue;
            }
            let mut blocks = self.chain_blocks(e.first);
            if e.ftype() == REL {
                blocks.extend(self.chain_blocks(e.side));
            }
            for (t, s) in blocks {
                self.allocate(t, s);
            }
        }
        Ok(())
    }
}

/// Side sectors per REL file and data blocks per side sector (1541 DOS 2.6).
const REL_SIDES: usize = 6;
const REL_PER_SIDE: usize = 120;

/// An open relative file: all record bytes in memory, written back block by block
/// ([`Image::rel_store`]) after every change.
#[derive(Clone, Debug)]
pub struct Rel {
    pub reclen: u8,
    /// Record bytes; `data.len()` is a multiple of `reclen`.
    pub data: Vec<u8>,
    slot: (u8, u8, u8),
    blocks: Vec<(u8, u8)>,
    sides: Vec<(u8, u8)>,
}

impl Rel {
    /// Placeholder while a file is being stored.
    pub fn empty() -> Self {
        Rel {
            reclen: 1,
            data: Vec::new(),
            slot: (0, 0, 0),
            blocks: Vec::new(),
            sides: Vec::new(),
        }
    }

    pub fn records(&self) -> usize {
        self.data.len() / self.reclen as usize
    }

    pub fn record(&self, n: usize) -> &[u8] {
        let l = self.reclen as usize;
        &self.data[n * l..(n + 1) * l]
    }

    pub fn record_mut(&mut self, n: usize) -> &mut [u8] {
        let l = self.reclen as usize;
        &mut self.data[n * l..(n + 1) * l]
    }

    /// Grow to at least `n` records like the DOS: whole blocks, every record that fits
    /// completely is an empty record ($FF, then zeros).
    pub fn expand(&mut self, n: usize) -> Result<(), Code> {
        let l = self.reclen as usize;
        if n <= self.records() {
            return Ok(());
        }
        let blocks = (n * l).div_ceil(254);
        if blocks > REL_SIDES * REL_PER_SIDE {
            return Err(52);
        }
        let total = blocks * 254 / l;
        for _ in self.records()..total {
            self.data.push(0xFF);
            self.data.extend(std::iter::repeat_n(0, l - 1));
        }
        Ok(())
    }
}

impl Image {
    /// Create an empty relative file: one side sector and one data block of empty
    /// records.
    pub fn rel_create(&mut self, name: &[u8], reclen: u8) -> Result<Rel, Code> {
        let backup = self.data.clone();
        let r = (|| {
            let slot = self.free_slot()?;
            let first = self.alloc_first().ok_or(72u8)?;
            let mut rel = Rel {
                reclen,
                data: Vec::new(),
                slot,
                blocks: vec![first],
                sides: Vec::new(),
            };
            rel.expand(1)?;
            let e = self.entry_bytes(slot);
            e[2..].fill(0);
            e[2] = 0x80 | REL;
            e[5..21].fill(0xA0);
            for (d, &c) in e[5..21].iter_mut().zip(name) {
                *d = c;
            }
            e[23] = reclen;
            self.rel_store(&mut rel)?;
            Ok(rel)
        })();
        if r.is_err() {
            self.data = backup;
        }
        r
    }

    /// Load a relative file (data blocks from the side sectors).
    pub fn rel_open(&self, e: &Entry) -> Result<Rel, Code> {
        let reclen = e.reclen;
        if reclen == 0 {
            return Err(50);
        }
        let mut sides = Vec::new();
        let mut blocks = Vec::new();
        let (mut t, mut s) = e.side;
        while t != 0 && sides.len() < REL_SIDES {
            let b = self.read(t, s)?;
            sides.push((t, s));
            let end = if b[0] == 0 { b[1] as usize + 1 } else { 256 };
            for &[bt, bs] in b[16..end.clamp(16, 256)].as_chunks::<2>().0 {
                if bt != 0 {
                    blocks.push((bt, bs));
                }
            }
            (t, s) = (b[0], b[1]);
        }
        if blocks.is_empty() {
            blocks = self.chain_blocks(e.first);
        }
        let mut data = Vec::with_capacity(blocks.len() * 254);
        for (i, &(t, s)) in blocks.iter().enumerate() {
            let b = self.read(t, s)?;
            if i + 1 == blocks.len() && b[0] == 0 {
                data.extend_from_slice(&b[2..(b[1] as usize + 1).clamp(2, 256)]);
            } else {
                data.extend_from_slice(&b[2..]);
            }
        }
        data.truncate(data.len() / reclen as usize * reclen as usize);
        Ok(Rel {
            reclen,
            data,
            slot: e.slot,
            blocks,
            sides,
        })
    }

    /// Write a relative file back: data blocks (allocating new ones after the last),
    /// side sectors and the directory entry's block count.
    pub fn rel_store(&mut self, rel: &mut Rel) -> Result<(), Code> {
        let need = rel.data.len().div_ceil(254).max(1);
        let backup = self.data.clone();
        let r = self.rel_store_inner(rel, need);
        if r.is_err() {
            self.data = backup;
        }
        r
    }

    fn rel_store_inner(&mut self, rel: &mut Rel, need: usize) -> Result<(), Code> {
        let nsides = need.div_ceil(REL_PER_SIDE);
        if nsides > REL_SIDES {
            return Err(52);
        }
        let (mut blocks, mut sides) = (rel.blocks.clone(), rel.sides.clone());
        while blocks.len() < need || sides.len() < nsides {
            let &(t, s) = blocks.last().or(sides.last()).ok_or(72u8)?;
            let next = self.alloc_next(t, s).ok_or(72u8)?;
            // A new side sector comes before the data blocks it points to.
            if sides.len() < (blocks.len() + 1).div_ceil(REL_PER_SIDE).min(nsides)
                || blocks.len() >= need
            {
                sides.push(next);
            } else {
                blocks.push(next);
            }
        }
        for (i, &(t, s)) in blocks.iter().enumerate() {
            let mut b = [0u8; 256];
            let chunk =
                &rel.data[(i * 254).min(rel.data.len())..((i + 1) * 254).min(rel.data.len())];
            match blocks.get(i + 1) {
                Some(&(nt, ns)) => {
                    b[0] = nt;
                    b[1] = ns;
                }
                None => b[1] = (chunk.len() + 1) as u8,
            }
            b[2..2 + chunk.len()].copy_from_slice(chunk);
            self.write(t, s, &b)?;
        }
        for (k, &(t, s)) in sides.iter().enumerate() {
            let mut b = [0u8; 256];
            let ptrs = &blocks[k * REL_PER_SIDE..((k + 1) * REL_PER_SIDE).min(blocks.len())];
            match sides.get(k + 1) {
                Some(&(nt, ns)) => {
                    b[0] = nt;
                    b[1] = ns;
                }
                None => b[1] = (16 + 2 * ptrs.len() - 1) as u8,
            }
            b[2] = k as u8;
            b[3] = rel.reclen;
            for (j, &(st, ss)) in sides.iter().enumerate() {
                b[4 + 2 * j] = st;
                b[5 + 2 * j] = ss;
            }
            for (j, &(bt, bs)) in ptrs.iter().enumerate() {
                b[16 + 2 * j] = bt;
                b[17 + 2 * j] = bs;
            }
            self.write(t, s, &b)?;
        }
        let e = self.entry_bytes(rel.slot);
        e[3] = blocks[0].0;
        e[4] = blocks[0].1;
        e[21] = sides[0].0;
        e[22] = sides[0].1;
        e[23] = rel.reclen;
        e[30..32].copy_from_slice(&((blocks.len() + sides.len()) as u16).to_le_bytes());
        rel.blocks = blocks;
        rel.sides = sides;
        Ok(())
    }

    /// B-A: allocate (t, s); if it is in use, `Err((65, t, s))` with the next free block
    /// after it (same track upward, then the following tracks; 0/0 if none).
    pub fn block_allocate(&mut self, t: u8, s: u8) -> Result<(), (Code, u8, u8)> {
        if !self.valid(t, s) {
            return Err((66, t, s));
        }
        if self.is_free(t, s) {
            self.allocate(t, s);
            return Ok(());
        }
        let mut next = (s + 1..sectors(t))
            .map(|x| (t, x))
            .find(|&(t, x)| self.is_free(t, x));
        if next.is_none() {
            next = (t + 1..=BAM_TRACKS)
                .flat_map(|nt| (0..sectors(nt)).map(move |x| (nt, x)))
                .find(|&(nt, x)| self.is_free(nt, x));
        }
        let (nt, ns) = next.unwrap_or((0, 0));
        Err((65, nt, ns))
    }

    /// B-F: mark (t, s) free.
    pub fn block_free(&mut self, t: u8, s: u8) -> Result<(), (Code, u8, u8)> {
        if !self.valid(t, s) {
            return Err((66, t, s));
        }
        self.free(t, s);
        Ok(())
    }
}

/// CBM name match: `?` any one character, `*` the rest; names compare up to 16 chars.
pub fn matches(pattern: &[u8], name: &[u8]) -> bool {
    let mut i = 0;
    loop {
        match (pattern.get(i), name.get(i)) {
            (Some(b'*'), _) => return true,
            (None, None) => return true,
            (Some(b'?'), Some(_)) => {}
            (Some(p), Some(n)) if p == n => {}
            _ => return i >= 16,
        }
        i += 1;
    }
}

crate::fields!(Image {
    data,
    tracks,
    errors
});
crate::fields!(Rel {
    reclen,
    data,
    slot,
    blocks,
    sides
});

impl crate::state::Blank for Rel {
    fn blank() -> Self {
        Rel::empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fresh() -> Image {
        let mut img = Image::blank();
        img.format(b"TEST", Some(*b"ID")).unwrap();
        img
    }

    #[test]
    fn format_gives_664_blocks() {
        let img = fresh();
        assert!(img.formatted());
        assert_eq!(img.blocks_free(), 664);
        assert!(img.entries().is_empty());
        assert_eq!(&img.header()[..4], b"TEST");
        assert_eq!(&img.header()[0x12..0x14], b"ID");
    }

    #[test]
    fn create_read_scratch() {
        let mut img = fresh();
        let data: Vec<u8> = (0..1000u32).map(|i| i as u8).collect();
        img.create(b"HELLO", PRG, &data).unwrap();
        let e = &img.entries()[0];
        assert_eq!(e.name, b"HELLO");
        assert_eq!(e.blocks, 4);
        assert_eq!(e.first.0, 17);
        assert_eq!(img.read_chain(e.first).unwrap(), data);
        assert_eq!(img.blocks_free(), 660);
        let e = e.clone();
        img.scratch(&e);
        assert_eq!(img.blocks_free(), 664);
        assert!(img.entries().is_empty());
    }

    #[test]
    fn many_files_extend_directory_and_validate() {
        let mut img = fresh();
        for i in 0..20u8 {
            img.create(&[b'F', b'0' + i / 10, b'0' + i % 10], SEQ, &[i; 300])
                .unwrap();
        }
        assert_eq!(img.entries().len(), 20);
        assert_eq!(img.blocks_free(), 664 - 40);
        let before = img.data.clone();
        img.validate().unwrap();
        assert_eq!(img.data, before, "BAM consistent");
    }

    #[test]
    fn disk_full_leaves_image_unchanged() {
        let mut img = fresh();
        let before = img.data.clone();
        assert_eq!(img.create(b"BIG", PRG, &vec![1; 254 * 665]), Err(72));
        assert_eq!(img.data, before);
        img.create(b"FITS", PRG, &vec![1; 254 * 664]).unwrap();
        assert_eq!(img.blocks_free(), 0);
    }

    #[test]
    fn patterns() {
        assert!(matches(b"*", b"ANY"));
        assert!(matches(b"H?LLO", b"HELLO"));
        assert!(matches(b"HE*", b"HELLO"));
        assert!(!matches(b"HELLO", b"HELL"));
        assert!(!matches(b"HELL", b"HELLO"));
        assert!(matches(b"", b""));
    }
}
