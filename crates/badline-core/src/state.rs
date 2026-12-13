//! Savestates: a binary chunk format for the whole machine (decisions: SPEC
//! "Decisions (M9 savestates)").
//!
//! Every stateful type implements [`Field`], one function for both directions: on save it
//! appends its fields, on load it overwrites them. Struct impls destructure exhaustively
//! ([`fields!`](crate::fields)), so a new field breaks the build until it is saved. Lazy
//! parts (CIA quiet ticks, SID catch-up, VIC deferred windows, drive run-ahead) are saved
//! verbatim with their pending state – saving never syncs anything, so it cannot change
//! the run.
//!
//! File layout: magic, format version, machine kind, emulator version, then the
//! lz4-compressed payload of chunks (tag, chunk version, length, body). Only the same
//! format version loads; every chunk must be consumed exactly.

use std::collections::VecDeque;
use std::fmt;
use std::sync::Arc;

/// File magic.
pub const MAGIC: [u8; 8] = *b"BLSTATE\x1a";
/// Format version: bump on any change of the saved layout.
/// 3: VIC-II model (`Vic::model`).
/// 4: NTSC machines (VIC models 6567R8/R56A/8562; the clock is derived from the
/// model after loading).
/// 5: sprite multicolor pair state after mid-sprite MxMC switches (`vic::SpPairs`).
/// 6: modem (#77, chunk `MODM`).
/// 7: joystick extra buttons on the POT lines (`PotDevice::Buttons`, M25).
/// 8: cartridge freeze (`Cartridge::nmi`, Retro Replay `frozen`/`ar` – #135).
/// 9: WiC64 (#61, chunk `WIC6`).
/// 10: extra SID chips (dual/triple SID, chunk `SIDX`).
/// 11: parallel cable + DolphinDOS drive expansion (`drive::ExpSlot`, `ParSlot`).
pub const FORMAT_VERSION: u32 = 11;
/// Oldest format that still loads; fields added since read as their default
/// (see [`Snap::format`]).
pub const MIN_FORMAT_VERSION: u32 = 2;
/// Version of every chunk (one global version, kept per chunk for diagnostics).
const CHUNK_VERSION: u16 = 1;

/// Which machine a state file holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MachineKind {
    C64 = 0,
    Bare = 1,
}

/// Why a state could not be loaded.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StateError {
    /// Not a badline state file.
    BadMagic,
    /// Saved with another format version.
    Version { found: u32, saved_by: String },
    /// The file holds another machine kind.
    Machine { found: u8 },
    /// Damaged or inconsistent data.
    Corrupt(String),
}

impl fmt::Display for StateError {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            StateError::BadMagic => f.write_str("not a badline state file"),
            StateError::Version { found, saved_by } => write!(
                f,
                "state format {found} (saved by badline {saved_by}) – this build reads formats {MIN_FORMAT_VERSION}-{FORMAT_VERSION}"
            ),
            StateError::Machine { found } => {
                let name = match found {
                    0 => "C64",
                    1 => "bare 6510",
                    _ => "unknown",
                };
                write!(f, "the state holds a {name} machine")
            }
            StateError::Corrupt(m) => write!(f, "damaged state file: {m}"),
        }
    }
}

impl std::error::Error for StateError {}

/// Serializer/deserializer in one: the direction is fixed at construction.
pub struct Snap {
    buf: Vec<u8>,
    pos: usize,
    load: bool,
    err: Option<String>,
    /// Format version of the data (the current one when saving).
    format: u32,
}

impl Snap {
    fn saver() -> Self {
        Snap {
            buf: Vec::with_capacity(1 << 20),
            pos: 0,
            load: false,
            err: None,
            format: FORMAT_VERSION,
        }
    }

    fn loader(buf: Vec<u8>, format: u32) -> Self {
        Snap {
            buf,
            pos: 0,
            load: true,
            err: None,
            format,
        }
    }

    /// Format version of the data: fields added in a later format skip themselves
    /// when loading an older file.
    pub fn format(&self) -> u32 {
        self.format
    }

    /// True while loading.
    pub fn loading(&self) -> bool {
        self.load
    }

