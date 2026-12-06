//! Asset ripper (#92): watches a running machine for a while and collects what the
//! VIC-II shows – character sets, bitmaps, sprites – and the music: the play routine is
//! found from the SID writes, and a PSID file is built from a snapshot of the memory
//! the player touches.
//!
//! The ripper never changes the machine it is given: it runs a clone (twice – the
//! second pass knows the play routine and records its memory). Everything here is
//! pure data; PNG encoding and files are the frontends' business.
//!
//! Graphics are sampled once per raster line in the display window (registers as they
//! are in the middle of the line), so raster splits contribute every mode and pointer
//! they show. Data is taken from the last line that showed it (a charset decrunched
//! while already on screen ends up complete).
//!
//! Music: a shadow call stack follows JSR/RTS and interrupt entries at instruction
//! boundaries. Each SID write votes for the outermost subroutine called inside the
//! innermost interrupt (or from the main program if there is none) – the classic
//! `JSR play` in the IRQ handler. That routine is accepted if it is called regularly
//! (1-16 times per frame, or at a steady CIA rate). The PSID's init is a generated stub
//! that puts back the bytes the player uses below $0800 (zero page etc.), the SID
//! registers and, for multi-speed tunes, the CIA 1 timer; the play routine then simply
//! continues where the original was.

use super::pla::Target;
use super::{C64, C64Bus};
use crate::cpu::table::{Access, Mode, OPCODES, Op};
use std::collections::BTreeMap;

/// Caps per kind (a program that rewrites its sprites every frame would otherwise
/// produce thousands).
pub const MAX_CHARSETS: usize = 16;
pub const MAX_BITMAPS: usize = 8;
pub const MAX_SPRITES: usize = 256;

/// What to rip.
#[derive(Clone, Debug)]
pub struct RipOptions {
    /// Frames to watch (graphics and music).
    pub frames: u32,
    /// Look for the music player and build a PSID.
    pub sid: bool,
    /// Name for the PSID header (program name); empty = "badline rip".
    pub name: String,
}

impl Default for RipOptions {
    fn default() -> Self {
        RipOptions {
            frames: 500,
            sid: true,
            name: String::new(),
        }
    }
}

/// A character set in use.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Charset {
    /// CPU address (VIC bank + offset).
    pub addr: u16,
    /// The VIC saw the character ROM there (bank 0/2, $1000-$1FFF).
    pub rom: bool,
    pub multicolor: bool,
    pub ecm: bool,
    /// $D021-$D024 at the last sighting.
    pub bg: [u8; 4],
    /// Most common color RAM value on the screen (foreground for the preview).
    pub fg: u8,
    /// 2048 bytes (ECM uses only the first 512).
    pub data: Vec<u8>,
    /// Raster lines it was shown on.
    pub lines: u32,
}

/// A bitmap in use.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Bitmap {
    pub bitmap_addr: u16,
    pub screen_addr: u16,
    pub multicolor: bool,
    /// 8000 bytes.
    pub bitmap: Vec<u8>,
    /// 1000 bytes video matrix.
    pub screen: Vec<u8>,
    /// 1000 color RAM nibbles.
    pub color: Vec<u8>,
    pub bg: u8,
    pub border: u8,
    pub lines: u32,
}

/// A sprite shape that was displayed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Sprite {
    /// CPU address of the 64-byte block.
    pub addr: u16,
    /// 63 bytes.
    pub data: Vec<u8>,
    pub multicolor: bool,
    pub color: u8,
    /// $D025/$D026.
    pub mc: [u8; 2],
    pub lines: u32,
}

/// The music player.
#[derive(Clone, Debug)]
pub struct SidRip {
    pub play: u16,
    /// Play calls per video frame (1 = VBI tune).
    pub calls_per_frame: f64,
    /// Load range of the snapshot (inclusive start, exclusive end, stub included).
    pub load: u16,
    pub end: u32,
    pub init: u16,
    /// Bytes below $0800 the init stub restores.
    pub restored: usize,
    /// The PSID file.
    pub psid: Vec<u8>,
    /// SID writes per play call during the second pass (for checks).
    pub calls: Vec<Vec<(u8, u8)>>,
    /// Chip registers the play routine reads (VIC, SID, CIAs): raster, timers or
    /// OSC3/ENV3 make a replay depend on timing and may let it drift from the original.
    pub io_reads: Vec<u16>,
}

/// Everything found.
#[derive(Clone, Debug, Default)]
pub struct Rip {
    pub frames: u32,
    pub charsets: Vec<Charset>,
    pub bitmaps: Vec<Bitmap>,
    pub sprites: Vec<Sprite>,
    pub sid: Option<SidRip>,
    /// Why there is no `sid` (when it was asked for).
    pub sid_error: Option<String>,
}

/// A paletted image (indices 0-15, the C64 colors).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Image {
    pub width: usize,
    pub height: usize,
    pub pixels: Vec<u8>,
}

impl Image {
    fn new(width: usize, height: usize, fill: u8) -> Image {
        Image {
            width,
            height,
            pixels: vec![fill; width * height],
        }
    }
    fn set(&mut self, x: usize, y: usize, c: u8) {
        if x < self.width && y < self.height {
            self.pixels[y * self.width + x] = c & 15;
        }
    }
}

