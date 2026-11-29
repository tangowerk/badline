//! VIC-II 6569R3 (PAL), cycle-stepped.
//!
//! Model (after Christian Bauer's VIC-II article): 63 cycles × 312 lines, cycles are
//! numbered 1..=63 like in the article. Each φ2 cycle is split into
//! [`Vic::phi1`] (φ1 memory access, sequencer, BA, 8 output pixels) before the CPU's
//! bus access and [`Vic::phi2`] (c-access) after it.
//!
//! Output: a raw 504×312 framebuffer of 4-bit color indices covering the whole line
//! (63 cycles × 8 pixels) including blanking. Column 0 is the first pixel of cycle 1,
//! which is sprite X coordinate $194. Register writes by the CPU (φ2 of cycle n) become
//! visible with the first pixel of cycle n+1 (X ≡ 4 mod 8, i.e. mid-character with
//! XSCROLL=0) (verify against x64sc screenshots in M5).
//!
//! Not yet: sprites (M4b; p-accesses are performed, s-accesses and sprite BA are not),
//! light pen, collisions.

/// Cycles per raster line (PAL 6569).
pub const CYCLES_PER_LINE: u8 = 63;
/// Raster lines per frame (PAL 6569).
pub const LINES: u16 = 312;
/// Raw framebuffer width: 63 cycles × 8 pixels.
pub const FB_WIDTH: usize = CYCLES_PER_LINE as usize * 8;
/// Raw framebuffer height: all raster lines.
pub const FB_HEIGHT: usize = LINES as usize;
/// Sprite X coordinate of framebuffer column 0 (first pixel of cycle 1).
pub const X_ORIGIN: u16 = 0x194;
/// The X coordinate counter wraps here (PAL: 504 positions).
pub const X_WRAP: u16 = 0x1F8;

/// Framebuffer column of sprite X coordinate `x` (0..$1F7).
pub fn column_of_x(x: u16) -> usize {
    ((x + X_WRAP - X_ORIGIN) % X_WRAP) as usize
}

/// Pixel index (0..8, 8 = none) of the left and right border edge in each cycle
/// (index 1..=63), for CSEL = 0 (38 columns) and CSEL = 1 (40 columns).
const BORDER_EDGES: [[(u8, u8); 64]; 2] = {
    const fn at(cycle: usize, x: u16) -> u8 {
        let x0 = (X_ORIGIN + (cycle as u16 - 1) * 8) % X_WRAP;
        let off = (x + X_WRAP - x0) % X_WRAP;
        if off < 8 { off as u8 } else { 8 }
    }
    let mut t = [[(8, 8); 64]; 2];
    let mut c = 1;
    while c < 64 {
        t[0][c] = (at(c, 31), at(c, 335));
        t[1][c] = (at(c, 24), at(c, 344));
        c += 1;
    }
    t
};

/// Visible-area crop commonly shown by PAL monitors: 384×272, i.e. 32 pixels of border
/// left/right of the 320-pixel window (X = 24 - 32 wraps to $1F0) and 35/37 lines
/// above/below the 200-line window (verify vs VICE).
pub const VISIBLE_X: u16 = 0x1F0;
pub const VISIBLE_W: usize = 384;
pub const VISIBLE_Y: usize = 16;
pub const VISIBLE_H: usize = 272;

/// What the VIC sees of memory: 16 KiB bank of RAM with the character ROM mirrored
/// at $1000-$1FFF in banks 0 and 2, and the 4-bit color RAM on its own bus.
pub struct VicMem<'a> {
    pub ram: &'a [u8; 0x10000],
    pub chargen: &'a [u8; 0x1000],
    pub color: &'a [u8; 0x400],
    /// Bank base ($0000, $4000, $8000, $C000).
    pub bank: u16,
}