    /// Record a load error (the first one wins); reads after it return zeros.
    pub fn fail(&mut self, msg: impl Into<String>) {
        if self.err.is_none() {
            self.err = Some(msg.into());
        }
        self.pos = self.buf.len();
    }

    fn remaining(&self) -> usize {
        self.buf.len() - self.pos
    }

    /// Save or load raw bytes.
    pub fn bytes(&mut self, b: &mut [u8]) {
        if !self.load {
            self.buf.extend_from_slice(b);
        } else if self.remaining() >= b.len() {
            b.copy_from_slice(&self.buf[self.pos..self.pos + b.len()]);
            self.pos += b.len();
        } else {
            self.fail("unexpected end of data");
            b.fill(0);
        }
    }

    /// Save or load a length; on load checked against the remaining data (every
    /// element takes at least one byte) so corrupt input cannot allocate huge buffers.
    pub fn len(&mut self, n: usize) -> usize {
        let mut v = n as u64;
        v.field(self);
        if self.load && v > self.remaining() as u64 {
            self.fail(format!("length {v} exceeds the remaining data"));
            return 0;
        }
        v as usize
    }

    /// Save or load an enum discriminant; `count` = number of variants.
    pub fn tag(&mut self, t: u8, count: u8) -> u8 {
        let mut v = t;
        v.field(self);
        if self.load && v >= count {
            self.fail(format!("enum tag {v} out of range (< {count})"));
            return 0;
        }
        v
    }

    /// A chunk: tag, version, length, body. On load the tag and version must match
    /// and the body must be consumed exactly.
    pub fn chunk(&mut self, tag: [u8; 4], body: impl FnOnce(&mut Snap)) {
        let name = String::from_utf8_lossy(&tag).into_owned();
        if !self.load {
            self.buf.extend_from_slice(&tag);
            self.buf.extend_from_slice(&CHUNK_VERSION.to_le_bytes());
            let at = self.buf.len();
            self.buf.extend_from_slice(&[0; 8]);
            body(self);
            let len = (self.buf.len() - at - 8) as u64;
            self.buf[at..at + 8].copy_from_slice(&len.to_le_bytes());
            return;
        }
        let mut t = [0u8; 4];
        self.bytes(&mut t);
        let mut ver = 0u16;
        ver.field(self);
        let mut len = 0u64;
        len.field(self);
        if self.err.is_some() {
            return;
        }
        if t != tag {
            let found = String::from_utf8_lossy(&t).into_owned();
            self.fail(format!("expected chunk {name}, found {found}"));
            return;
        }
        if ver != CHUNK_VERSION {
            self.fail(format!("chunk {name} has version {ver}"));
            return;
        }
        if len > self.remaining() as u64 {
            self.fail(format!("chunk {name} is truncated"));
            return;
        }
        let end = self.pos + len as usize;
        // Reads must not run into the next chunk.
        let rest = self.buf.split_off(end);
        body(self);
        let consumed = self.pos;
        self.buf.extend_from_slice(&rest);
        if self.err.is_none() && consumed != end {
            let left = end - consumed;
            self.fail(format!("chunk {name}: {left} bytes left over"));
        } else if self.err.is_some() {
            self.pos = self.buf.len();
        }
    }
}

/// A value that can be saved and loaded in place.
pub trait Field {
    fn field(&mut self, s: &mut Snap);

    /// Slices of `Self` (overridden by `u8` for a bulk copy).
    fn field_slice(v: &mut [Self], s: &mut Snap)
    where
        Self: Sized,
    {
        for x in v {
            x.field(s);
        }
    }
}

/// A placeholder value that loading overwrites (for `Option`/`Vec` elements).
pub trait Blank {
    fn blank() -> Self;
}

macro_rules! prim {
    ($($t:ty),*) => {$(
        impl Field for $t {
            #[inline]
            fn field(&mut self, s: &mut Snap) {
                let mut b = self.to_le_bytes();
                s.bytes(&mut b);
                if s.load {
                    *self = <$t>::from_le_bytes(b);
                }
            }
        }
        impl Blank for $t {
            fn blank() -> Self {
                0 as $t
            }
        }
    )*};
}
prim!(u16, u32, u64, i8, i16, i32, i64, f32, f64);