/// Draw one 8×8 cell of text-mode graphics (hires or multicolor) at (x, y).
fn draw_cell(img: &mut Image, x: usize, y: usize, rows: &[u8], mc: bool, cols: [u8; 4]) {
    for (r, &b) in rows.iter().enumerate().take(8) {
        if mc {
            for p in 0..4 {
                let c = cols[(b >> (6 - 2 * p) & 3) as usize];
                img.set(x + 2 * p, y + r, c);
                img.set(x + 2 * p + 1, y + r, c);
            }
        } else {
            for p in 0..8 {
                let c = if b >> (7 - p) & 1 != 0 {
                    cols[1]
                } else {
                    cols[0]
                };
                img.set(x + p, y + r, c);
            }
        }
    }
}

impl Charset {
    /// All 256 characters, 32 per row (256×64), in the colors of the most common
    /// screen cell (multicolor sets in multicolor if that cell is one); ECM sets show
    /// their 64 shapes.
    pub fn sheet(&self) -> Image {
        let n: usize = if self.ecm { 64 } else { 256 };
        let rows = n.div_ceil(32);
        let mut img = Image::new(256, rows * 8, self.bg[0]);
        for ch in 0..n {
            let (x, y) = (ch % 32 * 8, ch / 32 * 8);
            let rows = &self.data[ch * 8..ch * 8 + 8];
            // Multicolor text decides per cell (color RAM bit 3): draw like the most
            // common cell on the screen.
            let mc = self.multicolor && self.fg & 8 != 0;
            let cols = if mc {
                [self.bg[0], self.bg[1], self.bg[2], self.fg & 7]
            } else {
                [self.bg[0], self.fg, 0, 0]
            };
            draw_cell(&mut img, x, y, rows, mc, cols);
        }
        img
    }

    /// PRG: load address + 2048 bytes.
    pub fn prg(&self) -> Vec<u8> {
        prg(self.addr, &self.data)
    }
}

impl Bitmap {
    /// The picture as the VIC shows it (320×200).
    pub fn image(&self) -> Image {
        let mut img = Image::new(320, 200, self.bg);
        for cell in 0..1000 {
            let (x, y) = (cell % 40 * 8, cell / 40 * 8);
            let rows = &self.bitmap[cell * 8..cell * 8 + 8];
            let s = self.screen[cell];
            let cols = if self.multicolor {
                [self.bg, s >> 4, s & 15, self.color[cell] & 15]
            } else {
                [s & 15, s >> 4, 0, 0]
            };
            draw_cell(&mut img, x, y, rows, self.multicolor, cols);
        }
        img
    }

    /// Multicolor: Koala Painter file (load $6000: bitmap, screen, color RAM, bg).
    /// Hires: PRG at $2000 with bitmap 8000 + screen 1000 + border byte.
    pub fn file(&self) -> Vec<u8> {
        let mut d = Vec::with_capacity(10003);
        d.extend_from_slice(&self.bitmap);
        d.extend_from_slice(&self.screen);
        if self.multicolor {
            d.extend(self.color.iter().map(|c| c & 15));
            d.push(self.bg);
            prg(0x6000, &d)
        } else {
            d.push(self.border);
            prg(0x2000, &d)
        }
    }

    /// File name extension for [`Bitmap::file`].
    pub fn extension(&self) -> &'static str {
        if self.multicolor { "koa" } else { "hires.prg" }
    }
}

impl Sprite {
    pub fn image(&self) -> Image {
        let mut img = Image::new(24, 21, 0);
        self.draw(&mut img, 0, 0);
        img
    }

    fn draw(&self, img: &mut Image, x0: usize, y0: usize) {
        for row in 0..21 {
            for byte in 0..3 {
                let b = self.data[row * 3 + byte];
                for p in 0..8 {
                    let x = x0 + byte * 8 + p;
                    let c = if self.multicolor {
                        match b >> (6 - (p & 6)) & 3 {
                            0 => continue,
                            1 => self.mc[0],
                            2 => self.color,
                            _ => self.mc[1],
                        }
                    } else if b >> (7 - p) & 1 != 0 {
                        self.color
                    } else {
                        continue;
                    };
                    img.set(x, y0 + row, c);
                }
            }
        }
    }
}

/// All sprites on one sheet: 8 per row, 26×23 cells (1 px gap) on `bg`.
pub fn sprite_sheet(sprites: &[Sprite], bg: u8) -> Image {
    let rows = sprites.len().div_ceil(8).max(1);
    let mut img = Image::new(8 * 26, rows * 23, bg);
    for (i, s) in sprites.iter().enumerate() {
        s.draw(&mut img, i % 8 * 26 + 1, i / 8 * 23 + 1);
    }
    img
}

/// A sheet background no sprite uses (black, dark grey, blue, white, … in that order).
pub fn sheet_background(sprites: &[Sprite]) -> u8 {
    let used = |c: u8| {
        sprites
            .iter()
            .any(|s| s.color == c || s.multicolor && s.mc.contains(&c))
    };
    [0u8, 11, 6, 1, 12, 9, 15, 2]
        .into_iter()
        .find(|&c| !used(c))
        .unwrap_or(0)
}

/// Raw sprite blocks (64 bytes each, SpritePad-style) in sheet order.
pub fn sprite_blocks(sprites: &[Sprite]) -> Vec<u8> {
    let mut d = Vec::with_capacity(sprites.len() * 64);
    for s in sprites {
        d.extend_from_slice(&s.data);
        d.push(0);
    }
    d
}