impl VicMem<'_> {
    #[inline]
    pub fn read(&self, addr: u16) -> u8 {
        let a = addr & 0x3FFF;
        if a & 0x3000 == 0x1000 && self.bank & 0x4000 == 0 {
            self.chargen[(a & 0x0FFF) as usize]
        } else {
            self.ram[(self.bank | a) as usize]
        }
    }
}

/// Graphics data in flight (g-access byte | c-data << 8, bit 31 = valid), packed into
/// one word: written and read back within the same cycle, a single store/load avoids
/// store-forwarding stalls of a multi-field `Option`.
#[derive(Clone, Copy)]
struct GData(u32);

impl GData {
    const NONE: GData = GData(0);
    const VALID: u32 = 1 << 31;

    #[inline]
    fn new(g: u8, c: u16) -> Self {
        GData(Self::VALID | (c as u32) << 8 | g as u32)
    }

    #[inline]
    fn is_none(self) -> bool {
        self.0 & Self::VALID == 0
    }

    #[inline]
    fn get(self) -> Option<(u8, u16)> {
        if self.is_none() {
            None
        } else {
            Some((self.0 as u8, (self.0 >> 8) as u16))
        }
    }

    #[inline]
    fn take(&mut self) -> Option<(u8, u16)> {
        let v = self.get();
        self.0 = 0;
        v
    }
}

#[derive(Clone)]
pub struct Vic {
    /// Register file as written (reads are assembled in [`Vic::peek`]).
    pub regs: [u8; 0x40],
    /// Internal raster line (0..312) and cycle (1..=63) of the cycle being executed.
    pub line: u16,
    pub cycle: u8,
    /// RASTER as seen by registers and compare logic. Equals `line`, except in cycle 1
    /// of line 0, where it still reads 311 (the line-0 increment happens one cycle late).
    pub raster_y: u16,
    pub raster_compare: u16,
    /// $D019 latch bits 0-3.
    pub irq_latch: u8,
    raster_match: bool,

    /// Video counter, its base, row counter, video matrix line index.
    pub vc: u16,
    pub vcbase: u16,
    pub rc: u8,
    pub vmli: u8,
    pub display_state: bool,
    /// DEN was set in some cycle of raster line $30 this frame.
    den_latch: bool,
    /// Bad Line Condition in the current cycle.
    pub bad_line: bool,
    /// Video matrix line buffer: char code | color << 8.
    vmatrix: [u16; 40],

    /// BA output, `true` = low (VIC wants the bus; CPU reads stall).
    pub ba_low: bool,
    /// Consecutive cycles BA has been low (AEC follows after 3).
    ba_cycles: u8,
    refresh: u8,
    /// Sprite pointers from the p-accesses (used from M4b on).
    pub sprite_ptr: [u8; 8],

    // Graphics sequencer.
    /// g-access data of this cycle (pending until the X ≡ 0 mod 8 slot).
    gfetch: GData,
    /// Data armed for loading into the shift register at X & 7 == XSCROLL.
    glatch: GData,
    shifter: u8,
    /// c-data belonging to the bits in the shift register.
    shift_c: u16,
    mc_phase: bool,
    mc_pair: u8,

    main_border: bool,
    vert_border: bool,

    /// Value read in the last φ1 access (seen by the CPU as open bus).
    pub phi1_data: u8,
    /// Frames completed (incremented when line 0 starts).
    pub frame: u64,
    /// Raw framebuffer being drawn.
    pub fb: Box<[u8; FB_WIDTH * FB_HEIGHT]>,
    /// Last completed frame.
    pub last_frame: Box<[u8; FB_WIDTH * FB_HEIGHT]>,
}

impl Default for Vic {
    fn default() -> Self {
        Self::new()
    }
}

