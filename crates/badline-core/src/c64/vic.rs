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
//! Sprites follow Bauer's MCBASE/MC/DMA/display rules (section 3.8): DMA starts in
//! cycles 55/56, MC is loaded and display switched on in cycle 58, three s-accesses per
//! sprite (φ2, φ1, φ2) around its p-access, MCBASE advances in cycles 15/16. The fetched
//! 24 bits are armed for the sprite's shift register, which starts at the next pixel
//! whose X counter equals the sprite X coordinate. Light pen: latch on the falling
//! edge of the LP input, once per frame.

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
/// Light pen X latch: offset from the first pixel of the trigger cycle (verify).
const LP_X_OFFSET: u16 = 8;

/// Pixel of a cycle at which the CPU's bus access takes place: logic in pixels before
/// it happens before the access, from it on after (collisions, border compare).
const CPU_PIXEL: usize = 4;

/// The right border edges (X = 335 / 344) lie in cycles 55 and 56 only.
const _: () = assert!(BORDER_EDGES[0][55].1 < 8 && BORDER_EDGES[1][56].1 < 8);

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

/// Per cycle (index 1..=63): sprites whose BA window covers it. Sprite n's BA goes low
/// three cycles before its p-access and stays low through its two access cycles.
const SPRITE_BA: [u8; 64] = {
    let mut t = [0u8; 64];
    let mut n = 0;
    while n < 8 {
        let p = SPRITE_P_CYCLE[n] as usize;
        let mut k = 0;
        while k < 5 {
            // p - 3 .. p + 1, wrapping within 1..=63.
            let c = (p + 63 - 3 + k - 1) % 63 + 1;
            t[c] |= 1 << n;
            k += 1;
        }
        n += 1;
    }
    t
};

/// Cycle of sprite n's p-access (the s-accesses follow in its φ2 and the next cycle).
const SPRITE_P_CYCLE: [u8; 8] = [58, 60, 62, 1, 3, 5, 7, 9];

/// Per cycle: sprite number | phase << 3 (phase 0 = p-access cycle, 1 = the cycle
/// after), or `NO_SPRITE`.
const NO_SPRITE: u8 = 0xFF;
const SPRITE_SLOT: [u8; 64] = {
    let mut t = [NO_SPRITE; 64];
    let mut n = 0;
    while n < 8 {
        let p = SPRITE_P_CYCLE[n] as usize;
        t[p] = n as u8;
        t[p % 63 + 1] = n as u8 | 8;
        n += 1;
    }
    t
};