fn prg(addr: u16, data: &[u8]) -> Vec<u8> {
    let mut d = addr.to_le_bytes().to_vec();
    d.extend_from_slice(data);
    d
}

/// One entry of the shadow call stack.
#[derive(Clone, Copy, Debug)]
struct Frame {
    target: u16,
    /// Stack pointer before the call: the frame ends when S is back at or above it.
    sp_ret: u8,
    irq: bool,
}

/// Instruction-boundary bookkeeping shared by both passes.
#[derive(Default)]
struct Calls {
    stack: Vec<Frame>,
    prev: Option<(u16, u8, u8)>,
    /// Pushes per target.
    pushes: BTreeMap<u16, u32>,
    /// Cycle of every push per target (only for the watched target in pass 2).
    starts: Vec<u64>,
    watch: Option<u16>,
    /// A frame of the watched target ended at the last boundary.
    ended: bool,
}

impl Calls {
    /// At an instruction boundary: pop finished frames, push the call that just
    /// happened (JSR or interrupt entry).
    fn boundary(&mut self, c64: &C64) {
        let (pc, s) = (c64.cpu.pc, c64.cpu.s);
        self.ended = false;
        while let Some(f) = self.stack.last() {
            if s >= f.sp_ret {
                if Some(f.target) == self.watch && !f.irq {
                    self.ended = true;
                }
                self.stack.pop();
            } else {
                break;
            }
        }
        if let Some((ppc, ps, pop)) = self.prev
            && (ppc, ps) != (pc, s)
        {
            let jsr = pop == 0x20
                && s == ps.wrapping_sub(2)
                && pc
                    == u16::from_le_bytes([
                        c64.bus.peek(ppc.wrapping_add(1)),
                        c64.bus.peek(ppc.wrapping_add(2)),
                    ]);
            let irq = !jsr && self.entered_interrupt(c64);
            if jsr || irq {
                if self.stack.len() >= 256 {
                    // Stack tricks (return addresses pulled by hand): start over.
                    self.stack.clear();
                }
                self.stack.push(Frame {
                    target: pc,
                    sp_ret: ps,
                    irq,
                });
                if jsr {
                    *self.pushes.entry(pc).or_default() += 1;
                    if Some(pc) == self.watch {
                        self.starts.push(c64.cpu.cycles);
                    }
                }
            }
        }
        self.prev = Some((pc, s, c64.bus.peek(pc)));
    }

    /// The CPU went into an interrupt (or BRK) since the last boundary: the instruction
    /// decoded there did not run.
    fn entered_interrupt(&self, c64: &C64) -> bool {
        let (pc, s) = (c64.cpu.pc, c64.cpu.s);
        let vec = |a: u16| u16::from_le_bytes([c64.bus.peek(a), c64.bus.peek(a + 1)]);
        self.prev.is_some_and(|(_, ps, _)| {
            s == ps.wrapping_sub(3) && (pc == vec(0xFFFE) || pc == vec(0xFFFA))
        })
    }

    /// The outermost subroutine inside the innermost interrupt (main program if none).
    fn music_frame(&self) -> Option<u16> {
        let from = self.stack.iter().rposition(|f| f.irq).map_or(0, |i| i + 1);
        self.stack[from..].iter().find(|f| !f.irq).map(|f| f.target)
    }

    fn watched_active(&self) -> bool {
        self.watch
            .is_some_and(|w| self.stack.iter().any(|f| f.target == w && !f.irq))
    }
}

/// Observer of the CPU's data accesses. They are decoded per instruction from the
/// opcode table (operand bytes, pointers, effective address) instead of hooking the
/// bus, so the emulation's hot path stays untouched; stack and vector accesses and
/// dummy cycles are left out.
trait Tracer {
    /// `value`: for SID register writes the value written, else 0.
    fn access(&mut self, calls: &Calls, bus: &C64Bus, addr: u16, value: u8, write: bool);
}

/// Accesses of one instruction: (address, write).
pub(crate) type Insn = Vec<(u16, bool)>;

/// Decode the data accesses of the instruction at PC (registers as they are now).
pub(crate) fn decode(c64: &C64) -> Insn {
    let peek = |a: u16| c64.bus.peek(a);
    let pc = c64.cpu.pc;
    let opcode = peek(pc);
    let (op, mode) = OPCODES[opcode as usize];
    let len = crate::cpu::disasm::length(opcode);
    let mut v: Insn = (0..len).map(|i| (pc.wrapping_add(i), false)).collect();
    let b1 = peek(pc.wrapping_add(1));
    let w = u16::from_le_bytes([b1, peek(pc.wrapping_add(2))]);
    let (x, y) = (c64.cpu.x as u16, c64.cpu.y as u16);
    let zp_word = |p: u8| u16::from_le_bytes([peek(p as u16), peek(p.wrapping_add(1) as u16)]);
    let ea = match mode {
        Mode::Zp => Some(b1 as u16),
        Mode::ZpX => Some((b1 as u16 + x) & 0xFF),
        Mode::ZpY => Some((b1 as u16 + y) & 0xFF),
        Mode::Abs => Some(w),
        Mode::AbsX => Some(w.wrapping_add(x)),
        Mode::AbsY => Some(w.wrapping_add(y)),
        Mode::IndX => {
            let p = b1.wrapping_add(x as u8);
            v.push((p as u16, false));
            v.push((p.wrapping_add(1) as u16, false));
            Some(zp_word(p))
        }
        Mode::IndY => {
            v.push((b1 as u16, false));
            v.push((b1.wrapping_add(1) as u16, false));
            Some(zp_word(b1).wrapping_add(y))
        }
        Mode::Special if op == Op::JmpInd => {
            // The 6502 wraps the pointer's high byte fetch within the page.
            v.push((w, false));
            v.push(((w & 0xFF00) | (w.wrapping_add(1) & 0xFF), false));
            None
        }
        _ => None,
    };
    if let Some(a) = ea {
        match op.access() {
            Access::Read => v.push((a, false)),
            Access::Write => v.push((a, true)),
            Access::Rmw => {
                v.push((a, false));
                v.push((a, true));
            }
        }
    }
    v
}