impl Vic {
    pub fn new() -> Self {
        Vic {
            regs: [0; 0x40],
            line: 0,
            cycle: 1,
            raster_y: 0,
            raster_compare: 0,
            irq_latch: 0,
            raster_match: false,
            vc: 0,
            vcbase: 0,
            rc: 0,
            vmli: 0,
            display_state: false,
            den_latch: false,
            bad_line: false,
            vmatrix: [0; 40],
            ba_low: false,
            ba_cycles: 0,
            refresh: 0xFF,
            sprite_ptr: [0; 8],
            gfetch: GData::NONE,
            glatch: GData::NONE,
            shifter: 0,
            shift_c: 0,
            mc_phase: false,
            mc_pair: 0,
            main_border: true,
            vert_border: true,
            phi1_data: 0xFF,
            frame: 0,
            fb: Box::new([0; FB_WIDTH * FB_HEIGHT]),
            last_frame: Box::new([0; FB_WIDTH * FB_HEIGHT]),
        }
    }

    // --- registers -------------------------------------------------------------

    fn ctrl1(&self) -> u8 {
        self.regs[0x11]
    }
    fn ctrl2(&self) -> u8 {
        self.regs[0x16]
    }
    fn yscroll(&self) -> u16 {
        (self.ctrl1() & 7) as u16
    }
    fn den(&self) -> bool {
        self.ctrl1() & 0x10 != 0
    }

    /// IRQ output (`true` = asserted).
    pub fn irq(&self) -> bool {
        self.irq_latch & self.regs[0x1A] & 0x0F != 0
    }

    /// Side-effect-free register read.
    pub fn peek(&self, reg: u8) -> u8 {
        let r = (reg & 0x3F) as usize;
        match r {
            0x11 => (self.regs[r] & 0x7F) | (((self.raster_y >> 8) as u8) << 7),
            0x12 => self.raster_y as u8,
            // Light pen not emulated yet.
            0x13 | 0x14 => 0,
            0x16 => self.regs[r] | 0xC0,
            0x18 => self.regs[r] | 0x01,
            0x19 => self.irq_latch | 0x70 | if self.irq() { 0x80 } else { 0 },
            0x1A => self.regs[r] | 0xF0,
            // Collision registers (M4b; reading will clear them).
            0x1E | 0x1F => 0,
            0x20..=0x2E => self.regs[r] | 0xF0,
            0x2F..=0x3F => 0xFF,
            _ => self.regs[r],
        }
    }

    /// CPU register read (collision registers will clear on read, M4b).
    pub fn read(&mut self, reg: u8) -> u8 {
        self.peek(reg)
    }

    pub fn write(&mut self, reg: u8, value: u8) {
        let r = (reg & 0x3F) as usize;
        match r {
            0x11 => {
                self.regs[r] = value;
                self.raster_compare = (self.raster_compare & 0xFF) | (((value & 0x80) as u16) << 1);
            }
            0x12 => self.raster_compare = (self.raster_compare & 0x100) | value as u16,
            0x19 => self.irq_latch &= !value & 0x0F,
            0x1E | 0x1F | 0x2F..=0x3F => {}
            _ => self.regs[r] = value,
        }
    }

    /// Video matrix base (within the bank).
    fn vm_base(&self) -> u16 {
        ((self.regs[0x18] >> 4) as u16) << 10
    }

    // --- cycle -----------------------------------------------------------------