impl Field for u8 {
    fn field(&mut self, s: &mut Snap) {
        s.bytes(std::slice::from_mut(self));
    }
    fn field_slice(v: &mut [u8], s: &mut Snap) {
        s.bytes(v);
    }
}

impl Blank for u8 {
    fn blank() -> Self {
        0
    }
}

impl Field for bool {
    fn field(&mut self, s: &mut Snap) {
        let mut b = *self as u8;
        b.field(s);
        if s.load {
            if b > 1 {
                s.fail(format!("bool value {b}"));
            }
            *self = b == 1;
        }
    }
}

impl Blank for bool {
    fn blank() -> Self {
        false
    }
}

impl Field for usize {
    fn field(&mut self, s: &mut Snap) {
        let mut v = *self as u64;
        v.field(s);
        if s.load {
            match usize::try_from(v) {
                Ok(x) => *self = x,
                Err(_) => s.fail("usize out of range"),
            }
        }
    }
}

impl Blank for usize {
    fn blank() -> Self {
        0
    }
}

impl<T: Field, const N: usize> Field for [T; N] {
    fn field(&mut self, s: &mut Snap) {
        T::field_slice(self, s);
    }
}

impl<T: Blank, const N: usize> Blank for [T; N] {
    fn blank() -> Self {
        std::array::from_fn(|_| T::blank())
    }
}

impl<T: Field + ?Sized> Field for Box<T> {
    fn field(&mut self, s: &mut Snap) {
        (**self).field(s);
    }
}

impl<T: Blank> Blank for Box<T> {
    fn blank() -> Self {
        Box::new(T::blank())
    }
}

impl<T: Field + Clone> Field for Arc<T> {
    fn field(&mut self, s: &mut Snap) {
        if s.load {
            Arc::make_mut(self).field(s);
        } else if let Some(v) = Arc::get_mut(self) {
            v.field(s);
        } else {
            // Saving never changes the value; work on a clone only if shared.
            let mut v = (**self).clone();
            v.field(s);
        }
    }
}

impl<T: Blank> Blank for Arc<T> {
    fn blank() -> Self {
        Arc::new(T::blank())
    }
}

impl<T: Field + Blank> Field for Option<T> {
    fn field(&mut self, s: &mut Snap) {
        let mut some = self.is_some();
        some.field(s);
        if s.load {
            if !some {
                *self = None;
                return;
            }
            if self.is_none() {
                *self = Some(T::blank());
            }
        }
        if let Some(v) = self {
            v.field(s);
        }
    }
}

impl<T> Blank for Option<T> {
    fn blank() -> Self {
        None
    }
}

impl<T: Field + Blank> Field for Vec<T> {
    fn field(&mut self, s: &mut Snap) {
        let n = s.len(self.len());
        if s.load {
            self.clear();
            self.resize_with(n, T::blank);
        }
        T::field_slice(self, s);
    }
}

impl<T> Blank for Vec<T> {
    fn blank() -> Self {
        Vec::new()
    }
}

impl<T: Field + Blank> Field for VecDeque<T> {
    fn field(&mut self, s: &mut Snap) {
        let n = s.len(self.len());
        if s.load {
            self.clear();
            self.resize_with(n, T::blank);
        }
        for x in self.iter_mut() {
            x.field(s);
        }
    }
}

impl<T> Blank for VecDeque<T> {
    fn blank() -> Self {
        VecDeque::new()
    }
}

impl Field for String {
    fn field(&mut self, s: &mut Snap) {
        let mut b = std::mem::take(self).into_bytes();
        b.field(s);
        match String::from_utf8(b) {
            Ok(v) => *self = v,
            Err(_) => s.fail("invalid UTF-8 string"),
        }
    }
}

impl Blank for String {
    fn blank() -> Self {
        String::new()
    }
}