/// Report a decoded instruction that has just run.
fn report<T: Tracer>(insn: &Insn, c64: &C64, calls: &Calls, tracer: &mut T) {
    let mut regs = None;
    for &(a, write) in insn {
        let value = if write && is_sid(&c64.bus, a, true) && (a & 0x1F) < 0x19 {
            regs.get_or_insert_with(|| sid_regs(&c64.bus.sid))[(a & 0x1F) as usize]
        } else {
            0
        };
        tracer.access(calls, &c64.bus, a, value, write);
    }
}

/// One cycle of `m` with instruction-level tracing; `pending` carries the decoded
/// instruction from boundary to boundary. True if a new instruction boundary was
/// processed before the cycle (`calls` updated).
fn traced_tick<T: Tracer>(
    m: &mut C64,
    calls: &mut Calls,
    pending: &mut Option<Insn>,
    tracer: &mut T,
) -> bool {
    let fresh = m.cpu.at_instruction_boundary()
        && calls
            .prev
            .is_none_or(|(pc, s, _)| (pc, s) != (m.cpu.pc, m.cpu.s));
    if fresh {
        if let Some(insn) = pending.take()
            && !calls.entered_interrupt(m)
        {
            report(&insn, m, calls, tracer);
        }
        calls.boundary(m);
        *pending = Some(decode(m));
    }
    m.tick();
    fresh
}

fn is_sid(bus: &C64Bus, addr: u16, write: bool) -> bool {
    addr & 0xFC00 == 0xD400
        && if write {
            bus.map.write[0xD] == Target::Io
        } else {
            bus.map.read[0xD] == Target::Io
        }
}

/// Pass 1 tracer: SID writes vote for the music routine.
#[derive(Default)]
struct Votes {
    votes: BTreeMap<u16, u32>,
    none: u32,
}

impl Tracer for Votes {
    fn access(&mut self, calls: &Calls, bus: &C64Bus, addr: u16, _value: u8, write: bool) {
        if write && is_sid(bus, addr, true) {
            match calls.music_frame() {
                Some(t) => *self.votes.entry(t).or_default() += 1,
                None => self.none += 1,
            }
        }
    }
}

const R: u8 = 1;
const W: u8 = 2;

/// Pass 2 tracer: memory the play routine touches, its SID writes per call.
struct Touch {
    touched: Vec<u8>,
    batch: Vec<(u8, u8)>,
    io_reads: std::collections::BTreeSet<u16>,
}

impl Tracer for Touch {
    fn access(&mut self, calls: &Calls, bus: &C64Bus, addr: u16, value: u8, write: bool) {
        if !calls.watched_active() {
            return;
        }
        if is_sid(bus, addr, write) && write {
            self.batch.push((addr as u8 & 0x1F, value));
            return;
        }
        let t = if write {
            bus.map.write[(addr >> 12) as usize]
        } else {
            bus.map.read[(addr >> 12) as usize]
        };
        if !write
            && t == Target::Io
            && ((0xD000..0xD400).contains(&addr)
                || (0xD400..0xD800).contains(&addr) && addr & 0x1F >= 0x19
                || (0xDC00..0xDE00).contains(&addr))
        {
            // Write-only SID registers read back as open bus.
            self.io_reads.insert(addr);
        }
        if addr > 1 && matches!(t, Target::Ram | Target::RamRomL | Target::RamRomH) {
            self.touched[addr as usize] |= if write { W } else { R };
        }
    }
}

/// VIC-side read of the bank (character ROM in banks 0/2 at $1000-$1FFF).
fn vic_read(bus: &C64Bus, bank: u16, a: u16) -> (u8, bool) {
    let a = a & 0x3FFF;
    if a & 0x3000 == 0x1000 && bank & 0x4000 == 0 {
        (bus.roms.chargen[(a & 0x0FFF) as usize], true)
    } else {
        (bus.ram[(bank | a) as usize], false)
    }
}

#[derive(Default)]
struct Gfx {
    charsets: Vec<Charset>,
    bitmaps: Vec<Bitmap>,
    sprites: Vec<Sprite>,
    /// Shape each sprite unit is showing (index into `sprites`).
    shown: [Option<usize>; 8],
}