    /// First half of the cycle: raster/bad line logic, φ1 access, BA, 8 pixels.
    pub fn phi1(&mut self, mem: &VicMem) {
        let c = self.cycle;
        if c == 1 {
            if self.line == 0 {
                self.frame += 1;
                std::mem::swap(&mut self.fb, &mut self.last_frame);
            } else {
                self.raster_y = self.line;
            }
        } else if c == 2 && self.line == 0 {
            self.raster_y = 0;
            self.vcbase = 0;
            self.den_latch = false;
            self.refresh = 0xFF;
        }

        // Raster compare: IRQ on the rising edge of the match.
        let m = self.raster_y == self.raster_compare;
        if m && !self.raster_match {
            self.irq_latch |= 0x01;
        }
        self.raster_match = m;

        if self.raster_y == 0x30 && self.den() {
            self.den_latch = true;
        }
        self.bad_line = self.den_latch
            && (0x30..=0xF7).contains(&self.raster_y)
            && self.raster_y & 7 == self.yscroll();
        if self.bad_line {
            self.display_state = true;
        }

        match c {
            14 => {
                self.vc = self.vcbase;
                self.vmli = 0;
                if self.bad_line {
                    self.rc = 0;
                }
            }
            58 => {
                if self.rc == 7 {
                    self.vcbase = self.vc;
                    if !self.bad_line {
                        self.display_state = false;
                    }
                }
                if self.display_state {
                    self.rc = (self.rc + 1) & 7;
                }
            }
            _ => {}
        }

        // φ1 access.
        self.phi1_data = match c {
            11..=15 => {
                let v = mem.read(0x3F00 | self.refresh as u16);
                self.refresh = self.refresh.wrapping_sub(1);
                v
            }
            16..=55 => self.g_access(mem),
            58 | 60 | 62 | 1 | 3 | 5 | 7 | 9 => {
                let n = if c >= 58 { (c - 58) / 2 } else { (c + 5) / 2 } as usize;
                let p = mem.read(self.vm_base() | 0x3F8 | n as u16);
                self.sprite_ptr[n] = p;
                p
            }
            _ => mem.read(0x3FFF),
        };

        // BA (sprite DMA in M4b).
        self.ba_low = self.bad_line && (12..=54).contains(&c);
        self.ba_cycles = if self.ba_low {
            self.ba_cycles.saturating_add(1)
        } else {
            0
        };

        if c == 63 {
            self.vertical_border_check();
        }
        self.draw();
    }

    /// Second half of the cycle (after the CPU's access): c-access.
    pub fn phi2(&mut self, mem: &VicMem) {
        let c = self.cycle;
        if self.bad_line && (15..=54).contains(&c) {
            let i = self.vmli as usize;
            self.vmatrix[i] = if self.ba_cycles > 3 {
                let addr = self.vm_base() | self.vc;
                mem.read(addr) as u16 | ((mem.color[self.vc as usize] & 0x0F) as u16) << 8
            } else {
                // AEC still with the CPU: the VIC reads $FF (verify the color nibble).
                0x0FFF
            };
        }
        self.cycle += 1;
        if self.cycle > CYCLES_PER_LINE {
            self.cycle = 1;
            self.line += 1;
            if self.line == LINES {
                self.line = 0;
            }
        }
    }

    fn g_access(&mut self, mem: &VicMem) -> u8 {
        let ctrl1 = self.ctrl1();
        let ecm = ctrl1 & 0x40 != 0;
        let bmm = ctrl1 & 0x20 != 0;
        let (data, c) = if self.display_state {
            let c = self.vmatrix[self.vmli as usize];
            let mut addr = if bmm {
                (((self.regs[0x18] & 0x08) as u16) << 10) | (self.vc << 3) | self.rc as u16
            } else {
                (((self.regs[0x18] & 0x0E) as u16) << 10) | ((c & 0xFF) << 3) | self.rc as u16
            };
            if ecm {
                addr &= 0x39FF;
            }
            self.vc = (self.vc + 1) & 0x3FF;
            self.vmli = (self.vmli + 1) & 0x3F;
            (mem.read(addr), c)
        } else {
            (mem.read(if ecm { 0x39FF } else { 0x3FFF }), 0)
        };
        self.gfetch = GData::new(data, c);
        data
    }

    fn vertical_border_check(&mut self) {
        let rsel = self.ctrl1() & 0x08 != 0;
        let (top, bottom) = if rsel { (0x33, 0xFB) } else { (0x37, 0xF7) };
        if self.raster_y == bottom {
            self.vert_border = true;
        } else if self.raster_y == top && self.den() {
            self.vert_border = false;
        }
    }