/// MCBASE after a sprite crunch (Y expansion cleared in cycle 15 while the expansion
/// flip-flop was reset) (verify against VICE testprogs).
fn crunch(mcbase: u8, mc: u8) -> u8 {
    (0x2A & (mcbase & mc)) | (0x15 & (mcbase | mc))
}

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
    /// CPU data bus value of this cycle (seen in c-accesses while AEC is still high).
    pub cpu_data: u8,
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
    /// Sprite pointers from the p-accesses.
    pub sprite_ptr: [u8; 8],
    /// Sprite flags, one bit per sprite: DMA on, display on, Y expansion flip-flop,
    /// fresh data armed for the shift register, shift register running.
    pub sp_dma: u8,
    pub sp_display: u8,
    sp_exp: u8,
    /// Sprites crunched in this line's cycle 15 (no MCBASE increment in cycle 16).
    sp_crunched: u8,
    sp_armed: u8,
    sp_shifting: u8,
    pub sp_mcbase: [u8; 8],
    pub sp_mc: [u8; 8],
    /// s-access data (24 bits, first byte in bits 16-23).
    sp_data: [u32; 8],
    /// Shift register contents and pixels output since the X match.
    sp_shift: [u32; 8],
    sp_pos: [u8; 8],
    /// Collision registers $D01E (sprite-sprite) and $D01F (sprite-background).
    pub coll_ss: u8,
    pub coll_sb: u8,
    /// Collisions not yet visible in $D01E/$D01F (sprite-sprite low byte, sprite-gfx
    /// high byte): relative to the CPU, the collision logic runs 12 pixels behind our
    /// pixel output – the access in cycle c sees collisions up to pixel 3 of cycle c-1
    /// (sprite-sprite-collision-cycle). `[0]` latches after this cycle's CPU access,
    /// `[1]` after the next one.
    coll_pend: [u16; 2],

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
    /// Vertical flip-flop as taken over at the left edge: blanks the sequencer output
    /// to the background color for the line (visible where the main border is open);
    /// c-data is not reloaded meanwhile, so the color of the last loaded c-data stays
    /// (border-bm-idle vs border-bm-ysh).
    gfx_blank: bool,
    /// Left border edge passed in the previous cycle, decision pending until the CPU
    /// access of that cycle is visible: first pixel of the edge (8 = none), the
    /// framebuffer offset of that cycle and its pixels without the border.
    left_pend: u8,
    left_pend_base: u32,
    left_pend_out: u64,
    /// Framebuffer offset of a cycle with a possible right border edge (55/56), decided
    /// after the CPU access of that cycle (0 = none).
    right_pend: u32,
    /// Border color of that cycle (color writes only show from the next cycle).
    right_pend_color: u8,

    /// Light pen: input level (`true` = low), triggered this frame, latched X/2 and Y.
    lp_low: bool,
    lp_triggered: bool,
    pub lpx: u8,
    pub lpy: u8,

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
            sp_dma: 0,
            sp_display: 0,
            sp_exp: 0xFF,
            sp_crunched: 0,
            sp_armed: 0,
            sp_shifting: 0,
            sp_mcbase: [0; 8],
            sp_mc: [0; 8],
            sp_data: [0; 8],
            sp_shift: [0; 8],
            sp_pos: [0; 8],
            coll_ss: 0,
            coll_sb: 0,
            coll_pend: [0; 2],
            gfetch: GData::NONE,
            glatch: GData::NONE,
            shifter: 0,
            shift_c: 0,
            mc_phase: false,
            mc_pair: 0,
            main_border: true,
            vert_border: true,
            gfx_blank: true,
            left_pend: 8,
            left_pend_base: 0,
            left_pend_out: 0,
            right_pend: 0,
            right_pend_color: 0,
            lp_low: false,
            lp_triggered: false,
            lpx: 0,
            lpy: 0,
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
            0x13 => self.lpx,
            0x14 => self.lpy,
            0x16 => self.regs[r] | 0xC0,
            0x18 => self.regs[r] | 0x01,
            0x19 => self.irq_latch | 0x70 | if self.irq() { 0x80 } else { 0 },
            0x1A => self.regs[r] | 0xF0,
            0x1E => self.coll_ss,
            0x1F => self.coll_sb,
            0x20..=0x2E => self.regs[r] | 0xF0,
            0x2F..=0x3F => 0xFF,
            _ => self.regs[r],
        }
    }

    /// CPU register read: the collision registers clear when read.
    pub fn read(&mut self, reg: u8) -> u8 {
        let v = self.peek(reg);
        match reg & 0x3F {
            0x1E => self.coll_ss = 0,
            0x1F => self.coll_sb = 0,
            _ => {}
        }
        v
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
            0x17 => {
                let old = self.regs[r];
                self.regs[r] = value;
                // The flip-flop toggle of cycle 55 still sees MxYE written in that cycle
                // (spritecrunch2): the φ1 toggle ran with the old value, redo it.
                if self.cycle == 55 {
                    self.sp_exp ^= value & !old;
                }
                // The expansion flip-flop is held set while MxYE is clear. Clearing MxYE
                // in cycle 15 with the flip-flop reset crunches MCBASE.
                let set = !value & !self.sp_exp;
                if self.cycle == 15 {
                    self.sp_crunched = set;
                    for n in 0..8 {
                        if set & (1 << n) != 0 {
                            self.sp_mcbase[n] = crunch(self.sp_mcbase[n], self.sp_mc[n]);
                        }
                    }
                }
                self.sp_exp |= !value;
            }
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
            // A DEN write in the last cycle of line $30 still counts.
            if self.raster_y == 0x30 && self.den() {
                self.den_latch = true;
            }
            if self.line == 0 {
                self.frame += 1;
                std::mem::swap(&mut self.fb, &mut self.last_frame);
            } else {
                self.raster_y = self.line;
            }
        } else if c == 2 && self.line == 0 {
            self.raster_y = 0;
            self.vcbase = 0;
            self.lp_triggered = false;
            self.den_latch = false;
            self.refresh = 0xFF;
        }

        // The vertical border flip-flop follows RSEL/DEN every cycle; the left edge of
        // the previous cycle is decided with the state after that cycle's CPU access.
        self.vertical_border_check();
        if self.left_pend != 8 {
            self.left_edge_resolve();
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
            15 | 16 => self.sprite_mcbase_step(c),
            55 | 56 => {
                if c == 55 {
                    self.sp_exp ^= self.regs[0x17];
                }
                self.sprite_dma_check();
            }
            58 => {
                let ymatch = self.sprite_y_match();
                self.sp_mc = self.sp_mcbase;
                self.sp_display |= self.sp_dma & ymatch;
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
            _ => match SPRITE_SLOT[c as usize] {
                NO_SPRITE => mem.read(0x3FFF),
                slot if slot & 8 == 0 => {
                    let n = slot as usize;
                    let p = mem.read(self.vm_base() | 0x3F8 | n as u16);
                    self.sprite_ptr[n] = p;
                    p
                }
                slot => {
                    let n = (slot & 7) as usize;
                    if self.sp_dma & (1 << n) != 0 {
                        self.s_access(mem, n, 8)
                    } else {
                        mem.read(0x3FFF)
                    }
                }
            },
        };

        self.ba_low =
            (self.bad_line && (12..=54).contains(&c)) || self.sp_dma & SPRITE_BA[c as usize] != 0;
        self.ba_cycles = if self.ba_low {
            self.ba_cycles.saturating_add(1)
        } else {
            0
        };

        self.draw();
    }

    /// Second half of the cycle (after the CPU's access): c-access or s-access.
    pub fn phi2(&mut self, mem: &VicMem) {
        if self.right_pend != 0 {
            self.right_edge_resolve();
        }
        if self.coll_pend != [0; 2] {
            self.collide();
        }
        let c = self.cycle;
        let slot = SPRITE_SLOT[c as usize];
        if slot != NO_SPRITE {
            let n = (slot & 7) as usize;
            if self.sp_dma & (1 << n) != 0 {
                if slot & 8 == 0 {
                    self.s_access(mem, n, 16);
                } else {
                    self.s_access(mem, n, 0);
                    // The third byte completes the line's data.
                    self.sp_armed |= self.sp_display & (1 << n);
                }
            }
        }
        if self.bad_line && (15..=54).contains(&c) {
            let i = self.vmli as usize;
            self.vmatrix[i] = if self.ba_cycles > 3 {
                let addr = self.vm_base() | self.vc;
                mem.read(addr) as u16 | ((mem.color[self.vc as usize] & 0x0F) as u16) << 8
            } else {
                // AEC still with the CPU: the VIC reads $FF as character and the low
                // nibble of the CPU's data bus as color (Bauer).
                0x00FF | ((mem.cpu_data & 0x0F) as u16) << 8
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

    /// One s-access of sprite `n`: the byte goes to bits `shift..shift+8` of its data.
    #[inline]
    fn s_access(&mut self, mem: &VicMem, n: usize, shift: u32) -> u8 {
        let addr = (self.sprite_ptr[n] as u16) << 6 | self.sp_mc[n] as u16;
        let v = mem.read(addr);
        self.sp_data[n] = (self.sp_data[n] & !(0xFF << shift)) | (v as u32) << shift;
        self.sp_mc[n] = (self.sp_mc[n] + 1) & 0x3F;
        v
    }

    /// Sprites whose Y coordinate equals the low 8 bits of RASTER.
    fn sprite_y_match(&self) -> u8 {
        let mut m = 0;
        for n in 0..8 {
            if self.regs[2 * n + 1] == self.raster_y as u8 {
                m |= 1 << n;
            }
        }
        m
    }

    /// Cycles 55/56: start DMA for enabled sprites whose Y matches.
    fn sprite_dma_check(&mut self) {
        let start = self.regs[0x15] & self.sprite_y_match() & !self.sp_dma;
        if start == 0 {
            return;
        }
        self.sp_dma |= start;
        for n in 0..8 {
            if start & (1 << n) != 0 {
                self.sp_mcbase[n] = 0;
            }
        }
        self.sp_exp &= !(start & self.regs[0x17]);
    }

    /// Cycle 15: MCBASE += 2, cycle 16: MCBASE += 1 and DMA/display end at 63 (for
    /// sprites with the expansion flip-flop set).
    fn sprite_mcbase_step(&mut self, c: u8) {
        let step = self.sp_exp & self.sp_dma;
        let crunched = std::mem::take(&mut self.sp_crunched);
        if step == 0 {
            return;
        }
        for n in 0..8 {
            if step & (1 << n) != 0 {
                let mb = &mut self.sp_mcbase[n];
                if c == 15 {
                    *mb = (*mb + 2) & 0x3F;
                } else {
                    // A crunch in cycle 15 already produced the final MCBASE.
                    if crunched & (1 << n) == 0 {
                        *mb = (*mb + 1) & 0x3F;
                    }
                    if *mb == 63 {
                        self.sp_dma &= !(1 << n);
                        self.sp_display &= !(1 << n);
                    }
                }
            }
        }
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

    #[cold]
    fn right_edge_resolve(&mut self) {
        let base = std::mem::take(&mut self.right_pend) as usize;
        let csel = (self.ctrl2() >> 3) as usize & 1;
        let at = BORDER_EDGES[csel][self.cycle as usize].1 as usize;
        if at < 8 {
            self.main_border = true;
            self.fb[base + at..base + 8].fill(self.right_pend_color);
        }
    }

    #[cold]
    fn left_edge_resolve(&mut self) {
        let from = self.left_pend as usize;
        self.left_pend = 8;
        self.gfx_blank = self.vert_border;
        if !self.vert_border {
            self.main_border = false;
            let base = self.left_pend_base as usize;
            let px = self.left_pend_out.to_le_bytes();
            self.fb[base + from..base + 8].copy_from_slice(&px[from..]);
        }
    }

    /// Light pen input level after the CPU access of this cycle (`true` = low).
    /// The falling edge latches the beam position once per frame and raises ILP.
    #[inline]
    pub fn set_lightpen(&mut self, low: bool) {
        if low != self.lp_low {
            self.lp_low = low;
            if low {
                self.lightpen_trigger();
            }
        }
    }

    #[cold]
    fn lightpen_trigger(&mut self) {
        if self.lp_triggered {
            return;
        }
        self.lp_triggered = true;
        let x = (X_ORIGIN + (self.cycle as u16 - 1) * 8 + LP_X_OFFSET) % X_WRAP;
        self.lpx = (x >> 1) as u8;
        self.lpy = self.raster_y as u8;
        self.irq_latch |= 0x08;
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
        let (left_at, mut right_at) = (left_at as usize, right_at as usize);
        // The right edges see CSEL as written by the CPU in their cycle (border-250:
        // write in 56 still opens; hvborder1: write in 55 already closes at X = 335):
        // decided in φ2.
        if matches!(self.cycle, 55 | 56) && !self.main_border {
            right_at = 8;
            self.right_pend = base as u32;
            self.right_pend_color = border;
        }

        // Sprites starting or shifting in this cycle.
        let sp_starts = if self.sp_armed != 0 {
            self.sprite_starts((X_ORIGIN + (self.cycle as u16 - 1) * 8) % X_WRAP)
        } else {
            0
        };
        let sprites = self.sp_shifting != 0 || sp_starts != 0;

        let c_before = self.shift_c;
        // Whole cycle in the border: only advance the sequencer.
        if self.main_border && left_at == 8 && !sprites {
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
                    if !self.gfx_blank {
                        self.shift_c = c;
                    }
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
        // Foreground pixels (bit i = pixel i) for priorities and collisions.
        let fg: u8;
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
            fg = bits.reverse_bits();
            for i in 0..8 {
                let b = ((bits >> (7 - i)) & 1) as usize;
                let px = if i < load_at { pal0[b] } else { pal1[b] };
                out |= (px as u64) << (8 * i);
            }
        } else {
            let (o0, f0) = self.shift_out(0, load_at, mc0, &pal0);
            self.load_shifter();
            let (o1, f1) = self.shift_out(load_at, 8, mc1, &pal1);
            out = o0 | o1;
            fg = f0 | f1;
        }
        if load_at < ARM_AT {
            self.arm();
        }
        if left_at < 8 {
            self.gfx_blank = self.vert_border;
        }
        let fg = if self.gfx_blank {
            // Blanked by the vertical border flip-flop: background color of the c-data
            // that was in the sequencer before (visible where the main border is open).
            self.shift_c = c_before;
            out = pal0[0] as u64 * 0x0101_0101_0101_0101;
            0
        } else {
            fg
        };
        if sprites {
            out = self.draw_sprites(out, fg, sp_starts);
        }

        // Border flip-flops. At the left edge the main flip-flop stays set for now; the
        // next cycle clears it (and repaints these pixels) if the vertical one is clear.
        if left_at < 8 || right_at < 8 || self.main_border {
            let mut mask = 0u64;
            for i in 0..8 {
                if i == right_at {
                    self.main_border = true;
                } else if i == left_at && self.main_border {
                    self.left_pend = i as u8;
                    self.left_pend_base = base as u32;
                    self.left_pend_out = out;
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
    /// bytes `from..to` of a word (pixel i in byte i) and their foreground bits (bit i).
    /// Multicolor pairs %10 and %11 are foreground, %01 is background.
    #[inline]
    fn shift_out(&mut self, from: usize, to: usize, mc: bool, pal: &[u8; 4]) -> (u64, u8) {
        let mut out = 0u64;
        let mut fg = 0u8;
        if mc {
            for i in from..to {
                if !self.mc_phase {
                    self.mc_pair = self.shifter >> 6;
                    self.shifter <<= 2;
                }
                self.mc_phase = !self.mc_phase;
                out |= (pal[self.mc_pair as usize] as u64) << (8 * i);
                fg |= (self.mc_pair >> 1) << i;
            }
        } else {
            let mut sh = self.shifter;
            for i in from..to {
                out |= (pal[(sh >> 7) as usize] as u64) << (8 * i);
                fg |= (sh >> 7) << i;
                sh <<= 1;
            }
            self.shifter = sh;
            self.mc_phase ^= (to - from) & 1 != 0;
        }
        (out, fg)
    }

    /// Armed sprites whose X coordinate lies in the 8 pixels starting at `x0`: bit n of
    /// the result's low byte, start pixel of sprite n in bits 8 + 3n.. (3 bits each).
    #[inline]
    fn sprite_starts(&self, x0: u16) -> u32 {
        let mut r = 0u32;
        let msb = self.regs[0x10];
        for n in 0..8 {
            if self.sp_armed & (1 << n) != 0 {
                let sx = self.regs[2 * n] as u16 | (((msb >> n) & 1) as u16) << 8;
                // The PAL X counter never reaches $1F8-$1FF (sprite-sprite).
                let off = (sx + X_WRAP - x0) % X_WRAP;
                if off < 8 && sx < X_WRAP {
                    r |= 1 << n | (off as u32) << (8 + 3 * n);
                }
            }
        }
        r
    }

    /// Sprite sequencers, priorities and collisions for the 8 pixels `out` with
    /// foreground bits `fg`; `starts` from [`Self::sprite_starts`].
    fn draw_sprites(&mut self, mut out: u64, fg: u8, starts: u32) -> u64 {
        let xexp = self.regs[0x1D];
        let mcm = self.regs[0x1C];
        let behind = self.regs[0x1B];
        let mm = [self.regs[0x25] & 0x0F, self.regs[0x26] & 0x0F];
        let mut early = 0u16;
        let mut late = 0u16;
        for i in 0..8 {
            let mut hit = 0u8;
            let mut color = 0u8;
            for n in (0..8).rev() {
                let bit = 1u8 << n;
                if starts & bit as u32 != 0 && (starts >> (8 + 3 * n)) & 7 == i {
                    self.sp_shift[n] = self.sp_data[n];
                    self.sp_pos[n] = 0;
                    self.sp_shifting |= bit;
                    self.sp_armed &= !bit;
                }
                if self.sp_shifting & bit == 0 {
                    continue;
                }
                let xe = (xexp >> n) & 1;
                let pos = self.sp_pos[n];
                // MxXE cleared mid-sprite past pixel 24: the sprite has run out
                // (model is position-based; real behaviour to verify in M5b).
                if pos >= 24 << xe {
                    self.sp_shifting &= !bit;
                    continue;
                }
                let v = if mcm & bit != 0 {
                    (self.sp_shift[n] >> (22 - 2 * (pos >> (1 + xe)) as u32)) & 3
                } else {
                    ((self.sp_shift[n] >> (23 - (pos >> xe) as u32)) & 1) << 1
                };
                let pos = pos + 1;
                self.sp_pos[n] = pos;
                if pos >= 24 << xe {
                    self.sp_shifting &= !bit;
                }
                if v != 0 {
                    hit |= bit;
                    // Lower sprite numbers win (the loop runs from 7 down to 0).
                    color = match v {
                        1 => mm[0],
                        2 => self.regs[0x27 + n] & 0x0F,
                        _ => mm[1],
                    };
                }
            }
            if hit == 0 {
                continue;
            }
            let ss = if hit & (hit - 1) != 0 { hit } else { 0 };
            let fg_here = (fg >> i) & 1 != 0;
            let sb = if fg_here { hit } else { 0 };
            if i as usize >= CPU_PIXEL {
                late |= ss as u16 | (sb as u16) << 8;
            } else {
                early |= ss as u16 | (sb as u16) << 8;
            }
            // Only the topmost sprite's priority bit counts.
            let top = hit & hit.wrapping_neg();
            if !(fg_here && behind & top != 0) {
                let sh = 8 * i;
                out = (out & !(0xFF << sh)) | (color as u64) << sh;
            }
        }
        self.coll_pend[0] |= early;
        self.coll_pend[1] |= late;
        out
    }

    /// Latch the collisions that became visible after this cycle's CPU access; IRQs
    /// only for the first collision after the register was cleared.
    #[cold]
    fn collide(&mut self) {
        let now = self.coll_pend[0];
        self.coll_pend = [self.coll_pend[1], 0];
        let (ss, sb) = (now as u8, (now >> 8) as u8);
        if self.coll_ss == 0 && ss != 0 {
            self.irq_latch |= 0x04;
        }
        if self.coll_sb == 0 && sb != 0 {
            self.irq_latch |= 0x02;
        }
        self.coll_ss |= ss;
        self.coll_sb |= sb;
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
        // Invalid modes shift like their ECM-less counterparts (output is black, but
        // the foreground bits matter for collisions).
        match mode & 0b011 {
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
            _ => ([0; 4], Self::multicolor(mode, c)),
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
                cpu_data: 0xFF,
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

    /// Run one cycle with a register write in the CPU slot (between φ1 and φ2).
    fn cycle_with_write(v: &mut Vic, m: &Mem, reg: u8, value: u8) {
        v.phi1(&m.view());
        v.write(reg, value);
        v.phi2(&m.view());
    }

    #[test]
    fn lightpen_latches_once_per_frame() {
        let m = Mem::new();
        let mut v = Vic::new();
        to(&mut v, &m, 100, 20);
        v.phi1(&m.view());
        v.set_lightpen(true);
        v.phi2(&m.view());
        // Cycle 20 starts at X = $194 + 19 * 8 (mod 504) = 52; latched one cycle later.
        assert_eq!((v.peek(0x13), v.peek(0x14)), (30, 100));
        assert_eq!(v.peek(0x19) & 0x08, 0x08);
        v.set_lightpen(false);
        to(&mut v, &m, 150, 5);
        v.set_lightpen(true);
        assert_eq!(v.peek(0x14), 100, "only one trigger per frame");
        v.set_lightpen(false);
        to(&mut v, &m, 20, 5);
        v.set_lightpen(true);
        assert_eq!(v.peek(0x14), 20, "new frame, new trigger");
    }

    #[test]
    fn den_written_in_last_cycle_of_line_30_enables_bad_lines() {
        let m = Mem::new();
        let mut v = Vic::new();
        v.write(0x11, 0x0B); // DEN off, YSCROLL 3
        to(&mut v, &m, 0x30, 63);
        cycle_with_write(&mut v, &m, 0x11, 0x1B);
        to(&mut v, &m, 0x33, 2);
        assert!(v.bad_line);
    }

    #[test]
    fn vertical_border_opens_with_den_only_in_cycle_1_of_line_33() {
        let m = Mem::new();
        let mut v = Vic::new();
        v.write(0x11, 0x1B);
        to(&mut v, &m, 0x33, 1);
        // DEN is cleared by the CPU in cycle 1 and stays off for the rest of the line.
        cycle_with_write(&mut v, &m, 0x11, 0x0B);
        to(&mut v, &m, 0x33, 40);
        assert!(!v.vert_border && !v.main_border);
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
    /// Sprite 0 at X=100, Y=60 (Y < 56 would also match in lines 256+), pointer 13 ($0340) with all 63 bytes = `byte`, screen on.
    fn sprite_setup(byte: u8) -> (Vic, Mem) {
        let mut m = Mem::new();
        m.ram[0x07F8] = 13;
        m.ram[0x0340..0x0340 + 63].fill(byte);
        let mut v = Vic::new();
        v.write(0x11, 0x1B);
        v.write(0x16, 0x08);
        v.write(0x18, 0x14);
        v.write(0x20, 14);
        v.write(0x21, 6);
        v.write(0x00, 100);
        v.write(0x01, 60);
        v.write(0x27, 1);
        v.write(0x15, 0x01);
        (v, m)
    }

    /// Lines and columns (X coordinates) where color `c` appears in the last frame.
    fn extent(v: &Vic, c: u8) -> Option<((usize, usize), (usize, usize))> {
        let mut lines = (usize::MAX, 0);
        let mut cols = (usize::MAX, 0);
        for y in 0..FB_HEIGHT {
            for x in 0..0x1F8u16 {
                if v.last_frame[y * FB_WIDTH + column_of_x(x)] == c {
                    lines = (lines.0.min(y), lines.1.max(y));
                    cols = (cols.0.min(x as usize), cols.1.max(x as usize));
                }
            }
        }
        (lines.1 > 0).then_some((lines, cols))
    }

    #[test]
    fn sprite_position_and_size() {
        let (mut v, m) = sprite_setup(0xFF);
        run(&mut v, &m, 63 * 312 * 3);
        // First shown one line below its Y coordinate, 21 lines, 24 pixels from X.
        assert_eq!(extent(&v, 1), Some(((61, 81), (100, 123))));
        v.write(0x17, 0x01);
        v.write(0x1D, 0x01);
        run(&mut v, &m, 63 * 312 * 2);
        assert_eq!(extent(&v, 1), Some(((61, 102), (100, 147))));
    }

    #[test]
    fn sprite_ba_window() {
        let (mut v, m) = sprite_setup(0xFF);
        to(&mut v, &m, 60, 1);
        let mut ba = Vec::new();
        for _ in 0..63 {
            let c = v.cycle;
            v.phi1(&m.view());
            if v.ba_low && !v.bad_line {
                ba.push(c);
            }
            v.phi2(&m.view());
        }
        assert_eq!(ba, [55, 56, 57, 58, 59]);
        // Sprite 7 (p-access in cycle 9): cycles 6..=10 of the next line.
        v.write(0x15, 0x80);
        v.write(0x0F, 100);
        to(&mut v, &m, 101, 1);
        let mut ba = Vec::new();
        for _ in 0..63 {
            let c = v.cycle;
            v.phi1(&m.view());
            if v.ba_low && !v.bad_line {
                ba.push(c);
            }
            v.phi2(&m.view());
        }
        assert_eq!(ba, [6, 7, 8, 9, 10]);
    }

    #[test]
    fn sprite_multicolor_pairs() {
        // %01 %10 %11 %00 repeated.
        let (mut v, m) = sprite_setup(0b01_10_11_00);
        v.write(0x1C, 0x01);
        v.write(0x25, 3);
        v.write(0x26, 4);
        run(&mut v, &m, 63 * 312 * 3);
        let row = 61 * FB_WIDTH;
        let px: Vec<u8> = (100..108)
            .map(|x| v.last_frame[row + column_of_x(x)])
            .collect();
        assert_eq!(px, [3, 3, 1, 1, 4, 4, 6, 6]);
    }

    #[test]
    fn sprite_priority_and_collisions() {
        let (mut v, mut m) = sprite_setup(0xFF);
        // Foreground pixels X=104..107 (column 10 of text row 1, pattern $F0).
        m.ram[0x0400 + 50] = 1;
        m.color[50] = 2;
        m.chargen[8..16].fill(0xF0);
        v.write(0x1A, 0x06);
        run(&mut v, &m, 63 * 312 * 3);
        let row = 61 * FB_WIDTH;
        assert_eq!(v.last_frame[row + column_of_x(104)], 1, "sprite in front");
        assert_eq!(v.coll_sb, 0x01);
        assert_eq!(v.irq_latch & 0x02, 0x02);
        assert_eq!(v.read(0x1F), 0x01);
        assert_eq!(v.peek(0x1F), 0x00, "cleared by the read");

        v.write(0x1B, 0x01);
        run(&mut v, &m, 63 * 312 * 2);
        assert_eq!(v.last_frame[row + column_of_x(104)], 2, "behind foreground");
        assert_eq!(
            v.last_frame[row + column_of_x(108)],
            1,
            "in front of background"
        );

        // Sprite 1 overlapping sprite 0: sprite-sprite collision, sprite 0 on top.
        v.write(0x1B, 0x00);
        v.write(0x02, 110);
        v.write(0x03, 60);
        v.write(0x28, 5);
        m.ram[0x07F9] = 13;
        v.write(0x15, 0x03);
        run(&mut v, &m, 63 * 312 * 2);
        assert_eq!(v.coll_ss, 0x03);
        assert_eq!(v.irq_latch & 0x04, 0x04);
        assert_eq!(v.last_frame[row + column_of_x(115)], 1);
        assert_eq!(v.last_frame[row + column_of_x(130)], 5);
    }

    #[test]
    fn sprite_disable_mid_sprite_keeps_dma() {
        let (mut v, m) = sprite_setup(0xFF);
        run(&mut v, &m, 63 * 312 * 2);
        to(&mut v, &m, 70, 1);
        v.write(0x15, 0x00);
        run(&mut v, &m, 63 * 312);
        // MxE only matters for starting DMA: the sprite is completed this frame.
        assert_eq!(extent(&v, 1), Some(((61, 81), (100, 123))));
        run(&mut v, &m, 63 * 312);
        assert_eq!(extent(&v, 1), None);
    }
}