impl Gfx {
    /// Sample the VIC state of the current raster line.
    fn sample(&mut self, bus: &C64Bus) {
        let v = &bus.vic;
        let line = v.line;
        let r = |i: usize| v.regs[i];
        let d011 = r(0x11);
        if !(0x30..=0xF7).contains(&line) || d011 & 0x10 == 0 {
            return;
        }
        let (d016, d018) = (r(0x16), r(0x18));
        let bank = bus.vic_bank();
        let ecm = d011 & 0x40 != 0;
        let bmm = d011 & 0x20 != 0;
        let mcm = d016 & 0x10 != 0;
        let screen = ((d018 as u16) & 0xF0) << 6;
        let color: Vec<u8> = bus.color[..1000].iter().map(|c| c & 15).collect();
        if !(ecm && (bmm || mcm)) {
            if bmm {
                let bm = ((d018 as u16) & 0x08) << 10;
                let key = (bank | bm, bank | screen, mcm);
                let i = self
                    .bitmaps
                    .iter()
                    .position(|b| (b.bitmap_addr, b.screen_addr, b.multicolor) == key);
                if i.is_some() || self.bitmaps.len() < MAX_BITMAPS {
                    let b = Bitmap {
                        bitmap_addr: key.0,
                        screen_addr: key.1,
                        multicolor: mcm,
                        bitmap: (0..8000).map(|o| vic_read(bus, bank, bm + o).0).collect(),
                        screen: (0..1000)
                            .map(|o| vic_read(bus, bank, screen + o).0)
                            .collect(),
                        color,
                        bg: r(0x21) & 15,
                        border: r(0x20) & 15,
                        lines: i.map_or(0, |i| self.bitmaps[i].lines) + 1,
                    };
                    match i {
                        Some(i) => self.bitmaps[i] = b,
                        None => self.bitmaps.push(b),
                    }
                }
            } else {
                let cs = ((d018 as u16) & 0x0E) << 10;
                let key = (bank | cs, mcm, ecm);
                let i = self
                    .charsets
                    .iter()
                    .position(|c| (c.addr, c.multicolor, c.ecm) == key);
                if i.is_some() || self.charsets.len() < MAX_CHARSETS {
                    let mut hist = [0u32; 16];
                    for &c in &color {
                        hist[c as usize] += 1;
                    }
                    let fg = (0..16).max_by_key(|&c| (hist[c], 16 - c)).unwrap_or(14) as u8;
                    let c = Charset {
                        addr: key.0,
                        rom: vic_read(bus, bank, cs).1,
                        multicolor: mcm,
                        ecm,
                        bg: [r(0x21) & 15, r(0x22) & 15, r(0x23) & 15, r(0x24) & 15],
                        fg,
                        data: (0..2048).map(|o| vic_read(bus, bank, cs + o).0).collect(),
                        lines: i.map_or(0, |i| self.charsets[i].lines) + 1,
                    };
                    match i {
                        Some(i) => self.charsets[i] = c,
                        None => self.charsets.push(c),
                    }
                }
            }
        }
        // Sprites whose Y range covers this line (the 8-bit compare wraps).
        let enable = r(0x15);
        for n in 0..8 {
            if enable >> n & 1 == 0 {
                continue;
            }
            let h = if r(0x17) >> n & 1 != 0 { 42 } else { 21 };
            let y = r(1 + 2 * n) as u16;
            let row = line.wrapping_sub(y) & 0xFF;
            if row >= h {
                continue;
            }
            if row != 1 {
                // Counted, but the shape is taken once per display, at its first line
                // (data rewritten while the sprite is shown would add junk shapes).
                if let Some(o) = self.shown[n].and_then(|i| self.sprites.get_mut(i)) {
                    o.lines += 1;
                }
                continue;
            }
            let ptr = vic_read(bus, bank, screen + 0x3F8 + n as u16).0 as u16;
            let addr = bank | ptr << 6;
            let data: Vec<u8> = (0..63)
                .map(|o| vic_read(bus, bank, (ptr << 6) + o).0)
                .collect();
            let s = Sprite {
                addr,
                data,
                multicolor: r(0x1C) >> n & 1 != 0,
                color: r(0x27 + n) & 15,
                mc: [r(0x25) & 15, r(0x26) & 15],
                lines: 1,
            };
            if let Some(i) = self
                .sprites
                .iter()
                .position(|o| o.addr == addr && o.data == s.data)
            {
                let o = &mut self.sprites[i];
                o.lines += 1;
                o.multicolor = s.multicolor;
                o.color = s.color;
                o.mc = s.mc;
                self.shown[n] = Some(i);
            } else if self.sprites.len() < MAX_SPRITES {
                self.shown[n] = Some(self.sprites.len());
                self.sprites.push(s);
            } else {
                self.shown[n] = None;
            }
        }
    }
}

/// Cycle of the line at which graphics are sampled (middle of the display window).
const SAMPLE_CYCLE: u8 = 36;

/// Rip what `c64` shows and plays over the next `opts.frames` frames (on clones; `c64`
/// stays as it is).
pub fn rip(c64: &C64, opts: &RipOptions) -> Rip {
    let frames = opts.frames.max(1);
    let mut gfx = Gfx::default();
    let mut calls = Calls::default();
    let mut votes = Votes::default();
    let mut pending = None;
    let start_cycles = c64.cpu.cycles;
    let mut m = c64.clone();
    let line_cycles = m.bus.vic.timing().cycles as u64;
    let end = start_cycles + frames as u64 * m.bus.vic.timing().lines as u64 * line_cycles;
    while m.cpu.cycles < end {
        traced_tick(&mut m, &mut calls, &mut pending, &mut votes);
        let v = &m.bus.vic;
        if v.cycle == SAMPLE_CYCLE {
            gfx.sample(&m.bus);
        }
    }
    let cycles = m.cpu.cycles - start_cycles;
    // Empty shapes (border blockers, cleared buffers) are no assets.
    gfx.sprites.retain(|s| s.data.iter().any(|&b| b != 0));
    let mut rip = Rip {
        frames,
        charsets: gfx.charsets,
        bitmaps: gfx.bitmaps,
        sprites: gfx.sprites,
        sid: None,
        sid_error: None,
    };
    if opts.sid {
        match find_play(&votes.votes, votes.none, &calls.pushes, frames)
            .and_then(|play| rip_sid(c64, frames, play, cycles, opts))
        {
            Ok(s) => rip.sid = Some(s),
            Err(e) => rip.sid_error = Some(e),
        }
    }
    rip
}