    /// Render the 8 pixels of the current cycle into the framebuffer.
    ///
    /// Registers only change between cycles (CPU writes happen in φ2), so the mode,
    /// colors and border edges are resolved once per cycle. `X_ORIGIN ≡ 4 (mod 8)` and
    /// `X_WRAP ≡ 0 (mod 8)`, so pixel `i` of every cycle has `x & 7 == (i + 4) & 7`:
    /// the fetched byte is armed at pixel 4 (x & 7 == 0) and loaded into the shift
    /// register at pixel `(XSCROLL + 4) & 7`. The cycle is shifted out in two runs
    /// around that load; the border is laid over the result.
    fn draw(&mut self) {
        const ARM_AT: usize = 4;
        let ctrl1 = self.ctrl1();
        let ctrl2 = self.ctrl2();
        let load_at = ((ctrl2 & 7) as usize + 4) & 7;
        let mode = ((ctrl1 >> 4) & 0x06) | ((ctrl2 >> 4) & 0x01); // ECM BMM MCM
        let border = self.regs[0x20] & 0x0F;
        let base = self.line as usize * FB_WIDTH + (self.cycle as usize - 1) * 8;

        // Border edges inside this cycle (8 = none).
        let (left_at, right_at) = BORDER_EDGES[(ctrl2 >> 3) as usize & 1][self.cycle as usize];
        let (left_at, right_at) = (left_at as usize, right_at as usize);

        // Whole cycle in the border: only advance the sequencer.
        if self.main_border && left_at == 8 {
            self.fb[base..base + 8].fill(border);
            if self.gfetch.is_none() && self.glatch.is_none() && self.shifter == 0 {
                // Nothing to shift: the phase is unchanged after 8 pixels, the pair empty.
                if Self::multicolor(mode, self.shift_c) {
                    self.mc_pair = 0;
                }
                return;
            }
            if load_at >= ARM_AT {
                self.arm();
            }
            match self.glatch.take() {
                Some((g, c)) => {
                    // Before the load only the multicolor pair outlives the reload.
                    if Self::multicolor(mode, self.shift_c) {
                        self.advance(load_at, true);
                    }
                    self.shifter = g;
                    self.shift_c = c;
                    self.mc_phase = false;
                    self.advance(8 - load_at, Self::multicolor(mode, c));
                }
                None => self.advance(8, Self::multicolor(mode, self.shift_c)),
            }
            if load_at < ARM_AT {
                self.arm();
            }
            return;
        }

        let bg = [
            self.regs[0x21] & 0x0F,
            self.regs[0x22] & 0x0F,
            self.regs[0x23] & 0x0F,
            self.regs[0x24] & 0x0F,
        ];
        // The 8 pixels, pixel i in byte i: assembled in a register and stored once (a
        // byte array read back as one word stalled store forwarding, ~1/3 of runtime).
        let mut out = 0u64;
        if load_at >= ARM_AT {
            self.arm();
        }
        let (pal0, mc0) = Self::colors(mode, self.shift_c, &bg);
        let (pal1, mc1) = match self.glatch.get() {
            Some((_, c)) => Self::colors(mode, c, &bg),
            None => (pal0, mc0),
        };
        if !mc0 && !mc1 {
            // Hires: pixels 0..load_at come from the old byte, the rest from the new one.
            let old = self.shifter;
            let bits = if self.load_shifter() {
                let new = self.shifter;
                self.shifter = ((new as u16) << (8 - load_at)) as u8;
                self.mc_phase = (8 - load_at) & 1 != 0;
                (old & (0xFF00u16 >> load_at) as u8) | (new >> load_at)
            } else {
                self.shifter = 0;
                old
            };
            for i in 0..8 {
                let b = ((bits >> (7 - i)) & 1) as usize;
                let px = if i < load_at { pal0[b] } else { pal1[b] };
                out |= (px as u64) << (8 * i);
            }
        } else {
            out = self.shift_out(0, load_at, mc0, &pal0);
            self.load_shifter();
            out |= self.shift_out(load_at, 8, mc1, &pal1);
        }
        if load_at < ARM_AT {
            self.arm();
        }

        // Border flip-flops.
        if left_at < 8 || right_at < 8 {
            let (top, bottom) = if ctrl1 & 0x08 != 0 {
                (0x33, 0xFB)
            } else {
                (0x37, 0xF7)
            };
            let mut mask = 0u64;
            for i in 0..8 {
                if i == right_at {
                    self.main_border = true;
                } else if i == left_at {
                    if self.raster_y == bottom {
                        self.vert_border = true;
                    } else if self.raster_y == top && ctrl1 & 0x10 != 0 {
                        self.vert_border = false;
                    }
                    if !self.vert_border {
                        self.main_border = false;
                    }
                }
                if self.main_border {
                    mask |= 0xFF << (8 * i);
                }
            }
            out = (out & !mask) | ((border as u64 * 0x0101_0101_0101_0101) & mask);
        }
        self.fb[base..base + 8].copy_from_slice(&out.to_le_bytes());
    }