macro_rules! tuple {
    ($($n:tt $t:ident),*) => {
        impl<$($t: Field),*> Field for ($($t,)*) {
            fn field(&mut self, s: &mut Snap) {
                $( self.$n.field(s); )*
            }
        }
        impl<$($t: Blank),*> Blank for ($($t,)*) {
            fn blank() -> Self {
                ($($t::blank(),)*)
            }
        }
    };
}
tuple!(0 A, 1 B);
tuple!(0 A, 1 B, 2 C);
tuple!(0 A, 1 B, 2 C, 3 D);
tuple!(0 A, 1 B, 2 C, 3 D, 4 E, 5 F, 6 G, 7 H, 8 I, 9 J);

/// `impl Field` for a struct by exhaustive destructuring: every field is listed, a new
/// field fails to compile until it is added here.
#[doc(hidden)]
#[macro_export]
macro_rules! fields {
    ($t:ident { $($f:ident),* $(,)? }) => {
        impl $crate::state::Field for $t {
            fn field(&mut self, s: &mut $crate::state::Snap) {
                let $t { $($f),* } = self;
                $( $crate::state::Field::field($f, s); )*
            }
        }
    };
}

/// `impl Field + Blank` for a fieldless enum (saved as its index; blank = first variant).
#[doc(hidden)]
#[macro_export]
macro_rules! unit_enum {
    ($t:ident { $first:ident $(, $v:ident)* $(,)? }) => {
        impl $crate::state::Field for $t {
            fn field(&mut self, s: &mut $crate::state::Snap) {
                const ALL: &[$t] = &[$t::$first $(, $t::$v)*];
                // Exhaustiveness check: a new variant fails to compile here.
                let _ = |x: $t| match x { $t::$first $(| $t::$v)* => () };
                let idx = ALL.iter().position(|v| v == self).unwrap_or(0) as u8;
                let t = s.tag(idx, ALL.len() as u8);
                if s.loading() {
                    *self = ALL[t as usize];
                }
            }
        }
        impl $crate::state::Blank for $t {
            fn blank() -> Self {
                $t::$first
            }
        }
    };
}

/// Save a machine into a state file (header + compressed chunks).
pub fn save(kind: MachineKind, body: impl FnOnce(&mut Snap)) -> Vec<u8> {
    let mut s = Snap::saver();
    body(&mut s);
    let packed = lz4_flex::block::compress_prepend_size(&s.buf);
    let version = env!("CARGO_PKG_VERSION").as_bytes();
    let mut out = Vec::with_capacity(packed.len() + 32);
    out.extend_from_slice(&MAGIC);
    out.extend_from_slice(&FORMAT_VERSION.to_le_bytes());
    out.push(kind as u8);
    out.push(version.len() as u8);
    out.extend_from_slice(version);
    out.extend_from_slice(&packed);
    out
}

/// The machine kind a state file holds (header check only: magic and format version).
pub fn kind(data: &[u8]) -> Result<MachineKind, StateError> {
    if data.len() < 14 || data[..8] != MAGIC {
        return Err(StateError::BadMagic);
    }
    let found = u32::from_le_bytes(data[8..12].try_into().unwrap());
    if !(MIN_FORMAT_VERSION..=FORMAT_VERSION).contains(&found) {
        let vlen = data[13] as usize;
        let saved_by = data
            .get(14..14 + vlen)
            .map(|v| String::from_utf8_lossy(v).into_owned())
            .unwrap_or_default();
        return Err(StateError::Version { found, saved_by });
    }
    match data[12] {
        0 => Ok(MachineKind::C64),
        1 => Ok(MachineKind::Bare),
        k => Err(StateError::Machine { found: k }),
    }
}

/// Load a state file into a machine prepared by the caller.
pub fn load(
    data: &[u8],
    kind: MachineKind,
    body: impl FnOnce(&mut Snap),
) -> Result<(), StateError> {
    if data.len() < 14 || data[..8] != MAGIC {
        return Err(StateError::BadMagic);
    }
    let found = u32::from_le_bytes(data[8..12].try_into().unwrap());
    let vlen = data[13] as usize;
    let Some(vbytes) = data.get(14..14 + vlen) else {
        return Err(StateError::Corrupt("truncated header".into()));
    };
    if !(MIN_FORMAT_VERSION..=FORMAT_VERSION).contains(&found) {
        let saved_by = String::from_utf8_lossy(vbytes).into_owned();
        return Err(StateError::Version { found, saved_by });
    }
    if data[12] != kind as u8 {
        return Err(StateError::Machine { found: data[12] });
    }
    let raw = lz4_flex::block::decompress_size_prepended(&data[14 + vlen..])
        .map_err(|e| StateError::Corrupt(format!("decompression: {e}")))?;
    let mut s = Snap::loader(raw, found);
    body(&mut s);
    if s.err.is_none() && s.remaining() != 0 {
        s.err = Some(format!("{} bytes after the last chunk", s.remaining()));
    }
    match s.err {
        Some(e) => Err(StateError::Corrupt(e)),
        None => Ok(()),
    }
}