/// The play routine from the votes of pass 1.
fn find_play(
    votes: &BTreeMap<u16, u32>,
    none: u32,
    pushes: &BTreeMap<u16, u32>,
    frames: u32,
) -> Result<u16, String> {
    let total: u32 = votes.values().sum::<u32>() + none;
    if total == 0 {
        return Err("no SID writes while watching".into());
    }
    let (&play, &n) = votes
        .iter()
        .max_by_key(|&(&a, &n)| (n, std::cmp::Reverse(a)))
        .ok_or(
            "the SID is written outside any subroutine (player inlined into the interrupt handler)",
        )?;
    if (n as f64) < 0.8 * total as f64 {
        return Err(format!(
            "no single play routine: ${play:04X} does {} % of the SID writes",
            n as u64 * 100 / total as u64
        ));
    }
    let per_frame = pushes.get(&play).copied().unwrap_or(0) as f64 / frames as f64;
    if !(0.5..=16.5).contains(&per_frame) {
        return Err(format!(
            "${play:04X} is called {per_frame:.2} times per frame (digi player or one-shot)"
        ));
    }
    Ok(play)
}

/// What pass 2 sees of the play routine.
struct Watch {
    batches: Vec<Vec<(u8, u8)>>,
    touched: Vec<u8>,
    /// RAM and SID registers right after the last completed call.
    snap: Option<(Vec<u8>, [u8; 0x19])>,
    /// Cycle of every call.
    starts: Vec<u64>,
    io_reads: Vec<u16>,
}

fn watch_play(c64: &C64, play: u16, frames: u32) -> Watch {
    let mut m = c64.clone();
    let mut calls = Calls {
        watch: Some(play),
        ..Calls::default()
    };
    let mut t = Touch {
        touched: vec![0u8; 0x10000],
        batch: Vec::new(),
        io_reads: Default::default(),
    };
    let mut batches: Vec<Vec<(u8, u8)>> = Vec::new();
    let mut snap = None;
    let mut pending = None;
    let timing = m.bus.vic.timing();
    let end = m.cpu.cycles + frames as u64 * timing.lines as u64 * timing.cycles as u64;
    while m.cpu.cycles < end {
        // The boundary's first cycle (an opcode fetch) has run: RAM is still the state
        // the call left.
        if traced_tick(&mut m, &mut calls, &mut pending, &mut t) && calls.ended {
            batches.push(std::mem::take(&mut t.batch));
            snap = Some((m.bus.ram.to_vec(), sid_regs(&m.bus.sid)));
        }
    }
    Watch {
        batches,
        touched: t.touched,
        snap,
        starts: calls.starts,
        io_reads: t.io_reads.into_iter().collect(),
    }
}

/// The SID writes of every completed call of `play` over the next `frames` frames of
/// `c64` (on a clone) – to compare a ripped tune with the original.
pub fn play_calls(c64: &C64, play: u16, frames: u32) -> Vec<Vec<(u8, u8)>> {
    watch_play(c64, play, frames).batches
}

/// Pass 2: memory of the play routine, snapshot after its last call, PSID.
fn rip_sid(
    c64: &C64,
    frames: u32,
    play: u16,
    cycles: u64,
    opts: &RipOptions,
) -> Result<SidRip, String> {
    // One frame more than pass 1: the last call should complete.
    let w = watch_play(c64, play, frames + 1);
    let (ram, regs) = w
        .snap
        .ok_or_else(|| format!("${play:04X} never returned"))?;
    // Zero page the program changed since boot: the player may need bytes it only
    // touches after the window (set up by its init).
    let mut touched = w.touched;
    if let Some(zp) = booted_zero_page(c64) {
        for a in 2..0x100 {
            if ram[a] != zp[a] {
                touched[a] |= R;
            }
        }
    }
    let calls_per_frame = w.starts.len() as f64 / (frames + 1) as f64;
    // Play interval in cycles: the average over the window keeps the tempo of players
    // that skip calls (a PAL-adjusted tune called in 4 of 5 frames).
    let gap = match (w.starts.first(), w.starts.last()) {
        (Some(a), Some(b)) if w.starts.len() > 1 => (b - a) / (w.starts.len() as u64 - 1),
        _ => cycles / frames as u64,
    };
    let t = c64.bus.vic.timing();
    let frame_cycles = t.lines as u64 * t.cycles as u64;
    let vbi = gap.abs_diff(frame_cycles) <= frame_cycles / 100;
    build_psid(
        &ram,
        &touched,
        &regs,
        play,
        if vbi { None } else { Some(gap) },
        t.clock_hz != super::PAL_CLOCK_HZ,
        c64.bus.sid.model() == super::sid::SidModel::Mos8580,
        opts,
    )
    .map(|(psid, load, end, init, restored)| SidRip {
        play,
        calls_per_frame,
        load,
        end,
        init,
        restored,
        psid,
        calls: w.batches,
        io_reads: w.io_reads,
    })
}