    /// Arm the byte fetched this cycle for the next shift register load.
    #[inline]
    fn arm(&mut self) {
        if !self.gfetch.is_none() {
            self.glatch = std::mem::replace(&mut self.gfetch, GData::NONE);
        }
    }

    /// Shift out pixels `from..to` through the color table `pal`; returns them as
    /// bytes `from..to` of a word (pixel i in byte i).
    #[inline]
    fn shift_out(&mut self, from: usize, to: usize, mc: bool, pal: &[u8; 4]) -> u64 {
        let mut out = 0u64;
        if mc {
            for i in from..to {
                if !self.mc_phase {
                    self.mc_pair = self.shifter >> 6;
                    self.shifter <<= 2;
                }
                self.mc_phase = !self.mc_phase;
                out |= (pal[self.mc_pair as usize] as u64) << (8 * i);
            }
        } else {
            let mut sh = self.shifter;
            for i in from..to {
                out |= (pal[(sh >> 7) as usize] as u64) << (8 * i);
                sh <<= 1;
            }
            self.shifter = sh;
            self.mc_phase ^= (to - from) & 1 != 0;
        }
        out
    }

    /// Shift `n` (0..=8) pixels without output, same state as [`Self::shift_out`].
    #[inline]
    fn advance(&mut self, n: usize, mc: bool) {
        if mc {
            // A new pair every pixel with phase false.
            let pairs = if self.mc_phase { n / 2 } else { n.div_ceil(2) };
            if pairs > 0 {
                let sh = self.shifter as u32;
                self.mc_pair = ((sh << (2 * (pairs - 1))) >> 6) as u8 & 3;
                self.shifter = (sh << (2 * pairs)) as u8;
            }
        } else {
            self.shifter = ((self.shifter as u32) << n) as u8;
        }
        self.mc_phase ^= n & 1 != 0;
    }

    /// Load the armed g-data into the shift register; `false` if nothing was armed.
    #[inline]
    fn load_shifter(&mut self) -> bool {
        match self.glatch.take() {
            Some((g, cd)) => {
                self.shifter = g;
                self.shift_c = cd;
                self.mc_phase = false;
                true
            }
            None => false,
        }
    }

    /// Whether `mode` (ECM BMM MCM) shifts bit pairs for this c-data.
    #[inline]
    fn multicolor(mode: u8, c: u16) -> bool {
        match mode {
            0b001 => c & 0x0800 != 0,
            0b011 => true,
            _ => false,
        }
    }