/// The chunks of a state file as (tag, body) – for diagnostics (which component differs).
pub fn chunks(data: &[u8]) -> Result<Vec<(String, Vec<u8>)>, StateError> {
    if data.len() < 14 || data[..8] != MAGIC {
        return Err(StateError::BadMagic);
    }
    let vlen = data[13] as usize;
    let packed = data
        .get(14 + vlen..)
        .ok_or_else(|| StateError::Corrupt("truncated header".into()))?;
    let raw = lz4_flex::block::decompress_size_prepended(packed)
        .map_err(|e| StateError::Corrupt(format!("decompression: {e}")))?;
    let mut out = Vec::new();
    let mut pos = 0;
    while pos + 14 <= raw.len() {
        let tag = String::from_utf8_lossy(&raw[pos..pos + 4]).into_owned();
        let len = u64::from_le_bytes(raw[pos + 6..pos + 14].try_into().unwrap()) as usize;
        let body = raw
            .get(pos + 14..pos + 14 + len)
            .ok_or_else(|| StateError::Corrupt(format!("chunk {tag} is truncated")))?;
        out.push((tag, body.to_vec()));
        pos += 14 + len;
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Debug, PartialEq, Default)]
    struct Demo {
        a: u8,
        b: Vec<u16>,
        c: Option<String>,
        d: (bool, i64),
        e: [u32; 3],
    }
    fields!(Demo { a, b, c, d, e });

    fn roundtrip(v: &mut Demo) -> Demo {
        let bytes = save(MachineKind::Bare, |s| s.chunk(*b"DEMO", |s| v.field(s)));
        let mut out = Demo::default();
        load(&bytes, MachineKind::Bare, |s| {
            s.chunk(*b"DEMO", |s| out.field(s))
        })
        .unwrap();
        out
    }

    #[test]
    fn values_round_trip() {
        let mut v = Demo {
            a: 7,
            b: vec![1, 2, 65535],
            c: Some("héllo".into()),
            d: (true, -5),
            e: [1, 2, 3],
        };
        let out = roundtrip(&mut v);
        assert_eq!(out, v);
    }

    #[test]
    fn errors_are_reported() {
        let mut v = Demo::default();
        let bytes = save(MachineKind::Bare, |s| s.chunk(*b"DEMO", |s| v.field(s)));
        assert_eq!(
            load(&bytes, MachineKind::C64, |_| {}),
            Err(StateError::Machine { found: 1 })
        );
        assert_eq!(
            load(b"nope", MachineKind::Bare, |_| {}),
            Err(StateError::BadMagic)
        );
        assert_eq!(kind(&bytes), Ok(MachineKind::Bare));
        assert_eq!(kind(b"nope"), Err(StateError::BadMagic));
        let mut old = bytes.clone();
        old[8] = 0;
        assert!(matches!(
            kind(&old),
            Err(StateError::Version { found: 0, .. })
        ));
        assert!(matches!(
            load(&old, MachineKind::Bare, |_| {}),
            Err(StateError::Version { found: 0, .. })
        ));
        // Wrong chunk tag, and a reader that consumes less than was written.
        let r = load(&bytes, MachineKind::Bare, |s| s.chunk(*b"XXXX", |_| {}));
        assert!(matches!(r, Err(StateError::Corrupt(_))), "{r:?}");
        let r = load(&bytes, MachineKind::Bare, |s| {
            s.chunk(*b"DEMO", |s| {
                let mut a = 0u8;
                a.field(s);
            })
        });
        assert!(matches!(r, Err(StateError::Corrupt(m)) if m.contains("left over")));
    }
}