/// Zero page of a freshly booted machine with the same ROMs (`None` without working
/// ROMs).
fn booted_zero_page(c64: &C64) -> Option<Vec<u8>> {
    let mut f = C64::new(c64.bus.roms.clone());
    f.run_until_ready(5_000_000)
        .then(|| f.bus.ram[..0x100].to_vec())
}

/// SID registers $D400-$D418 as last written (from the chip state).
fn sid_regs(sid: &super::sid::Sid) -> [u8; 0x19] {
    let mut r = [0u8; 0x19];
    for (i, v) in sid.voices.iter().enumerate() {
        let b = i * 7;
        r[b] = v.freq as u8;
        r[b + 1] = (v.freq >> 8) as u8;
        r[b + 2] = v.pw as u8;
        r[b + 3] = (v.pw >> 8) as u8 & 0x0F;
        r[b + 4] = v.ctrl;
        r[b + 5] = v.ad;
        r[b + 6] = v.sr;
    }
    r[0x15] = (sid.fc & 7) as u8;
    r[0x16] = (sid.fc >> 3) as u8;
    r[0x17] = sid.res_filt;
    r[0x18] = sid.mode_vol;
    r
}

/// A page is worth extending the load range into if it holds anything but one value.
/// Pages still holding the power-on pattern were never written.
fn busy(ram: &[u8], page: usize) -> bool {
    let a = page << 8;
    let p = &ram[a..a + 0x100];
    p.iter().any(|&b| b != p[0])
        && p.iter()
            .enumerate()
            .any(|(i, &b)| b != super::power_on_ram((a + i) as u16))
}

/// The PSID: (file, load, end, init, restored bytes).
#[allow(clippy::too_many_arguments)]
fn build_psid(
    ram: &[u8],
    touched: &[u8],
    regs: &[u8; 0x19],
    play: u16,
    cia_gap: Option<u64>,
    ntsc: bool,
    mos8580: bool,
    opts: &RipOptions,
) -> Result<(Vec<u8>, u16, u32, u16, usize), String> {
    let used = |a: usize| touched[a] != 0;
    let high: Vec<usize> = (0x0800..0x10000).filter(|&a| used(a)).collect();
    let (Some(&first), Some(&last)) = (high.first(), high.last()) else {
        return Err("the play routine uses no memory above $0800".into());
    };
    if (play as usize) < 0x0800 {
        return Err(format!("play routine ${play:04X} lies below $0800"));
    }
    // Pages the player reaches later (song data further on) usually sit right next to
    // the ones it touched: extend over busy neighbours.
    let mut lo_page = first >> 8;
    while lo_page > 0x08 && busy(ram, lo_page - 1) && !(0xD0..0xE0).contains(&(lo_page - 1)) {
        lo_page -= 1;
    }
    let mut hi_page = last >> 8;
    while hi_page < 0xFF && busy(ram, hi_page + 1) && !(0xD0..0xE0).contains(&(hi_page + 1)) {
        hi_page += 1;
    }
    let lo = (lo_page << 8).min(first);
    let hi = (hi_page << 8 | 0xFF).max(last);
    // Bytes below $0800 the player uses (not the CPU stack page).
    let restore: Vec<(u16, u8)> = (2..0x0800)
        .filter(|&a| used(a) && !(0x100..0x200).contains(&a))
        .map(|a| (a as u16, ram[a]))
        .collect();
    let stub = init_stub(&restore, regs, cia_gap);
    // Stub after the data if it fits (not under I/O), else in front of it.
    let after = hi + 1;
    let (load, init, data) =
        if after + stub.len() <= 0x10000 && !(after < 0xE000 && after + stub.len() > 0xD000) {
            let mut d = ram[lo..=hi].to_vec();
            let init = after as u16;
            d.extend_from_slice(&relocate(&stub, init));
            (lo as u16, init, d)
        } else if lo >= 0x0800 + stub.len() && !(lo > 0xD000 && lo - stub.len() < 0xE000) {
            let init = (lo - stub.len()) as u16;
            let mut d = relocate(&stub, init);
            d.extend_from_slice(&ram[lo..=hi]);
            (init, init, d)
        } else {
            return Err("no room for the init stub next to the player".into());
        };
    let end = load as u32 + data.len() as u32;
    // A free page for the host's driver: below the tune if possible.
    let (start_page, page_len) = free_pages(touched, load as usize, end as usize);
    let mut f = vec![0u8; 0x7C];
    f[0..4].copy_from_slice(b"PSID");
    f[4..6].copy_from_slice(&2u16.to_be_bytes());
    f[6..8].copy_from_slice(&0x7Cu16.to_be_bytes());
    // Load address 0: taken from the data's first two bytes.
    f[0x0A..0x0C].copy_from_slice(&init.to_be_bytes());
    f[0x0C..0x0E].copy_from_slice(&play.to_be_bytes());
    f[0x0E..0x10].copy_from_slice(&1u16.to_be_bytes());
    f[0x10..0x12].copy_from_slice(&1u16.to_be_bytes());
    let speed: u32 = if cia_gap.is_some() { 1 } else { 0 };
    f[0x12..0x16].copy_from_slice(&speed.to_be_bytes());
    let name = if opts.name.is_empty() {
        "badline rip"
    } else {
        opts.name.as_str()
    };
    for (i, b) in name.bytes().filter(|b| b.is_ascii()).take(31).enumerate() {
        f[0x16 + i] = b;
    }
    f[0x36..0x36 + 7].copy_from_slice(b"<?>\0\0\0\0");
    let clock = if ntsc { 2u16 } else { 1 };
    let model = if mos8580 { 2u16 } else { 1 };
    f[0x76..0x78].copy_from_slice(&(clock << 2 | model << 4).to_be_bytes());
    f[0x78] = start_page;
    f[0x79] = page_len;
    f.extend_from_slice(&load.to_le_bytes());
    f.extend_from_slice(&data);
    Ok((f, load, end, init, restore.len()))
}