    /// Pixel colors indexed by the shifted bits, and the multicolor flag, for the
    /// c-data `c` (char/bitmap byte | color nibble << 8).
    #[inline]
    fn colors(mode: u8, c: u16, bg: &[u8; 4]) -> ([u8; 4], bool) {
        let color = (c >> 8) as u8 & 0x0F;
        let ch = c as u8;
        match mode {
            // Standard text.
            0b000 => ([bg[0], color, 0, 0], false),
            // Multicolor text: color bit 3 selects multicolor per character.
            0b001 if color & 0x08 != 0 => ([bg[0], bg[1], bg[2], color & 0x07], true),
            0b001 => ([bg[0], color & 0x07, 0, 0], false),
            // Standard bitmap.
            0b010 => ([ch & 0x0F, ch >> 4, 0, 0], false),
            // Multicolor bitmap.
            0b011 => ([bg[0], ch >> 4, ch & 0x0F, color], true),
            // ECM text.
            0b100 => ([bg[(ch >> 6) as usize], color, 0, 0], false),
            // Invalid modes: black.
            _ => ([0; 4], false),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Mem {
        ram: Box<[u8; 0x10000]>,
        chargen: Box<[u8; 0x1000]>,
        color: Box<[u8; 0x400]>,
    }

    impl Mem {
        fn new() -> Self {
            Mem {
                ram: Box::new([0; 0x10000]),
                chargen: Box::new([0; 0x1000]),
                color: Box::new([0; 0x400]),
            }
        }
        fn view(&self) -> VicMem<'_> {
            VicMem {
                ram: &self.ram,
                chargen: &self.chargen,
                color: &self.color,
                bank: 0,
            }
        }
    }

    fn run(v: &mut Vic, m: &Mem, cycles: usize) {
        for _ in 0..cycles {
            v.phi1(&m.view());
            v.phi2(&m.view());
        }
    }

    fn to(v: &mut Vic, m: &Mem, line: u16, cycle: u8) {
        while !(v.line == line && v.cycle == cycle) {
            run(v, m, 1);
        }
    }

    #[test]
    fn frame_is_63_by_312() {
        let m = Mem::new();
        let mut v = Vic::new();
        run(&mut v, &m, 63 * 312);
        assert_eq!((v.line, v.cycle, v.frame), (0, 1, 1));
        run(&mut v, &m, 1);
        assert_eq!(v.frame, 2);
    }

    #[test]
    fn raster_register_line0_late() {
        let m = Mem::new();
        let mut v = Vic::new();
        to(&mut v, &m, 311, 63);
        run(&mut v, &m, 2);
        // Cycle 1 of line 0 has executed: RASTER still 311.
        assert_eq!(v.raster_y, 311);
        run(&mut v, &m, 1);
        assert_eq!(v.raster_y, 0);
        to(&mut v, &m, 5, 1);
        run(&mut v, &m, 1);
        assert_eq!(v.peek(0x12), 5);
    }

    #[test]
    fn raster_irq_once_per_match() {
        let m = Mem::new();
        let mut v = Vic::new();
        v.write(0x1A, 0x01);
        v.write(0x12, 100);
        to(&mut v, &m, 100, 1);
        assert!(!v.irq());
        run(&mut v, &m, 1);
        assert!(v.irq());
        v.write(0x19, 0x01);
        run(&mut v, &m, 20);
        assert!(!v.irq(), "no retrigger within the line");
        // Writing the compare register to the current line triggers again.
        v.write(0x12, 99);
        run(&mut v, &m, 1);
        v.write(0x12, 100);
        run(&mut v, &m, 1);
        assert!(v.irq());
    }

    #[test]
    fn bad_lines_and_ba() {
        let m = Mem::new();
        let mut v = Vic::new();
        v.write(0x11, 0x1B); // DEN, RSEL, YSCROLL=3
        to(&mut v, &m, 0x33, 1);
        let mut ba = Vec::new();
        for _ in 0..63 {
            let c = v.cycle;
            v.phi1(&m.view());
            if v.ba_low {
                ba.push(c);
            }
            v.phi2(&m.view());
        }
        assert_eq!(ba.first(), Some(&12));
        assert_eq!(ba.last(), Some(&54));
        assert_eq!(ba.len(), 43);
        // Next line is no bad line.
        for _ in 0..63 {
            v.phi1(&m.view());
            assert!(!v.ba_low);
            v.phi2(&m.view());
        }
        // 25 bad lines per frame.
        to(&mut v, &m, 0, 1);
        let mut n = 0;
        for _ in 0..63 * 312 {
            v.phi1(&m.view());
            if v.cycle == 12 && v.ba_low {
                n += 1;
            }
            v.phi2(&m.view());
        }
        assert_eq!(n, 25);
    }

    #[test]
    fn text_mode_pixels() {
        let mut m = Mem::new();
        // Screen at $0400, char 1 at row 0 col 0; char ROM glyph 1 = $81 pattern.
        m.ram[0x0400] = 1;
        m.color[0] = 2;
        m.chargen[8] = 0x81;
        let mut v = Vic::new();
        v.write(0x11, 0x1B);
        v.write(0x16, 0x08);
        v.write(0x18, 0x14); // VM $0400, chars $1000 (ROM)
        v.write(0x20, 14);
        v.write(0x21, 6);
        run(&mut v, &m, 63 * 312 * 2);
        let fb = &v.last_frame;
        let row = 0x33 * FB_WIDTH;
        let x = column_of_x(24);
        assert_eq!(fb[row + x - 1], 14, "left border");
        assert_eq!(fb[row + x], 2);
        assert_eq!(&fb[row + x + 1..row + x + 7], &[6; 6]);
        assert_eq!(fb[row + x + 7], 2);
        assert_eq!(fb[row + column_of_x(343)], 6);
        assert_eq!(fb[row + column_of_x(344)], 14, "right border");
        assert_eq!(fb[0x32 * FB_WIDTH + x], 14, "top border");
        assert_eq!(fb[0xFA * FB_WIDTH + x], 6, "last window line");
        assert_eq!(fb[0xFB * FB_WIDTH + x], 14, "bottom border");
    }

    #[test]
    fn xscroll_shifts_pixels() {
        let mut m = Mem::new();
        m.ram[0x0400] = 1;
        m.color[0] = 2;
        m.chargen[8] = 0x80;
        let mut v = Vic::new();
        v.write(0x11, 0x1B);
        v.write(0x16, 0x08 | 3);
        v.write(0x18, 0x14);
        v.write(0x21, 6);
        run(&mut v, &m, 63 * 312 * 2);
        let row = 0x33 * FB_WIDTH;
        assert_eq!(v.last_frame[row + column_of_x(27)], 2);
        assert_eq!(v.last_frame[row + column_of_x(24)], 6);
    }

    #[test]
    fn ecm_selects_background_by_char_bits() {
        let mut m = Mem::new();
        m.ram[0x0400] = 0xC1; // char 1, background register 3
        m.color[0] = 2;
        m.chargen[8] = 0x80;
        let mut v = Vic::new();
        v.write(0x11, 0x5B); // ECM + DEN
        v.write(0x16, 0x08);
        v.write(0x18, 0x14);
        v.write(0x24, 7);
        run(&mut v, &m, 63 * 312 * 2);
        let row = 0x33 * FB_WIDTH;
        assert_eq!(v.last_frame[row + column_of_x(24)], 2);
        assert_eq!(v.last_frame[row + column_of_x(25)], 7);
    }

    #[test]
    fn multicolor_bitmap_pairs() {
        let mut m = Mem::new();
        m.ram[0x0400] = 0x45; // %01 -> 4, %10 -> 5
        m.color[0] = 6; // %11
        m.ram[0x2000] = 0b00_01_10_11;
        let mut v = Vic::new();
        v.write(0x11, 0x3B); // BMM + DEN
        v.write(0x16, 0x18); // MCM
        v.write(0x18, 0x18); // VM $0400, bitmap $2000
        v.write(0x21, 1);
        run(&mut v, &m, 63 * 312 * 2);
        let row = 0x33 * FB_WIDTH;
        let px: Vec<u8> = (24..32)
            .map(|x| v.last_frame[row + column_of_x(x)])
            .collect();
        assert_eq!(px, [1, 1, 4, 4, 5, 5, 6, 6]);
    }
}