/// Largest run of pages in $0400-$CFFF outside the tune that the player never touched.
fn free_pages(touched: &[u8], load: usize, end: usize) -> (u8, u8) {
    let free = |p: usize| {
        let (a, b) = (p << 8, (p + 1) << 8);
        (b <= load || a >= end) && touched[a..b].iter().all(|&t| t == 0)
    };
    let mut best = (0usize, 0usize);
    let mut p = 0x04;
    while p < 0xD0 {
        if free(p) {
            let s = p;
            while p < 0xD0 && free(p) {
                p += 1;
            }
            if p - s > best.1 {
                best = (s, p - s);
            }
        } else {
            p += 1;
        }
    }
    (best.0 as u8, best.1.min(255) as u8)
}

/// The init stub (position-independent but for nothing: only immediates and absolute
/// stores to fixed addresses, ends in RTS).
fn init_stub(restore: &[(u16, u8)], regs: &[u8; 0x19], cia_gap: Option<u64>) -> Vec<u8> {
    let mut c = Vec::new();
    let sta = |c: &mut Vec<u8>, a: u16| {
        if a < 0x100 {
            c.extend_from_slice(&[0x85, a as u8]);
        } else {
            c.extend_from_slice(&[0x8D, a as u8, (a >> 8) as u8]);
        }
    };
    // Bank I/O in (the stub never lives under it), remember the caller's $01.
    c.extend_from_slice(&[0xA5, 0x01, 0x48, 0xA9, 0x35]);
    sta(&mut c, 0x01);
    for &(a, v) in restore {
        c.extend_from_slice(&[0xA9, v]);
        sta(&mut c, a);
    }
    // SID: per voice everything but the control register, then the controls, filter
    // and volume last.
    for v in 0..3 {
        for r in [0, 1, 2, 3, 5, 6] {
            c.extend_from_slice(&[0xA9, regs[v * 7 + r]]);
            sta(&mut c, 0xD400 + (v * 7 + r) as u16);
        }
    }
    for r in [4usize, 11, 18, 0x15, 0x16, 0x17, 0x18] {
        c.extend_from_slice(&[0xA9, regs[r]]);
        sta(&mut c, 0xD400 + r as u16);
    }
    if let Some(gap) = cia_gap {
        let latch = (gap.clamp(2, 0x10000) - 1) as u16;
        c.extend_from_slice(&[0xA9, latch as u8]);
        sta(&mut c, 0xDC04);
        c.extend_from_slice(&[0xA9, (latch >> 8) as u8]);
        sta(&mut c, 0xDC05);
        c.extend_from_slice(&[0xA9, 0x11]);
        sta(&mut c, 0xDC0E);
    }
    c.extend_from_slice(&[0x68]);
    sta(&mut c, 0x01);
    c.push(0x60);
    c
}

/// The stub has no absolute references into itself.
fn relocate(stub: &[u8], _at: u16) -> Vec<u8> {
    stub.to_vec()
}

impl Rip {
    /// Human-readable summary (one line per item).
    pub fn summary(&self) -> String {
        let mut s = format!("watched {} frames\n", self.frames);
        for c in &self.charsets {
            s += &format!(
                "charset ${:04X}{}{}{} – {} lines\n",
                c.addr,
                if c.rom { " (character ROM)" } else { "" },
                if c.multicolor { " multicolor" } else { "" },
                if c.ecm { " ECM" } else { "" },
                c.lines
            );
        }
        for b in &self.bitmaps {
            s += &format!(
                "bitmap ${:04X} screen ${:04X} {} – {} lines\n",
                b.bitmap_addr,
                b.screen_addr,
                if b.multicolor { "multicolor" } else { "hires" },
                b.lines
            );
        }
        if !self.sprites.is_empty() {
            s += &format!("{} sprite shapes\n", self.sprites.len());
        }
        match (&self.sid, &self.sid_error) {
            (Some(m), _) => {
                s += &format!(
                    "music: play ${:04X}, {:.2} calls/frame, PSID ${:04X}-${:04X}, init stub ${:04X}, {} low-memory bytes restored\n",
                    m.play,
                    m.calls_per_frame,
                    m.load,
                    m.end - 1,
                    m.init,
                    m.restored
                );
                if !m.io_reads.is_empty() {
                    let regs: Vec<String> =
                        m.io_reads.iter().map(|a| format!("${a:04X}")).collect();
                    s += &format!(
                        "music: the player reads {} – a replay can drift from the original\n",
                        regs.join(" ")
                    );
                }
            }
            (None, Some(e)) => s += &format!("music: none ({e})\n"),
            _ => {}
        }
        s
    }
}
